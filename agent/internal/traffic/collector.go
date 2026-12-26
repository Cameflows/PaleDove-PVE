// Package traffic 在宿主机网卡上只累计公网通信，不依赖虚拟机内的代理。
package traffic

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"

	"github.com/paledove/agent/internal/pve"
)

const Scope = "public-v1"

type Status struct {
	Scope string `json:"scope"`
	Ready bool   `json:"ready"`
	Error string `json:"error,omitempty"`
}

type GuestTarget struct {
	Name string `json:"name"`
	VMID int    `json:"vmid"`
	Type string `json:"type"` // "lxc" | "qemu"
}

type Targets struct {
	PveNode      string        `json:"pveNode"`
	Names        []string      `json:"names"`
	Guests       []GuestTarget `json:"guests"`
	Scope        string        `json:"scope"`
	ExcludeCIDRs []string      `json:"excludeCidrs"`
}

type Counter struct {
	Generation string `json:"generation"`
	Rx         uint64 `json:"rx"`
	Tx         uint64 `json:"tx"`
}

type Sample struct {
	Name       string             `json:"name"`
	Scope      string             `json:"scope"`
	Interfaces map[string]Counter `json:"interfaces"`
}

type device struct{ name, nic, host, id string }

var safeInterface = regexp.MustCompile(`^[a-zA-Z0-9_.-]{1,15}$`)

// 排除私网、共享地址、回环、链路本地、组播及保留地址；IPv6 的 ULA / NDP 同样不计费。
var privateCIDRs = []string{
	"0.0.0.0/8", "10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8", "169.254.0.0/16",
	"172.16.0.0/12", "192.0.0.0/24", "192.0.2.0/24", "192.168.0.0/16", "198.18.0.0/15",
	"198.51.100.0/24", "203.0.113.0/24", "224.0.0.0/4", "240.0.0.0/4",
	"::/128", "::1/128", "::ffff:0:0/96", "100::/64", "2001:db8::/32", "fc00::/7", "fe80::/10", "ff00::/8",
}

func exclusionPrefixes(values []string) ([]string, []string, error) {
	prefixes := make([]netip.Prefix, 0, len(privateCIDRs)+len(values))
	for _, value := range slices.Concat(privateCIDRs, values) {
		parts := []string{value}
		if strings.ContainsAny(value, ", \n\r\t") {
			parts = strings.FieldsFunc(value, func(r rune) bool { return r == ',' || r == ' ' || r == '\n' || r == '\r' || r == '\t' })
		}
		for _, part := range parts {
			if part == "" {
				continue
			}
			var p netip.Prefix
			var err error
			if strings.Contains(part, "/") {
				p, err = netip.ParsePrefix(part)
			} else {
				var addr netip.Addr
				addr, err = netip.ParseAddr(part)
				p = netip.PrefixFrom(addr, addr.BitLen())
			}
			if err != nil {
				return nil, nil, fmt.Errorf("无效的内网排除地址 %q", part)
			}
			if p.Bits() == 0 {
				return nil, nil, fmt.Errorf("内网排除网段不能是默认路由")
			}
			prefixes = append(prefixes, p.Masked())
		}
	}
	// 同一网络起点先处理较宽的网段。被其覆盖的所有子网在排序后连续出现。
	slices.SortFunc(prefixes, func(a, b netip.Prefix) int {
		if cmp := a.Addr().Compare(b.Addr()); cmp != 0 {
			return cmp
		}
		return a.Bits() - b.Bits()
	})
	var last netip.Prefix
	var v4, v6 []string
	for _, p := range prefixes {
		if last.Contains(p.Addr()) {
			continue
		}
		last = p
		if p.Addr().Is4() {
			v4 = append(v4, p.String())
		} else {
			v6 = append(v6, p.String())
		}
	}
	return v4, v6, nil
}

func localAddresses() ([]string, error) {
	addresses, err := net.InterfaceAddrs()
	if err != nil {
		return nil, err
	}
	var values []string
	for _, address := range addresses {
		p, err := netip.ParsePrefix(address.String())
		if err != nil {
			return nil, err
		}
		values = append(values, p.Addr().String())
	}
	return values, nil
}

type Collector struct {
	mu        sync.Mutex
	synced    map[string]syncedSet
	run       func(context.Context, string, ...string) ([]byte, error)
	addresses func() ([]string, error)
	root      string
	bootFile  string
}

func New() *Collector {
	return &Collector{run: runNFT, addresses: localAddresses, root: "/sys/class/net", bootFile: "/proc/sys/kernel/random/boot_id"}
}

func (c *Collector) Collect(ctx context.Context, client *pve.Client, targets *Targets) ([]Sample, error) {
	return c.collect(ctx, client, targets, false)
}

// CollectProtection 允许离线启动时创建缺失的计数器。缓存的防护目标
// 可能早于最新计费心跳，不能据此删除计费对象或替换现有排除集合。
func (c *Collector) CollectProtection(ctx context.Context, client *pve.Client, targets *Targets) ([]Sample, error) {
	return c.collect(ctx, client, targets, true)
}

func (c *Collector) collect(ctx context.Context, client *pve.Client, targets *Targets, protection bool) ([]Sample, error) {
	if targets == nil {
		return nil, nil
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if targets.Scope != Scope {
		return nil, fmt.Errorf("面板未启用公网流量计费协议")
	}
	boot, err := os.ReadFile(c.bootFile)
	if err != nil {
		return nil, err
	}
	excluded, err := c.addresses()
	if err != nil {
		return nil, err
	}
	excluded = append(excluded, targets.ExcludeCIDRs...)
	if client != nil {
		entries, err := client.ListConfigsContext(ctx)
		if err != nil {
			return nil, fmt.Errorf("读取同节点实例免计费地址失败：%w", err)
		}
		for _, entry := range entries {
			excluded = append(excluded, pve.ExtractConfigIPs(entry.Config)...)
		}
	}

	var devices []device
	for _, g := range targets.Guests {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		if g.VMID < 100 || g.Name == "" {
			continue
		}
		prefix := "veth"
		if g.Type == "qemu" {
			prefix = "tap"
		}
		for i, nic := range []string{"eth0", "eth1"} {
			host := fmt.Sprintf("%s%di%d", prefix, g.VMID, i)
			if !safeInterface.MatchString(host) {
				continue
			}
			idx, err := os.ReadFile(filepath.Join(c.root, host, "ifindex"))
			if err != nil {
				// 宿主机侧网卡不存在（实例未运行或未配置第二块网卡）
				continue
			}
			if _, err := strconv.ParseUint(strings.TrimSpace(string(idx)), 10, 64); err != nil {
				continue
			}
			hash := sha256.Sum256([]byte(fmt.Sprintf("%s:%d:%s:%s:%s:%s", string(boot), g.VMID, g.Name, nic, host, strings.TrimSpace(string(idx)))))
			devices = append(devices, device{g.Name, nic, host, "p" + hex.EncodeToString(hash[:12])})
		}
	}
	return c.syncDevices(ctx, devices, excluded, protection)
}

// Package portmap 为 Proxmox VE NAT 实例管理宿主机侧端口转发：
//   - IPv4 TCP/UDP：原子刷新独立 nftables 表 inet paledove_nat（prerouting DNAT + postrouting MASQUERADE，含回环 hairpin NAT）；
//   - IPv6→IPv4 TCP/UDP（宿主机配置公网 IPv6 时）：按规则按需维护轻量级监听转发器，规则未变时不中断已有连接。
package portmap

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/paledove/agent/internal/logx"
	"github.com/paledove/agent/internal/panel"
)

const (
	natTable   = "paledove_nat"
	retryEvery = 30 * time.Second
)

// Hint 为心跳回复中的端口映射版本号。
type Hint struct {
	Version int `json:"version"`
}

// Rule 为面板下发的单条端口转发规则。
type Rule struct {
	ID           int    `json:"id"`
	InstanceID   int    `json:"instanceId"`
	InstanceName string `json:"instanceName"`
	VMID         *int   `json:"vmid"`
	Protocol     string `json:"protocol"` // "tcp" | "udp"
	ListenIPv4   string `json:"listenIpv4"`
	ListenIPv6   string `json:"listenIpv6"`
	PublicPort   int    `json:"publicPort"`
	PrivateIP    string `json:"privateIp"`
	PrivatePort  int    `json:"privatePort"`
}

// Config 为 GET /api/agent/nodes/portmaps 的响应体。
type Config struct {
	Version   int    `json:"version"`
	NatBridge string `json:"natBridge"`
	NatCidr   string `json:"natCidr"`
	Rules     []Rule `json:"rules"`
}

var safeBridgeRe = regexp.MustCompile(`^[a-zA-Z0-9_.-]{1,15}$`)

type v6Forwarder struct {
	closeFn func()
}

type Manager struct {
	mu          sync.Mutex
	applied     int
	attempted   int
	lastAttempt time.Time
	running     atomic.Bool
	runNFT      func(ctx context.Context, script string) error
	// DisableV6Listeners 为 true 时跳过启动 IPv6 监听套接字（用于单元测试）
	DisableV6Listeners bool
	v6                 map[string]*v6Forwarder
}

func New() *Manager {
	return &Manager{
		applied:   -1,
		attempted: -1,
		runNFT:    applyNFTScript,
		v6:        map[string]*v6Forwarder{},
	}
}

func applyNFTScript(ctx context.Context, script string) error {
	path, err := exec.LookPath("nft")
	if err != nil {
		for _, dir := range []string{"/usr/sbin", "/usr/bin", "/sbin", "/bin"} {
			if p, e := exec.LookPath(filepath.Join(dir, "nft")); e == nil {
				path, err = p, nil
				break
			}
		}
	}
	if err != nil {
		return fmt.Errorf("缺少 nftables，无法同步 NAT 端口映射：%w", err)
	}
	cmd := exec.CommandContext(ctx, path, "-f", "-")
	cmd.Stdin = strings.NewReader(script)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("nft 应用端口映射失败：%w %s", err, strings.TrimSpace(stderr.String()))
	}
	return nil
}

// BuildScript 生成原子替换 inet paledove_nat 表的 nftables 脚本。
func BuildScript(cfg *Config) (string, error) {
	if cfg.NatBridge != "" && !safeBridgeRe.MatchString(cfg.NatBridge) {
		return "", fmt.Errorf("无效的 NAT 网桥名 %q", cfg.NatBridge)
	}
	var natCIDR string
	if cfg.NatCidr != "" {
		_, ipNet, err := net.ParseCIDR(cfg.NatCidr)
		if err != nil || ipNet.IP.To4() == nil {
			return "", fmt.Errorf("无效的 NAT 网段 %q", cfg.NatCidr)
		}
		natCIDR = ipNet.String()
	}

	rules := append([]Rule(nil), cfg.Rules...)
	sort.Slice(rules, func(i, j int) bool {
		if rules[i].PublicPort != rules[j].PublicPort {
			return rules[i].PublicPort < rules[j].PublicPort
		}
		return rules[i].Protocol < rules[j].Protocol
	})

	var b strings.Builder
	// 声明空表后再删除，确保首次执行不报 ENOENT，整批在单个 netlink 事务中原子生效
	fmt.Fprintf(&b, "table inet %s\n", natTable)
	fmt.Fprintf(&b, "delete table inet %s\n", natTable)
	fmt.Fprintf(&b, "table inet %s {\n", natTable)
	b.WriteString("  chain prerouting {\n")
	b.WriteString("    type nat hook prerouting priority dstnat; policy accept;\n")
	for _, r := range rules {
		if r.Protocol != "tcp" && r.Protocol != "udp" {
			return "", fmt.Errorf("无效协议 %q", r.Protocol)
		}
		if r.PublicPort < 1 || r.PublicPort > 65535 || r.PrivatePort < 1 || r.PrivatePort > 65535 {
			return "", fmt.Errorf("无效端口 %d -> %d", r.PublicPort, r.PrivatePort)
		}
		priv := net.ParseIP(r.PrivateIP)
		if priv == nil || priv.To4() == nil {
			return "", fmt.Errorf("无效目标内网 IP %q", r.PrivateIP)
		}
		if r.ListenIPv4 != "" {
			pub := net.ParseIP(r.ListenIPv4)
			if pub == nil || pub.To4() == nil {
				return "", fmt.Errorf("无效监听 IPv4 %q", r.ListenIPv4)
			}
			fmt.Fprintf(&b, "    ip daddr %s %s dport %d dnat ip to %s:%d\n", pub.To4().String(), r.Protocol, r.PublicPort, priv.To4().String(), r.PrivatePort)
		}
	}
	b.WriteString("  }\n")
	b.WriteString("  chain postrouting {\n")
	b.WriteString("    type nat hook postrouting priority srcnat; policy accept;\n")
	if natCIDR != "" {
		if cfg.NatBridge != "" {
			fmt.Fprintf(&b, "    ip saddr %s oifname != \"%s\" masquerade\n", natCIDR, cfg.NatBridge)
		} else {
			fmt.Fprintf(&b, "    ip saddr %s masquerade\n", natCIDR)
		}
		// NAT 回环（hairpinning）：允许同网段实例通过公网 IP:端口访问映射服务
		fmt.Fprintf(&b, "    ip saddr %s ip daddr %s masquerade\n", natCIDR, natCIDR)
	}
	b.WriteString("  }\n")
	b.WriteString("}\n")
	return b.String(), nil
}

// MaybeSync 心跳版本变化（或上次失败后到达重试间隔）时在后台拉取并应用端口映射。
func (m *Manager) MaybeSync(ctx context.Context, c *panel.Client, hint *Hint) {
	if hint == nil || !m.running.CompareAndSwap(false, true) {
		return
	}
	m.mu.Lock()
	need := hint.Version != m.applied && (hint.Version != m.attempted || time.Since(m.lastAttempt) >= retryEvery)
	m.mu.Unlock()
	if !need {
		m.running.Store(false)
		return
	}
	go func() {
		defer m.running.Store(false)
		if err := m.Sync(ctx, c); err != nil {
			logx.Once("portmap:"+err.Error(), "NAT 端口映射同步失败：%v", err)
		}
	}()
}

// Sync 拉取最新端口映射配置、应用到 nftables 与 IPv6 转发器并向面板回报结果。
func (m *Manager) Sync(ctx context.Context, c *panel.Client) error {
	res, err := c.Request(ctx, http.MethodGet, "/api/agent/nodes/portmaps", nil)
	if err != nil {
		return err
	}
	if res.Status != http.StatusOK || !c.Trusted(res) {
		return fmt.Errorf("拉取端口映射配置失败（%d）", res.Status)
	}
	var cfg Config
	if err := json.Unmarshal(res.Body, &cfg); err != nil {
		return err
	}
	applyErr := m.Apply(ctx, &cfg)
	if applyErr != nil {
		log.Printf("应用端口映射配置（版本 %d）失败：%v", cfg.Version, applyErr)
	}
	return m.report(ctx, c, cfg.Version, len(cfg.Rules), applyErr)
}

// Apply 原子更新 nftables DNAT 规则与 IPv6 转发器。
func (m *Manager) Apply(ctx context.Context, cfg *Config) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.attempted = cfg.Version
	m.lastAttempt = time.Now()

	script, err := BuildScript(cfg)
	if err != nil {
		return err
	}
	if err := m.runNFT(ctx, script); err != nil {
		return err
	}
	var v6Err error
	if !m.DisableV6Listeners {
		v6Err = m.reconcileV6(cfg.Rules)
	}
	if v6Err != nil {
		return v6Err
	}
	m.applied = cfg.Version
	return nil
}

func (m *Manager) report(ctx context.Context, c *panel.Client, version, count int, applyErr error) error {
	payload := map[string]any{
		"version":      version,
		"ok":           applyErr == nil,
		"appliedCount": count,
	}
	if applyErr != nil {
		payload["error"] = logx.Truncate(applyErr.Error(), 1000)
	}
	body, _ := json.Marshal(payload)
	res, err := c.Request(ctx, http.MethodPost, "/api/agent/nodes/portmaps-status", body)
	if err != nil {
		return err
	}
	if res.Status != http.StatusOK {
		return fmt.Errorf("回报端口映射状态失败（%d）", res.Status)
	}
	return nil
}

// reconcileV6 增量维护 IPv6 → IPv4 转发监听器（未变化的规则保持存活，已删除的规则关闭监听）。
func (m *Manager) reconcileV6(rules []Rule) error {
	wanted := map[string]Rule{}
	for _, r := range rules {
		if r.ListenIPv6 == "" {
			continue
		}
		ip6 := net.ParseIP(r.ListenIPv6)
		if ip6 == nil || ip6.To4() != nil {
			continue
		}
		key := fmt.Sprintf("%s|%s|%d|%s|%d", r.Protocol, ip6.String(), r.PublicPort, r.PrivateIP, r.PrivatePort)
		wanted[key] = r
	}
	for key, fw := range m.v6 {
		if _, ok := wanted[key]; !ok {
			fw.closeFn()
			delete(m.v6, key)
		}
	}
	var errs []string
	for key, r := range wanted {
		if _, ok := m.v6[key]; ok {
			continue
		}
		fw, err := startV6Forwarder(r)
		if err != nil {
			errs = append(errs, err.Error())
			continue
		}
		m.v6[key] = fw
	}
	if len(errs) > 0 {
		return fmt.Errorf("IPv6 端口转发部分失败：%s", strings.Join(errs, "；"))
	}
	return nil
}

func startV6Forwarder(r Rule) (*v6Forwarder, error) {
	listenAddr := net.JoinHostPort(r.ListenIPv6, strconv.Itoa(r.PublicPort))
	targetAddr := net.JoinHostPort(r.PrivateIP, strconv.Itoa(r.PrivatePort))
	if r.Protocol == "tcp" {
		ln, err := net.Listen("tcp6", listenAddr)
		if err != nil {
			return nil, fmt.Errorf("TCP6 %s: %w", listenAddr, err)
		}
		go func() {
			for {
				in, err := ln.Accept()
				if err != nil {
					return
				}
				go proxyTCP(in, targetAddr)
			}
		}()
		return &v6Forwarder{closeFn: func() { _ = ln.Close() }}, nil
	}
	pc, err := net.ListenPacket("udp6", listenAddr)
	if err != nil {
		return nil, fmt.Errorf("UDP6 %s: %w", listenAddr, err)
	}
	done := make(chan struct{})
	go proxyUDP(pc, targetAddr, done)
	return &v6Forwarder{closeFn: func() {
		close(done)
		_ = pc.Close()
	}}, nil
}

func proxyTCP(in net.Conn, target string) {
	defer in.Close()
	out, err := net.DialTimeout("tcp4", target, 5*time.Second)
	if err != nil {
		return
	}
	defer out.Close()
	var wg sync.WaitGroup
	wg.Add(2)
	cp := func(dst, src net.Conn) {
		defer wg.Done()
		_, _ = io.Copy(dst, src)
		if tc, ok := dst.(*net.TCPConn); ok {
			_ = tc.CloseWrite()
		}
	}
	go cp(out, in)
	go cp(in, out)
	wg.Wait()
}

func proxyUDP(pc net.PacketConn, target string, done <-chan struct{}) {
	type session struct {
		conn     *net.UDPConn
		lastSeen atomic.Int64
	}
	var mu sync.Mutex
	sessions := map[string]*session{}

	go func() {
		ticker := time.NewTicker(30 * time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-done:
				mu.Lock()
				for k, s := range sessions {
					_ = s.conn.Close()
					delete(sessions, k)
				}
				mu.Unlock()
				return
			case <-ticker.C:
				cutoff := time.Now().Add(-2 * time.Minute).UnixNano()
				mu.Lock()
				for k, s := range sessions {
					if s.lastSeen.Load() < cutoff {
						_ = s.conn.Close()
						delete(sessions, k)
					}
				}
				mu.Unlock()
			}
		}
	}()

	buf := make([]byte, 65535)
	for {
		n, src, err := pc.ReadFrom(buf)
		if err != nil {
			return
		}
		key := src.String()
		mu.Lock()
		s := sessions[key]
		if s == nil {
			raddr, err := net.ResolveUDPAddr("udp4", target)
			if err != nil {
				mu.Unlock()
				continue
			}
			conn, err := net.DialUDP("udp4", nil, raddr)
			if err != nil {
				mu.Unlock()
				continue
			}
			s = &session{conn: conn}
			sessions[key] = s
			go func(clientAddr net.Addr, sess *session, k string) {
				rbuf := make([]byte, 65535)
				for {
					rn, err := sess.conn.Read(rbuf)
					if err != nil {
						return
					}
					sess.lastSeen.Store(time.Now().UnixNano())
					_, _ = pc.WriteTo(rbuf[:rn], clientAddr)
				}
			}(src, s, key)
		}
		mu.Unlock()
		s.lastSeen.Store(time.Now().UnixNano())
		_, _ = s.conn.Write(buf[:n])
	}
}

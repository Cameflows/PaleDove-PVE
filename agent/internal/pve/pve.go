// Package pve 通过本机 Proxmox VE CLI（pveversion / pvesh）与 /etc/pve/local 配置文件
// 检测 PVE 状态、读取实例配置与实时状态、查找 QEMU 进程 PID。
package pve

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Info 为 Proxmox VE 检测结果（上报给面板）
type Info struct {
	Available bool   `json:"available"`
	Node      string `json:"node,omitempty"`
	Version   string `json:"version,omitempty"`
	Error     string `json:"error,omitempty"`
}

// GuestEntry 描述本机 /etc/pve/local 中一个 LXC 或 QEMU 实例的配置。
type GuestEntry struct {
	VMID   int
	Type   string // "lxc" | "qemu"
	Config map[string]string
}

// Client 访问本机 Proxmox VE 信息；路径与命令执行器可在单元测试中替换。
type Client struct {
	EtcPveLocal string
	Run         func(ctx context.Context, name string, args ...string) ([]byte, error)
	// RunSeparate 执行命令并分别返回 stdout / stderr（用于解析 pvesh JSON 输出，避免 stderr 告警污染 JSON）
	RunSeparate func(ctx context.Context, name string, args ...string) (stdout []byte, stderr string, err error)

	versionMu    sync.Mutex
	version      string
	versionUntil time.Time
}

func New() *Client {
	return &Client{
		EtcPveLocal: "/etc/pve/local",
		Run:         runCmd,
		RunSeparate: runCmdSeparate,
	}
}

func lookupBin(name string) (string, error) {
	path, err := exec.LookPath(name)
	if err != nil {
		for _, dir := range []string{"/usr/sbin", "/usr/bin", "/sbin", "/bin"} {
			if p, e := exec.LookPath(filepath.Join(dir, name)); e == nil {
				return p, nil
			}
		}
	}
	return path, err
}

func runCmd(ctx context.Context, name string, args ...string) ([]byte, error) {
	path, err := lookupBin(name)
	if err != nil {
		return nil, err
	}
	return exec.CommandContext(ctx, path, args...).CombinedOutput()
}

func runCmdSeparate(ctx context.Context, name string, args ...string) ([]byte, string, error) {
	path, err := lookupBin(name)
	if err != nil {
		return nil, "", err
	}
	cmd := exec.CommandContext(ctx, path, args...)
	var outBuf, errBuf bytes.Buffer
	cmd.Stdout = &outBuf
	cmd.Stderr = &errBuf
	err = cmd.Run()
	return outBuf.Bytes(), strings.TrimSpace(errBuf.String()), err
}

// RunJSON 执行命令并返回 stdout（若测试仅替换了 Run 而未替换 RunSeparate，则自动回退到 Run）。
func (c *Client) RunJSON(ctx context.Context, name string, args ...string) ([]byte, string, error) {
	if c.RunSeparate != nil {
		return c.RunSeparate(ctx, name, args...)
	}
	if c.Run != nil {
		out, err := c.Run(ctx, name, args...)
		var exitErr *exec.ExitError
		if errors.As(err, &exitErr) && len(exitErr.Stderr) > 0 {
			return out, strings.TrimSpace(string(exitErr.Stderr)), err
		}
		return out, strings.TrimSpace(string(out)), err
	}
	return runCmdSeparate(ctx, name, args...)
}

var (
	pveVersionRe = regexp.MustCompile(`pve-manager/([^\s/]+)`)
	panelIDRe    = regexp.MustCompile(`(?im)^\s*paledove-id:\s*(\d+)\s*$`)
	panelNameRe  = regexp.MustCompile(`(?im)^\s*paledove-name:\s*([^\s]+)\s*$`)
	safeNodeRe   = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$`)
	ipv4ParamRe  = regexp.MustCompile(`(?:^|,)ip=(\d+\.\d+\.\d+\.\d+(?:/\d+)?)`)
	ipv6ParamRe  = regexp.MustCompile(`(?:^|,)ip6=([0-9a-fA-F:]+(?:/\d+)?)`)
)

// ValidNodeName 校验 PVE 节点名称，禁止路径穿越或非法字符。
func ValidNodeName(node string) bool {
	return safeNodeRe.MatchString(node)
}

// ParseMetadata 从 PVE description（支持原始换行与 URL 编码格式）中提取 paledove-id 与 paledove-name。
func ParseMetadata(description string) (id int, name string) {
	if description == "" {
		return 0, ""
	}
	text := description
	if decoded, err := url.PathUnescape(description); err == nil && decoded != "" {
		text = decoded
	}
	if m := panelIDRe.FindStringSubmatch(text); len(m) == 2 {
		if v, err := strconv.Atoi(m[1]); err == nil && v > 0 {
			id = v
		}
	}
	if m := panelNameRe.FindStringSubmatch(text); len(m) == 2 {
		name = strings.TrimSpace(m[1])
	}
	return id, name
}

// LocalNode 返回本机 PVE 节点名（优先读取 /etc/pve/local 软链接目标，回退到主机名）。
func (c *Client) LocalNode() string {
	if target, err := os.Readlink(c.EtcPveLocal); err == nil {
		base := filepath.Base(strings.TrimRight(target, "/"))
		if base != "" && base != "." && base != "local" {
			return base
		}
	}
	host, _ := os.Hostname()
	if i := strings.IndexByte(host, '.'); i > 0 {
		host = host[:i]
	}
	if host == "" {
		return "pve"
	}
	return host
}

// Detect 检测本机 Proxmox VE 是否可用及其版本与节点名。
func (c *Client) Detect() Info {
	return c.DetectContext(context.Background())
}

// DetectContext 只缓存成功读取的版本，节点名始终实时读取。探测失败后下轮立即重试。
func (c *Client) DetectContext(parent context.Context) Info {
	c.versionMu.Lock()
	defer c.versionMu.Unlock()
	info := Info{Node: c.LocalNode()}
	if err := parent.Err(); err != nil {
		info.Error = err.Error()
		return info
	}
	if time.Now().Before(c.versionUntil) {
		info.Available, info.Version = true, c.version
		return info
	}
	ctx, cancel := context.WithTimeout(parent, 3*time.Second)
	defer cancel()
	out, err := c.Run(ctx, "pveversion")
	if err != nil {
		info.Error = strings.TrimSpace(err.Error())
		return info
	}
	text := strings.TrimSpace(string(out))
	ver := text
	if m := pveVersionRe.FindStringSubmatch(text); len(m) == 2 {
		ver = m[1]
	}
	if ver != "" {
		c.version, c.versionUntil = ver, time.Now().Add(time.Minute)
	}
	info.Available, info.Version = true, ver
	return info
}

// ParseConfig 解析 Proxmox VE 的 .conf 文件（只解析当前生效段，遇到 [snapshot] 停止）。
func ParseConfig(content string) map[string]string {
	cfg := map[string]string{}
	var descLines []string
	for _, raw := range strings.Split(content, "\n") {
		line := strings.TrimRight(raw, "\r")
		trimmed := strings.TrimSpace(line)
		if trimmed == "" {
			continue
		}
		if strings.HasPrefix(trimmed, "[") && strings.HasSuffix(trimmed, "]") {
			// 后续为快照段，停止解析当前配置
			break
		}
		if strings.HasPrefix(line, "#") {
			descLines = append(descLines, strings.TrimPrefix(line, "#"))
			continue
		}
		idx := strings.IndexByte(line, ':')
		if idx <= 0 {
			continue
		}
		key := strings.TrimSpace(line[:idx])
		val := strings.TrimSpace(line[idx+1:])
		if key != "" {
			cfg[key] = val
		}
	}
	if len(descLines) > 0 && cfg["description"] == "" {
		cfg["description"] = strings.Join(descLines, "\n")
	}
	return cfg
}

// PanelID 从配置备注中解析 paledove-id；未找到时返回 0。
func PanelID(cfg map[string]string) int {
	if cfg == nil {
		return 0
	}
	m := panelIDRe.FindStringSubmatch(cfg["description"])
	if len(m) != 2 {
		return 0
	}
	id, err := strconv.Atoi(m[1])
	if err != nil || id <= 0 {
		return 0
	}
	return id
}

// ConfigPath 返回指定实例的 PVE 配置文件路径。
func (c *Client) ConfigPath(guestType string, vmid int) (string, error) {
	if vmid < 100 {
		return "", fmt.Errorf("invalid vmid %d", vmid)
	}
	switch guestType {
	case "lxc":
		return filepath.Join(c.EtcPveLocal, "lxc", strconv.Itoa(vmid)+".conf"), nil
	case "qemu":
		return filepath.Join(c.EtcPveLocal, "qemu-server", strconv.Itoa(vmid)+".conf"), nil
	default:
		return "", fmt.Errorf("invalid guest type %q", guestType)
	}
}

// GuestConfig 读取并解析单个 LXC 或 QEMU 实例的 PVE 配置文件。
func (c *Client) GuestConfig(guestType string, vmid int) (map[string]string, error) {
	path, err := c.ConfigPath(guestType, vmid)
	if err != nil {
		return nil, err
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	return ParseConfig(string(data)), nil
}

// ListConfigs 枚举本机 /etc/pve/local 下的所有 LXC 与 QEMU 实例配置。
func (c *Client) ListConfigs() ([]GuestEntry, error) {
	return c.ListConfigsContext(context.Background())
}

func (c *Client) ListConfigsContext(ctx context.Context) ([]GuestEntry, error) {
	var out []GuestEntry
	foundDir := false
	for _, spec := range []struct {
		guestType string
		subDir    string
	}{{"lxc", "lxc"}, {"qemu", "qemu-server"}} {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		dir := filepath.Join(c.EtcPveLocal, spec.subDir)
		info, err := os.Stat(dir)
		if err != nil {
			if os.IsNotExist(err) {
				continue
			}
			return nil, err
		}
		if !info.IsDir() {
			return nil, fmt.Errorf("PVE 配置路径不是目录：%s", dir)
		}
		entries, err := os.ReadDir(dir)
		if err != nil {
			return nil, err
		}
		foundDir = true
		for _, e := range entries {
			if err := ctx.Err(); err != nil {
				return nil, err
			}
			if e.IsDir() || !strings.HasSuffix(e.Name(), ".conf") {
				continue
			}
			base := strings.TrimSuffix(e.Name(), ".conf")
			vmid, err := strconv.Atoi(base)
			if err != nil || vmid < 100 {
				continue
			}
			data, err := os.ReadFile(filepath.Join(dir, e.Name()))
			if err != nil {
				if os.IsNotExist(err) {
					continue // 枚举后实例已删除
				}
				return nil, err
			}
			out = append(out, GuestEntry{
				VMID:   vmid,
				Type:   spec.guestType,
				Config: ParseConfig(string(data)),
			})
		}
	}
	if !foundDir {
		return nil, fmt.Errorf("未找到 PVE 实例配置目录：%s", c.EtcPveLocal)
	}
	return out, nil
}

// ExtractConfigIPs 从 PVE 实例配置（net* / ipconfig*）中提取所有配置的 IPv4/IPv6 地址，用于流量内网排除。
func ExtractConfigIPs(cfg map[string]string) []string {
	var ips []string
	for key, val := range cfg {
		if !strings.HasPrefix(key, "net") && !strings.HasPrefix(key, "ipconfig") {
			continue
		}
		if m := ipv4ParamRe.FindStringSubmatch(val); len(m) == 2 {
			ip := strings.SplitN(m[1], "/", 2)[0]
			if ip != "" && ip != "dhcp" && ip != "manual" {
				ips = append(ips, ip)
			}
		}
		if m := ipv6ParamRe.FindStringSubmatch(val); len(m) == 2 {
			ip := strings.SplitN(m[1], "/", 2)[0]
			if ip != "" && ip != "dhcp" && ip != "auto" && ip != "manual" {
				ips = append(ips, ip)
			}
		}
	}
	return ips
}

// GuestState 通过 pvesh 读取实例的实时状态，并转换为面板期望的 PveInstanceState JSON 结构。
func (c *Client) GuestState(ctx context.Context, node, guestType string, vmid int) (json.RawMessage, error) {
	if vmid < 100 {
		return nil, fmt.Errorf("invalid vmid %d", vmid)
	}
	if guestType != "lxc" && guestType != "qemu" {
		return nil, fmt.Errorf("invalid guest type %q", guestType)
	}
	if node == "" {
		node = c.LocalNode()
	}
	apiPath := fmt.Sprintf("/nodes/%s/%s/%d/status/current", node, guestType, vmid)
	out, err := c.Run(ctx, "pvesh", "get", apiPath, "--output-format", "json")
	if err != nil {
		return nil, fmt.Errorf("pvesh %s: %w (%s)", apiPath, err, strings.TrimSpace(string(out)))
	}
	var raw struct {
		Status  string  `json:"status"`
		CPU     float64 `json:"cpu"`
		Mem     float64 `json:"mem"`
		MaxMem  float64 `json:"maxmem"`
		Swap    float64 `json:"swap"`
		Disk    float64 `json:"disk"`
		MaxDisk float64 `json:"maxdisk"`
		NetIn   float64 `json:"netin"`
		NetOut  float64 `json:"netout"`
		PID     int     `json:"pid"`
		Uptime  float64 `json:"uptime"`
	}
	if err := json.Unmarshal(out, &raw); err != nil {
		return nil, fmt.Errorf("decode pvesh status: %w", err)
	}
	status := "Stopped"
	switch strings.ToLower(raw.Status) {
	case "running":
		status = "Running"
	case "paused":
		status = "Paused"
	}
	hostPrefix := "veth"
	if guestType == "qemu" {
		hostPrefix = "tap"
	}
	payload := map[string]any{
		"status":   status,
		"cpuRatio": raw.CPU,
		"disk": map[string]any{
			"root": map[string]any{
				"usage": uint64(maxZero(raw.Disk)),
				"total": uint64(maxZero(raw.MaxDisk)),
			},
		},
		"memory": map[string]any{
			"usage":           uint64(maxZero(raw.Mem)),
			"usage_peak":      uint64(maxZero(raw.Mem)),
			"total":           uint64(maxZero(raw.MaxMem)),
			"swap_usage":      uint64(maxZero(raw.Swap)),
			"swap_usage_peak": uint64(maxZero(raw.Swap)),
		},
		"network": map[string]any{
			"eth0": map[string]any{
				"addresses": []any{},
				"counters": map[string]any{
					"bytes_received":   uint64(maxZero(raw.NetIn)),
					"bytes_sent":       uint64(maxZero(raw.NetOut)),
					"packets_received": 0,
					"packets_sent":     0,
				},
				"hwaddr":    "",
				"host_name": fmt.Sprintf("%s%di0", hostPrefix, vmid),
				"mtu":       1500,
				"state":     "up",
				"type":      "broadcast",
			},
		},
		"pid":       raw.PID,
		"processes": 0,
		"uptime":    uint64(maxZero(raw.Uptime)),
		"cpu":       map[string]any{"usage": 0},
	}
	encoded, err := json.Marshal(payload)
	if err != nil {
		return nil, err
	}
	return json.RawMessage(encoded), nil
}

func maxZero(v float64) float64 {
	if v < 0 {
		return 0
	}
	return v
}

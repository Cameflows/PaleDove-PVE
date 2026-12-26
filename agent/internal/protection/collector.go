package protection

import (
	"context"
	"encoding/json"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"

	"github.com/paledove/agent/internal/logx"
	"github.com/paledove/agent/internal/pve"
	"github.com/paledove/agent/internal/traffic"
)

// PVECollector 通过本机 pvesh 批量接口（与可选的宿主机公网过滤计数器）采集实例 CPU、硬盘与公网流量指标。
// 每个周期最多执行一次 qemu 列表、一次 lxc 列表、一次必要的 netstat 查询；
// 绝不按实例逐个启动 pvesh，绝不把 VPC 专用网卡 net2 或整机总流量混入公网防护判断。
type PVECollector struct {
	pve        *pve.Client
	localNode  string
	accounting *traffic.Collector
}

func NewPVECollector(pveClient *pve.Client, accounting *traffic.Collector) *PVECollector {
	return &PVECollector{
		pve:        pveClient,
		localNode:  pveClient.LocalNode(),
		accounting: accounting,
	}
}

func (c *PVECollector) Collect(ctx context.Context, rules *NodeRules) (map[GuestKey]GuestSample, error) {
	out := map[GuestKey]GuestSample{}
	if rules == nil || len(rules.Instances) == 0 {
		return out, nil
	}

	var needCPU, needQemu, needLxc, needPveNetLxc, needPveNetQemu, needAgentNet bool
	byKey := map[GuestKey]*InstanceRule{}
	byName := map[string]*InstanceRule{}
	for i := range rules.Instances {
		inst := &rules.Instances[i]
		cpuOn := inst.CPU != nil && inst.CPU.Enabled
		diskOn := rules.DiskManaged && diskEnabled(inst)
		netOn := inst.Network != nil && inst.Network.Enabled && EffectiveBaseBandwidthMbps(inst.BandwidthIn, inst.BandwidthOut) > 0
		if !cpuOn && !netOn && !diskOn {
			continue
		}
		if inst.VMID < 100 || (inst.Type != "qemu" && inst.Type != "lxc") {
			continue
		}
		key := GuestKey{Type: inst.Type, VMID: inst.VMID}
		byKey[key] = inst
		byName[inst.Name] = inst
		needCPU = needCPU || cpuOn
		needQemu = needQemu || diskOn
		if !netOn {
			continue
		}
		if inst.Type == "qemu" {
			needQemu = true
			if netOn && rules.TrafficSource == "pve" {
				needPveNetQemu = true
			}
		} else {
			needLxc = true
			if netOn && rules.TrafficSource == "pve" {
				needPveNetLxc = true
			}
		}
		if netOn && rules.TrafficSource == "agent" {
			needAgentNet = true
		}
	}

	if !needCPU && !needQemu && !needLxc {
		return out, nil
	}

	pveNode := strings.TrimSpace(rules.PVENode)
	if pveNode == "" && c.pve != nil {
		pveNode = c.pve.LocalNode()
	}
	if !pve.ValidNodeName(pveNode) || pveNode != c.localNode {
		return nil, fmt.Errorf("防护规则节点 %q 与本机 %q 不匹配", pveNode, c.localNode)
	}

	var qemuMissingNICs bool
	var collectErr error

	// 1. 批量读取 QEMU 列表（--full 1 包含逐网卡 nics 计数）
	if needQemu {
		apiPath := fmt.Sprintf("/nodes/%s/qemu", pveNode)
		raw, stderr, err := c.pve.RunJSON(ctx, "pvesh", "get", apiPath, "--full", "1", "--output-format", "json")
		if err != nil {
			// 若 --full 1 失败，回退普通 /qemu 获取运行状态，再从 netstat 取网卡数据。
			logx.Once("pvesh-qemu-full:"+pveNode, "pvesh %s --full 1 失败，尝试普通查询：%v (%s)", apiPath, err, stderr)
			raw, stderr, err = c.pve.RunJSON(ctx, "pvesh", "get", apiPath, "--output-format", "json")
		}
		if err != nil {
			collectErr = fmt.Errorf("采集 QEMU 列表失败：%w (%s)", err, stderr)
		} else if err := parseGuestList(raw, "qemu", byKey, out, rules.TrafficSource == "pve", &qemuMissingNICs); err != nil {
			collectErr = fmt.Errorf("解析 QEMU 列表失败：%w", err)
		}
	}

	// 2. 批量读取 LXC 列表
	if needLxc {
		apiPath := fmt.Sprintf("/nodes/%s/lxc", pveNode)
		raw, stderr, err := c.pve.RunJSON(ctx, "pvesh", "get", apiPath, "--output-format", "json")
		if err != nil {
			err2 := fmt.Errorf("采集 LXC 列表失败：%w (%s)", err, stderr)
			if collectErr == nil {
				collectErr = err2
			}
		} else {
			var unused bool
			if err := parseGuestList(raw, "lxc", byKey, out, false, &unused); err != nil {
				err2 := fmt.Errorf("解析 LXC 列表失败：%w", err)
				if collectErr == nil {
					collectErr = err2
				}
			}
		}
	}

	// 3. PVE 原生逐网卡模式：LXC 或缺少逐网卡 nics 的 QEMU 使用单次节点级 netstat 补齐
	if rules.TrafficSource == "pve" && (needPveNetLxc || (needPveNetQemu && qemuMissingNICs)) {
		apiPath := fmt.Sprintf("/nodes/%s/netstat", pveNode)
		raw, stderr, err := c.pve.RunJSON(ctx, "pvesh", "get", apiPath, "--output-format", "json")
		if err != nil {
			// netstat 权限不足或接口不可用时安全降级：仅标记缺少逐网卡数据，不回退整机流量，也不阻断 CPU 防护与已有恢复。
			logx.Once("pvesh-netstat:"+pveNode+":"+stderr, "pvesh %s 不可用，已暂停缺少逐网卡数据实例的网络超限判定：%v (%s)", apiPath, err, stderr)
		} else if err := applyNetstat(raw, byKey, out); err != nil {
			logx.Once("pvesh-netstat-parse:"+pveNode, "解析 netstat 输出失败：%v", err)
		}
	}

	// 4. Agent 公网过滤模式：复用现有 nftables 公网计数器，排除私网与 VPC，绝不重复建表也不改变计费基线
	if needAgentNet {
		if c.accounting == nil || rules.TrafficTargets == nil {
			logx.Once("agent-traffic-missing", "Agent 公网过滤目标不可用，暂停网络超限判定")
		} else {
			samples, err := c.accounting.CollectProtection(ctx, c.pve, rules.TrafficTargets)
			if err != nil {
				logx.Once("agent-traffic-collect:"+err.Error(), "采集宿主机公网过滤流量失败，暂停网络超限判定：%v", err)
			} else {
				applyAgentPublicTraffic(samples, byName, out)
			}
		}
	}

	// 新进程中的 vmstatus 没有上次 CPU 时间差。使用常驻 pvestatd
	// 发布到集群的样本，禁止将一次性 pvesh 的初始零值当成真实负载。
	if needCPU {
		raw, stderr, err := c.pve.RunJSON(ctx, "pvesh", "get", "/cluster/resources", "--type", "vm", "--output-format", "json")
		if err == nil {
			err = applyClusterCPU(raw, pveNode, byKey, out)
		}
		if err != nil && collectErr == nil {
			collectErr = fmt.Errorf("采集 PVE 集群 CPU 指标失败：%w (%s)", err, stderr)
		}
	}
	return out, collectErr
}

func applyClusterCPU(raw []byte, node string, byKey map[GuestKey]*InstanceRule, out map[GuestKey]GuestSample) error {
	var rows []map[string]json.RawMessage
	if err := json.Unmarshal(raw, &rows); err != nil {
		return err
	}
	for _, row := range rows {
		vmid, ok := parseUint64Strict(row["vmid"])
		if !ok || vmid < 100 || vmid > math.MaxInt32 || parseStringStrict(row["node"]) != node || parseStringStrict(row["status"]) != "running" {
			continue
		}
		key := GuestKey{Type: parseStringStrict(row["type"]), VMID: int(vmid)}
		inst := byKey[key]
		if inst == nil || inst.CPU == nil || !inst.CPU.Enabled {
			continue
		}
		ratio, cpuOK := parseFloat64Strict(row["cpu"])
		cpus, coresOK := parseFloat64Strict(row["maxcpu"])
		uptime, uptimeOK := parseUint64Strict(row["uptime"])
		if !cpuOK || ratio < 0 || !coresOK || cpus <= 0 || !uptimeOK || uptime == 0 || uptime > math.MaxInt64 {
			continue
		}
		sample, exists := out[key]
		if !exists {
			sample = GuestSample{VMID: key.VMID, Type: key.Type, Running: true, Uptime: int64(uptime)}
		}
		// 节点列表能更快发现刚刚关机或重启的实例。
		if !sample.Running || (sample.Uptime > 0 && int64(uptime) > sample.Uptime+5) {
			continue
		}
		sample.CPURatio, sample.CPUs, sample.CPUValid = ratio, cpus, true
		sample.CPUUptime = int64(uptime)
		out[key] = sample
	}
	return nil
}

// allowedPublicNICs 严格白名单过滤：只允许 net0 与 net1，完全排除 net2（VPC）及其他未知网卡。
func allowedPublicNICs(inst *InstanceRule) map[string]bool {
	allowed := map[string]bool{}
	if len(inst.PublicNICs) == 0 {
		allowed["net0"] = true
		return allowed
	}
	for _, n := range inst.PublicNICs {
		if n == "net0" || n == "net1" {
			allowed[n] = true
		}
	}
	return allowed
}

func parseGuestList(
	raw []byte,
	guestType string,
	byKey map[GuestKey]*InstanceRule,
	out map[GuestKey]GuestSample,
	extractQemuNICs bool,
	qemuMissingNICs *bool,
) error {
	var rows []map[string]json.RawMessage
	if err := json.Unmarshal(raw, &rows); err != nil {
		return err
	}
	for _, row := range rows {
		vmidU64, ok := parseUint64Strict(row["vmid"])
		if !ok || vmidU64 < 100 || vmidU64 > math.MaxInt32 {
			continue
		}
		vmid := int(vmidU64)
		key := GuestKey{Type: guestType, VMID: vmid}
		inst, wanted := byKey[key]
		if !wanted {
			continue
		}
		status := strings.ToLower(strings.TrimSpace(parseStringStrict(row["status"])))
		running := status == "running"

		uptimeU64, _ := parseUint64Strict(row["uptime"])
		var uptime int64
		if uptimeU64 <= math.MaxInt64 {
			uptime = int64(uptimeU64)
		}

		sample := GuestSample{
			VMID:    vmid,
			Type:    guestType,
			Running: running,
			Uptime:  uptime,
		}

		if running && diskEnabled(inst) {
			rd, readOK := parseUint64Strict(row["diskread"])
			wr, writeOK := parseUint64Strict(row["diskwrite"])
			sample.DiskBytes = [2]uint64{rd, wr}
			sample.DiskValid = uptime > 0 && readOK && writeOK
		}
		if guestType == "qemu" && extractQemuNICs && running && inst.Network != nil && inst.Network.Enabled {
			if rx, tx, nicKey, ok := parseQemuNICs(row["nics"], vmid, allowedPublicNICs(inst), &sample.perNIC); ok {
				sample.NetRx = rx
				sample.NetTx = tx
				sample.NetValid = true
				sample.NetGen = "pve-qemu-nics"
				sample.NICSetKey = nicKey
			} else {
				*qemuMissingNICs = true
			}
		}

		out[key] = sample
	}
	return nil
}

// parseQemuNICs 解析 /nodes/{node}/qemu?full=1 的 nics 对象，仅统计 tap{vmid}i0 与 tap{vmid}i1，
// 严格排除 tap{vmid}i2（VPC）与未知网卡。
func parseQemuNICs(raw json.RawMessage, vmid int, allowed map[string]bool, perNIC *nicCounters) (uint64, uint64, string, bool) {
	if len(raw) == 0 || string(raw) == "null" {
		return 0, 0, "", false
	}
	var nicMap map[string]map[string]json.RawMessage
	if err := json.Unmarshal(raw, &nicMap); err != nil || len(nicMap) == 0 {
		return 0, 0, "", false
	}
	tap0 := fmt.Sprintf("tap%di0", vmid)
	tap1 := fmt.Sprintf("tap%di1", vmid)

	var totalRx, totalTx uint64
	var found []string
	for dev, stats := range nicMap {
		var logical string
		switch dev {
		case tap0:
			logical = "net0"
		case tap1:
			logical = "net1"
		default:
			// 明确忽略 tap{vmid}i2（VPC）及所有非受管公网网卡
			continue
		}
		if !allowed[logical] {
			continue
		}
		rx, rxOK := parseUint64Strict(stats["netin"])
		tx, txOK := parseUint64Strict(stats["netout"])
		if !rxOK || !txOK {
			return 0, 0, "", false
		}
		if rx > math.MaxUint64-totalRx || tx > math.MaxUint64-totalTx {
			return 0, 0, "", false
		}
		totalRx += rx
		totalTx += tx
		perNIC.set(logical, rx, tx)
		found = append(found, dev)
	}
	if len(found) == 0 || len(found) != len(allowed) {
		return 0, 0, "", false
	}
	sort.Strings(found)
	return totalRx, totalTx, strings.Join(found, ","), true
}

// applyNetstat 解析 /nodes/{node}/netstat 响应：
// dev 为 net0 / net1 / net2，in / out 已是实例视角；
// 仅汇总白名单内的 net0 / net1，严格排除 net2（VPC），并按 (vmid, dev) 去重避免重复累计。
func applyNetstat(raw []byte, byKey map[GuestKey]*InstanceRule, out map[GuestKey]GuestSample) error {
	var rows []map[string]json.RawMessage
	if err := json.Unmarshal(raw, &rows); err != nil {
		return err
	}
	type nicPair struct {
		rx uint64
		tx uint64
	}
	// vmid -> dev -> counters（严格去重）
	byVM := map[int]map[string]nicPair{}
	invalidVM := map[int]bool{}

	for _, row := range rows {
		vmidU64, ok := parseUint64Strict(row["vmid"])
		if !ok || vmidU64 < 100 || vmidU64 > math.MaxInt32 {
			continue
		}
		vmid := int(vmidU64)
		dev := strings.TrimSpace(parseStringStrict(row["dev"]))
		// 严格只识别公网网卡 net0 与 net1，绝不统计 net2（VPC）或未知网卡
		if dev != "net0" && dev != "net1" {
			continue
		}
		rx, rxOK := parseUint64Strict(row["in"])
		tx, txOK := parseUint64Strict(row["out"])
		if !rxOK || !txOK {
			invalidVM[vmid] = true
			continue
		}
		if byVM[vmid] == nil {
			byVM[vmid] = map[string]nicPair{}
		}
		// 若同一 (vmid, dev) 出现重复行，仅保留一次（不叠加）
		byVM[vmid][dev] = nicPair{rx: rx, tx: tx}
	}

	for key, inst := range byKey {
		sample, exists := out[key]
		if !exists || !sample.Running || sample.NetValid {
			continue
		}
		if inst.Network == nil || !inst.Network.Enabled {
			continue
		}
		if invalidVM[key.VMID] {
			continue
		}
		devs := byVM[key.VMID]
		if len(devs) == 0 {
			continue
		}
		allowed := allowedPublicNICs(inst)
		var totalRx, totalTx uint64
		var found []string
		for dev, pair := range devs {
			if !allowed[dev] {
				continue
			}
			if pair.rx > math.MaxUint64-totalRx || pair.tx > math.MaxUint64-totalTx {
				break
			}
			totalRx += pair.rx
			totalTx += pair.tx
			sample.perNIC.set(dev, pair.rx, pair.tx)
			found = append(found, dev)
		}
		if len(found) == 0 || len(found) != len(allowed) {
			continue
		}
		sort.Strings(found)
		sample.NetRx = totalRx
		sample.NetTx = totalTx
		sample.NetValid = true
		sample.NetGen = "pve-netstat"
		sample.NICSetKey = strings.Join(found, ",")
		out[key] = sample
	}
	return nil
}

// applyAgentPublicTraffic 将宿主机 nftables 公网过滤计数（eth0 / eth1，已排除私网与 VPC）映射到实例采样。
func applyAgentPublicTraffic(samples []traffic.Sample, byName map[string]*InstanceRule, out map[GuestKey]GuestSample) {
	for _, ts := range samples {
		if ts.Scope != traffic.Scope {
			continue
		}
		inst, ok := byName[ts.Name]
		if !ok {
			continue
		}
		key := GuestKey{Type: inst.Type, VMID: inst.VMID}
		sample, exists := out[key]
		if !exists || !sample.Running {
			continue
		}
		allowed := allowedPublicNICs(inst)
		var totalRx, totalTx uint64
		var found []string
		var gens []string
		for _, pair := range []struct {
			iface   string
			logical string
		}{{"eth0", "net0"}, {"eth1", "net1"}} {
			if !allowed[pair.logical] {
				continue
			}
			c, exists := ts.Interfaces[pair.iface]
			if !exists || c.Generation == "" {
				continue
			}
			if c.Rx > math.MaxUint64-totalRx || c.Tx > math.MaxUint64-totalTx {
				break
			}
			totalRx += c.Rx
			totalTx += c.Tx
			sample.perNIC.set(pair.logical, c.Rx, c.Tx)
			found = append(found, pair.iface)
			gens = append(gens, pair.iface+":"+c.Generation)
		}
		if len(found) == 0 || len(found) != len(allowed) {
			continue
		}
		sample.NetRx = totalRx
		sample.NetTx = totalTx
		sample.NetValid = true
		sample.NetGen = strings.Join(gens, ";")
		sample.NICSetKey = strings.Join(found, ",")
		out[key] = sample
	}
}

func parseStringStrict(raw json.RawMessage) string {
	if len(raw) == 0 || string(raw) == "null" {
		return ""
	}
	var s string
	if err := json.Unmarshal(raw, &s); err == nil {
		return s
	}
	return ""
}

// parseUint64Strict 严格解析非负 64 位整数（支持 JSON 数字与十进制整数字符串），
// 拒绝负数、小数、科学计数法或非法字符。
func parseUint64Strict(raw json.RawMessage) (uint64, bool) {
	s := strings.TrimSpace(string(raw))
	if s == "" || s == "null" {
		return 0, false
	}
	if len(s) >= 2 && s[0] == '"' && s[len(s)-1] == '"' {
		var unquoted string
		if err := json.Unmarshal(raw, &unquoted); err != nil {
			return 0, false
		}
		s = strings.TrimSpace(unquoted)
	}
	if s == "" {
		return 0, false
	}
	for i := 0; i < len(s); i++ {
		if s[i] < '0' || s[i] > '9' {
			return 0, false
		}
	}
	v, err := strconv.ParseUint(s, 10, 64)
	if err != nil {
		return 0, false
	}
	return v, true
}

func parseFloat64Strict(raw json.RawMessage) (float64, bool) {
	s := strings.TrimSpace(string(raw))
	if s == "" || s == "null" {
		return 0, false
	}
	if len(s) >= 2 && s[0] == '"' && s[len(s)-1] == '"' {
		var unquoted string
		if err := json.Unmarshal(raw, &unquoted); err != nil {
			return 0, false
		}
		s = strings.TrimSpace(unquoted)
	}
	v, err := strconv.ParseFloat(s, 64)
	if err != nil || math.IsNaN(v) || math.IsInf(v, 0) {
		return 0, false
	}
	return v, true
}

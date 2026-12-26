package protection

import (
	"context"
	"errors"
	"math"
	"strings"
	"testing"
	"time"

	"github.com/paledove/agent/internal/pve"
	"github.com/paledove/agent/internal/traffic"
)

func TestMbpsToRateAndFormat(t *testing.T) {
	cases := []struct {
		mbps int
		mbs  float64
		ok   bool
		str  string
	}{
		{100, 12.5, true, "12.5"},
		{50, 6.25, true, "6.25"},
		{10, 1.25, true, "1.25"},
		{2, 0.25, true, "0.25"},
		{1, 0.125, true, "0.125"},
		{8, 1.0, true, "1"},
		{0, 0, false, ""},
	}
	for _, tc := range cases {
		got, ok := MbpsToRateMBS(tc.mbps)
		if ok != tc.ok || math.Abs(got-tc.mbs) > 1e-9 {
			t.Fatalf("MbpsToRateMBS(%d) = (%v, %v), want (%v, %v)", tc.mbps, got, ok, tc.mbs, tc.ok)
		}
		if s := FormatRateMBS(got); s != tc.str {
			t.Fatalf("FormatRateMBS(%v) = %q, want %q", got, s, tc.str)
		}
	}
}

func TestUpdateNICRatePreservesAllParameters(t *testing.T) {
	orig := "virtio=AA:BB:CC:DD:EE:FF,bridge=vmbr0,firewall=1,tag=100,mtu=1450,queues=4,rate=12.5,link_down=0,custom=foo"
	next, changed := UpdateNICRate(orig, float64Ptr(1.25))
	if !changed {
		t.Fatalf("expected changed=true")
	}
	want := "virtio=AA:BB:CC:DD:EE:FF,bridge=vmbr0,firewall=1,tag=100,mtu=1450,queues=4,rate=1.25,link_down=0,custom=foo"
	if next != want {
		t.Fatalf("got %q, want %q", next, want)
	}
	// 相同 rate 不应重复触发变更
	if _, ch2 := UpdateNICRate(next, float64Ptr(1.25)); ch2 {
		t.Fatalf("expected no-op when rate already matches")
	}
	// 取消 rate（nil）应保留所有其余参数
	noRate, ch3 := UpdateNICRate(next, nil)
	if !ch3 || strings.Contains(noRate, "rate=") || !strings.Contains(noRate, "tag=100") || !strings.Contains(noRate, "custom=foo") {
		t.Fatalf("unexpected remove rate result: %q changed=%v", noRate, ch3)
	}
	// LXC 网卡带 ip / gw 完整保留
	lxcOrig := "name=eth0,bridge=vmbr0,hwaddr=BC:24:11:01:02:03,ip=10.10.0.5/24,gw=10.10.0.1"
	lxcNext, ch4 := UpdateNICRate(lxcOrig, float64Ptr(0.125))
	if !ch4 || lxcNext != lxcOrig+",rate=0.125" {
		t.Fatalf("unexpected lxc net0 update: %q", lxcNext)
	}
}

func TestNetworkPriorityOverlay(t *testing.T) {
	// 套餐 100 Mbps，防护 10 Mbps，流量超额限速 5 Mbps => 实际生效 5 Mbps
	if got := EffectiveTargetBandwidthMbps(100, 100, true, 5, intPtr(10)); got != 5 {
		t.Fatalf("got %d, want 5", got)
	}
	// 防护到期后（cap=nil），仍然保持超额限速 5 Mbps
	if got := EffectiveTargetBandwidthMbps(100, 100, true, 5, nil); got != 5 {
		t.Fatalf("got %d, want 5", got)
	}
	// 流量额度重置后（throttled=false），恢复套餐 100 Mbps
	if got := EffectiveTargetBandwidthMbps(100, 100, false, 5, nil); got != 100 {
		t.Fatalf("got %d, want 100", got)
	}
	// 管理员将套餐调整为 50 Mbps 后防护恢复 => 50 Mbps
	if got := EffectiveTargetBandwidthMbps(50, 50, false, 5, nil); got != 50 {
		t.Fatalf("got %d, want 50", got)
	}
	// 非对称套餐：入站 200 Mbps，出站 100 Mbps => PVE 有效基础带宽 100 Mbps
	if got := EffectiveBaseBandwidthMbps(200, 100); got != 100 {
		t.Fatalf("asymmetric base got %d, want 100", got)
	}
}

func TestEvaluateNetworkInboundOutboundAndCounterReset(t *testing.T) {
	inst := &InstanceRule{
		InstanceID:   2,
		VMID:         102,
		Name:         "pd-net",
		Type:         "qemu",
		BandwidthIn:  200, // 非对称套餐，有效基础带宽为 100 Mbps
		BandwidthOut: 100,
		Network: &Rule{
			Enabled:         true,
			Threshold:       90,
			DurationMinutes: 2,
			Limit:           10,
			RecoveryMinutes: 30,
		},
	}
	st := &ResourceState{Status: StatusNormal}
	base := &NetBaseline{}
	now := time.Date(2026, 12, 19, 10, 0, 0, 0, time.UTC)
	mono := 10 * time.Second

	// 首次采样仅建立基线
	s0 := GuestSample{Running: true, NetValid: true, NetRx: 1000, NetTx: 1000, NetGen: "g1", NICSetKey: "tap102i0", Uptime: 100}
	dec := EvaluateNetwork(inst, st, base, s0, true, now, mono, 45*time.Second)
	if dec.NeedApply || st.Status != StatusNormal {
		t.Fatalf("first sample should only baseline, got %s", st.Status)
	}

	// 单方向入站超限：12 秒内 rx 增加 142.5 MB => 142_500_000 * 8 / 12 / 1e6 = 95 Mbps >= 90 Mbps（使用真实间隔 12s！）
	mono += 12 * time.Second
	now = now.Add(12 * time.Second)
	s1 := GuestSample{Running: true, NetValid: true, NetRx: 1000 + 142_500_000, NetTx: 1000, NetGen: "g1", NICSetKey: "tap102i0", Uptime: 112}
	dec = EvaluateNetwork(inst, st, base, s1, true, now, mono, 45*time.Second)
	if dec.NeedApply || st.Status != StatusObserving {
		t.Fatalf("expected OBSERVING on inbound exceedance, got status=%s mbps=%v", st.Status, st.CurrentMbps)
	}

	// 计数器重置（小于上一次）：中断观察，不能误触发
	mono += 10 * time.Second
	now = now.Add(10 * time.Second)
	sReset := GuestSample{Running: true, NetValid: true, NetRx: 500, NetTx: 500, NetGen: "g1", NICSetKey: "tap102i0", Uptime: 122}
	dec = EvaluateNetwork(inst, st, base, sReset, true, now, mono, 45*time.Second)
	if dec.NeedApply || st.Status != StatusNormal {
		t.Fatalf("counter reset must clear OBSERVING, got status=%s", st.Status)
	}

	// 单方向出站持续 2 分钟超限（每 10 秒 115_000_000 字节 = 92 Mbps）=> 触发 10 Mbps 限速
	tx := uint64(500)
	for i := 1; i <= 13; i++ {
		mono += 10 * time.Second
		now = now.Add(10 * time.Second)
		tx += 115_000_000
		s := GuestSample{Running: true, NetValid: true, NetRx: 500, NetTx: tx, NetGen: "g1", NICSetKey: "tap102i0", Uptime: int64(122 + i*10)}
		dec = EvaluateNetwork(inst, st, base, s, true, now, mono, 45*time.Second)
		if i < 13 && dec.NeedApply {
			t.Fatalf("triggered too early at sample %d", i)
		}
	}
	if !dec.NeedApply || dec.TargetLimit == nil || *dec.TargetLimit != 10 {
		t.Fatalf("expected outbound trigger limit=10, got %+v", dec)
	}
}

func TestCollectorExcludesVPCNet2AndHandlesMissingOrDeniedNetstat(t *testing.T) {
	// 模拟 pvesh：
	// - QEMU 101 有 tap101i0 (公网 1000)、tap101i1 (IPv6 2000)、tap101i2 (VPC 999_999_999_999!)
	// - LXC 102 通过 netstat 返回 net0、net1（含重复条目测试去重）和 net2 (VPC 超大流量)，且 vmid/in/out 混用字符串和数字
	// - QEMU 103 缺少逐网卡 nics 且只有整机 netin/netout，测试绝不回退总流量
	pveClient := pve.New()
	netstatErr := false
	pveClient.RunSeparate = func(_ context.Context, _ string, args ...string) ([]byte, string, error) {
		if len(args) >= 2 && args[0] == "get" {
			switch args[1] {
			case "/cluster/resources":
				return []byte(`[{"node":"pve","type":"lxc","vmid":102,"status":"running","uptime":500,"cpu":0.3,"maxcpu":2}]`), "", nil
			case "/nodes/pve/qemu":
				return []byte(`[
					{
						"vmid": "101",
						"status": "running",
						"cpu": 0.5,
						"cpus": 4,
						"uptime": "3600",
						"netin": 999999999999,
						"netout": 999999999999,
						"nics": {
							"tap101i0": {"netin": 1000, "netout": "2000"},
							"tap101i1": {"netin": "3000", "netout": 4000},
							"tap101i2": {"netin": 999000000000, "netout": 999000000000}
						}
					},
					{
						"vmid": 103,
						"status": "running",
						"cpu": 0.2,
						"cpus": 2,
						"uptime": 100,
						"netin": 999000000000,
						"netout": 999000000000
					}
				]`), "", nil
			case "/nodes/pve/lxc":
				return []byte(`[
					{
						"vmid": 102,
						"status": "running",
						"cpu": 0.3,
						"cpus": 2,
						"uptime": 500,
						"netin": 888000000000,
						"netout": 888000000000
					}
				]`), "", nil
			case "/nodes/pve/netstat":
				if netstatErr {
					return nil, "403 Permission check failed (/nodes/pve, Sys.Audit)", errors.New("exit status 255")
				}
				return []byte(`[
					{"vmid": "102", "dev": "net0", "in": "5000", "out": 6000},
					{"vmid": "102", "dev": "net0", "in": "5000", "out": 6000},
					{"vmid": 102, "dev": "net1", "in": 7000, "out": "8000"},
					{"vmid": 102, "dev": "net2", "in": 999000000000, "out": 999000000000}
				]`), "", nil
			}
		}
		return nil, "unexpected command", errors.New("unexpected")
	}

	rules := &NodeRules{
		PVENode:       "pve",
		TrafficSource: "pve",
		Instances: []InstanceRule{
			{
				InstanceID: 1, VMID: 101, Name: "vm101", Type: "qemu", Cores: 4, BandwidthIn: 100, BandwidthOut: 100,
				PublicNICs: []string{"net0", "net1"},
				Network:    &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 10, RecoveryMinutes: 30},
			},
			{
				InstanceID: 2, VMID: 102, Name: "ct102", Type: "lxc", Cores: 2, BandwidthIn: 100, BandwidthOut: 100,
				CPU:        &Rule{Enabled: true},
				PublicNICs: []string{"net0", "net1"},
				Network:    &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 10, RecoveryMinutes: 30},
			},
			{
				InstanceID: 3, VMID: 103, Name: "vm103", Type: "qemu", Cores: 2, BandwidthIn: 100, BandwidthOut: 100,
				PublicNICs: []string{"net0"},
				Network:    &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 10, RecoveryMinutes: 30},
			},
		},
	}

	col := NewPVECollector(pveClient, nil)
	col.localNode = "pve"
	samples, err := col.Collect(context.Background(), rules)
	if err != nil {
		t.Fatalf("Collect error: %v", err)
	}

	// QEMU 101: 只统计 tap101i0 + tap101i1，完全排除 tap101i2
	s101 := samples[GuestKey{Type: "qemu", VMID: 101}]
	if !s101.NetValid || s101.NetRx != 4000 || s101.NetTx != 6000 {
		t.Fatalf("vm101 unexpected net: %+v", s101)
	}
	var baseline NetBaseline
	computeNetMbps(&baseline, s101, time.Second, 45*time.Second)
	s101.perNIC[0][0] = 5
	s101.perNIC[1][0] += 200_000_000
	s101.NetRx = s101.perNIC[0][0] + s101.perNIC[1][0]
	if _, ok := computeNetMbps(&baseline, s101, 11*time.Second, 45*time.Second); ok {
		t.Fatal("a reset on net0 must invalidate the sample even when net1 compensates")
	}
	var counters nicCounters
	if _, _, _, ok := parseQemuNICs([]byte(`{"tap101i0":{"netin":1,"netout":1}}`), 101, allowedPublicNICs(&rules.Instances[0]), &counters); ok {
		t.Fatal("missing expected public net1 must invalidate the sample")
	}
	// LXC 102: net0 + net1 且去重，排除 net2
	s102 := samples[GuestKey{Type: "lxc", VMID: 102}]
	if !s102.NetValid || s102.NetRx != 12000 || s102.NetTx != 14000 {
		t.Fatalf("ct102 unexpected net: %+v", s102)
	}
	// QEMU 103: 无逐网卡计数，禁止回退整机 netin/netout
	s103 := samples[GuestKey{Type: "qemu", VMID: 103}]
	if s103.NetValid {
		t.Fatalf("vm103 without per-NIC counters must have NetValid=false, got %+v", s103)
	}

	// netstat 权限不足时安全降级：LXC 102 的 NetValid=false，不影响 QEMU 101 与 CPU 采样
	netstatErr = true
	samples2, err := col.Collect(context.Background(), rules)
	if err != nil {
		t.Fatalf("netstat permission failure should degrade safely, got err: %v", err)
	}
	if samples2[GuestKey{Type: "lxc", VMID: 102}].NetValid {
		t.Fatalf("expected ct102 NetValid=false when netstat fails")
	}
	if !samples2[GuestKey{Type: "lxc", VMID: 102}].CPUValid {
		t.Fatalf("expected ct102 CPUValid=true even when netstat fails")
	}
}

func TestApplyAgentPublicTrafficExcludesPrivateAndVPC(t *testing.T) {
	byName := map[string]*InstanceRule{
		"vm-pub": {
			InstanceID: 10, VMID: 201, Name: "vm-pub", Type: "qemu",
			PublicNICs: []string{"net0", "net1"},
		},
	}
	out := map[GuestKey]GuestSample{
		{Type: "qemu", VMID: 201}: {VMID: 201, Type: "qemu", Running: true},
	}
	applyAgentPublicTraffic([]traffic.Sample{
		{
			Name:  "vm-pub",
			Scope: traffic.Scope,
			Interfaces: map[string]traffic.Counter{
				"eth0": {Generation: "g1", Rx: 100, Tx: 200},
				"eth1": {Generation: "g2", Rx: 300, Tx: 400},
				"eth2": {Generation: "g3", Rx: 99999999, Tx: 99999999}, // VPC 网卡必须忽略
			},
		},
	}, byName, out)
	got := out[GuestKey{Type: "qemu", VMID: 201}]
	if !got.NetValid || got.NetRx != 400 || got.NetTx != 600 || got.NetGen != "eth0:g1;eth1:g2" {
		t.Fatalf("unexpected agent public traffic mapping: %+v", got)
	}
}

func TestStrictUint64ParsingRejectsInvalid(t *testing.T) {
	for _, bad := range []string{`-1`, `"-5"`, `12.5`, `"12.5"`, `null`, `""`, `"abc"`, `1e5`} {
		if _, ok := parseUint64Strict([]byte(bad)); ok {
			t.Fatalf("expected %s to be rejected", bad)
		}
	}
	for _, good := range []struct {
		raw  string
		want uint64
	}{
		{`0`, 0},
		{`"0"`, 0},
		{`18446744073709551615`, math.MaxUint64},
		{`"18446744073709551615"`, math.MaxUint64},
	} {
		v, ok := parseUint64Strict([]byte(good.raw))
		if !ok || v != good.want {
			t.Fatalf("parseUint64Strict(%s) = (%d, %v), want (%d, true)", good.raw, v, ok, good.want)
		}
	}
}

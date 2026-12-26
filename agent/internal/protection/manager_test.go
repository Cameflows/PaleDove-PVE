package protection

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/paledove/agent/internal/config"
	"github.com/paledove/agent/internal/panel"
)

type fakeClock struct {
	mu   sync.Mutex
	now  time.Time
	mono time.Duration
}

func newFakeClock() *fakeClock {
	return &fakeClock{
		now:  time.Date(2026, 12, 19, 12, 0, 0, 0, time.UTC),
		mono: 10 * time.Second,
	}
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *fakeClock) Mono() time.Duration {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.mono
}

func (c *fakeClock) Advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.now = c.now.Add(d)
	c.mono += d
}

type fakeCollector struct {
	mu      sync.Mutex
	samples map[GuestKey]GuestSample
	err     error
}

func (c *fakeCollector) Collect(_ context.Context, _ *NodeRules) (map[GuestKey]GuestSample, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	cp := map[GuestKey]GuestSample{}
	for k, v := range c.samples {
		cp[k] = v
	}
	return cp, c.err
}

type fakeExecutor struct {
	mu       sync.Mutex
	configs  map[GuestKey]GuestConfigSnapshot
	calls    []ApplyRequest
	failNext error
}

func (e *fakeExecutor) ReadConfig(_ context.Context, _ string, guestType string, vmid int) (GuestConfigSnapshot, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	cfg, ok := e.configs[GuestKey{Type: guestType, VMID: vmid}]
	if !ok {
		return GuestConfigSnapshot{}, errors.New("guest not found")
	}
	return cfg, nil
}

func (e *fakeExecutor) Apply(_ context.Context, req ApplyRequest) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.failNext != nil {
		err := e.failNext
		e.failNext = nil
		return err
	}
	k := GuestKey{Type: req.GuestType, VMID: req.VMID}
	cfg := e.configs[k]
	// 与实际 PVEExecutor 一致，只记录真实变更，重放已生效的配置时不写入。
	if req.DiskLimits == nil && !req.UpdateNetwork && req.SetCPULimit != nil && cfg.HasCPULimit && *req.SetCPULimit == cfg.CPULimit {
		return nil
	}
	e.calls = append(e.calls, req)
	if cfg.Raw == nil {
		cfg.Raw = map[string]string{}
	}
	if req.SetCPULimit != nil {
		cfg.CPULimit = *req.SetCPULimit
		cfg.HasCPULimit = true
		cfg.Raw["cpulimit"] = FormatCPULimit(*req.SetCPULimit)
	}
	if req.UpdateNetwork {
		for _, nic := range sanitizePublicNICs(req.PublicNICs) {
			if raw, ok := cfg.Raw[nic]; ok {
				next, _ := UpdateNICRate(raw, req.TargetNetRateMBS)
				cfg.Raw[nic] = next
			}
		}
	}
	e.configs[k] = cfg
	return nil
}

type fakePanel struct {
	mu         sync.Mutex
	signed     bool
	nodeID     int
	panelURL   string
	offline    bool
	rules      *NodeRules
	fetchErr   error
	reports    []StateReport
	reportResp *StateReportResponse
	reportErr  error
}

func (p *fakePanel) Signed() bool     { return p.signed }
func (p *fakePanel) NodeID() int      { return p.nodeID }
func (p *fakePanel) PanelURL() string { return p.panelURL }

func (p *fakePanel) FetchRules(_ context.Context) (*NodeRules, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.offline {
		return nil, errors.New("dial tcp: panel unreachable")
	}
	if p.fetchErr != nil {
		return nil, p.fetchErr
	}
	raw, _ := json.Marshal(p.rules)
	var cp NodeRules
	_ = json.Unmarshal(raw, &cp)
	return &cp, nil
}

func (p *fakePanel) ReportState(_ context.Context, rep StateReport) (*StateReportResponse, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.offline {
		return nil, errors.New("dial tcp: panel unreachable")
	}
	if p.reportErr != nil {
		return nil, p.reportErr
	}
	p.reports = append(p.reports, rep)
	if p.reportResp != nil {
		return p.reportResp, nil
	}
	return &StateReportResponse{Accepted: true, Generation: rep.Generation, Version: rep.RuleVersion, Mode: ModeAgent}, nil
}

func TestManagerOfflineTriggerAutoRecoverAndReconnectSync(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "prot")
	clk := newFakeClock()
	col := &fakeCollector{samples: map[GuestKey]GuestSample{}}
	exec := &fakeExecutor{
		configs: map[GuestKey]GuestConfigSnapshot{
			{Type: "qemu", VMID: 101}: {
				CPULimit: 2.0, HasCPULimit: true,
				Raw: map[string]string{
					"cpulimit": "2",
					"net0":     "virtio=AA:BB:CC:DD:EE:01,bridge=vmbr0,rate=12.5",
				},
			},
		},
	}
	fp := &fakePanel{
		signed:   true,
		nodeID:   1,
		panelURL: "https://panel.example.com",
		rules: &NodeRules{
			PanelID: "panel-1", NodeID: 1, PVENode: "pve",
			Mode: ModeAgent, Generation: 2, Version: 1, Interval: 10, TrafficSource: "pve",
			Instances: []InstanceRule{{
				InstanceID: 10, VMID: 101, Name: "pd-10", Type: "qemu",
				Cores: 4, CPUAllowance: intPtr(50), BandwidthIn: 100, BandwidthOut: 100,
				PublicNICs: []string{"net0"},
				CPU:        &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 20, RecoveryMinutes: 30},
				Network:    &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 10, RecoveryMinutes: 30},
			}},
		},
	}
	mgr := NewManager(fp, col, exec, NewFileStore(dir), clk)
	ctx := context.Background()
	if err := mgr.Init(ctx); err != nil {
		t.Fatal(err)
	}
	if err := mgr.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}

	// 面板完全离线！
	fp.offline = true

	// 1. 面板离线期间连续 1 分钟触发 CPU（0.46*4/2=92%）和网络（95 Mbps）防护
	var rx uint64 = 1000
	for i := 0; i <= 7; i++ {
		if i > 0 {
			clk.Advance(10 * time.Second)
			rx += 118_750_000 // 95 Mbps over 10s
		}
		col.samples[GuestKey{Type: "qemu", VMID: 101}] = GuestSample{
			VMID: 101, Type: "qemu", Running: true,
			CPURatio: 0.46, CPUValid: true, CPUs: 4, Uptime: int64(100 + i*10),
			NetRx: rx, NetTx: 1000, NetValid: true, NetGen: "g1", NICSetKey: "tap101i0",
		}
		mgr.Step(ctx)
	}
	snap := mgr.SnapshotState()
	ist := snap.Instances[10]
	if ist.CPU.Status != StatusLimited || ist.CPU.AppliedLimit == nil || *ist.CPU.AppliedLimit != 20 {
		t.Fatalf("expected offline CPU LIMITED=20, got %+v", ist.CPU)
	}
	if ist.Network.Status != StatusLimited || ist.Network.AppliedLimit == nil || *ist.Network.AppliedLimit != 10 {
		t.Fatalf("expected offline Network LIMITED=10, got %+v", ist.Network)
	}
	if ist.CPU.EffectiveLimit == nil || *ist.CPU.EffectiveLimit != 0.8 || ist.Network.EffectiveLimit == nil || *ist.Network.EffectiveLimit != 10 {
		t.Fatalf("missing confirmed PVE limits: %+v", ist)
	}
	if exec.configs[GuestKey{Type: "qemu", VMID: 101}].CPULimit != 0.8 {
		t.Fatalf("expected PVE cpulimit=0.8, got %v", exec.configs[GuestKey{Type: "qemu", VMID: 101}].CPULimit)
	}
	if exec.configs[GuestKey{Type: "qemu", VMID: 101}].Raw["net0"] != "virtio=AA:BB:CC:DD:EE:01,bridge=vmbr0,rate=1.25" {
		t.Fatalf("expected PVE net0 rate=1.25, got %v", exec.configs[GuestKey{Type: "qemu", VMID: 101}].Raw["net0"])
	}

	// 2. 仍在离线状态：30 分钟后到期自动恢复正常基础配置（CPU 2.0 核，网络 12.5 MB/s）
	clk.Advance(31 * time.Minute)
	mgr.Step(ctx)
	snap = mgr.SnapshotState()
	ist = snap.Instances[10]
	if ist.CPU.Status != StatusNormal || ist.CPU.AppliedLimit != nil {
		t.Fatalf("expected offline CPU auto-recovered, got %+v", ist.CPU)
	}
	if ist.Network.Status != StatusNormal || ist.Network.AppliedLimit != nil {
		t.Fatalf("expected offline Network auto-recovered, got %+v", ist.Network)
	}
	if exec.configs[GuestKey{Type: "qemu", VMID: 101}].CPULimit != 2.0 {
		t.Fatalf("expected PVE cpulimit restored to 2.0, got %v", exec.configs[GuestKey{Type: "qemu", VMID: 101}].CPULimit)
	}
	if exec.configs[GuestKey{Type: "qemu", VMID: 101}].Raw["net0"] != "virtio=AA:BB:CC:DD:EE:01,bridge=vmbr0,rate=12.5" {
		t.Fatalf("expected PVE net0 restored to rate=12.5, got %v", exec.configs[GuestKey{Type: "qemu", VMID: 101}].Raw["net0"])
	}

	// 3. 面板重新上线：同步离线期间最终状态与历史事件（触发 + 恢复）
	fp.offline = false
	if err := mgr.FlushReports(ctx, true); err != nil {
		t.Fatalf("FlushReports failed: %v", err)
	}
	if len(fp.reports) == 0 || len(fp.reports[0].Events) < 4 {
		t.Fatalf("expected synced offline events (2 trigger + 2 recover), got %+v", fp.reports)
	}
}

func TestManagerRestartPreservesUnexpiredRestoresExpiredAndReconcilesCrash(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "prot")
	clk := newFakeClock()
	nowMs := clk.Now().UnixMilli()

	store := NewFileStore(dir)
	rules := &NodeRules{
		PanelID: "panel-1", NodeID: 1, PVENode: "pve",
		Mode: ModeAgent, Generation: 2, Version: 5, Interval: 10, TrafficSource: "pve",
		Instances: []InstanceRule{
			{
				InstanceID: 1, VMID: 101, Name: "unexpired", Type: "qemu", Cores: 4, CPUAllowance: intPtr(50),
				CPU: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 5, Limit: 20, RecoveryMinutes: 30},
			},
			{
				InstanceID: 2, VMID: 102, Name: "expired", Type: "qemu", Cores: 4, CPUAllowance: nil,
				CPU: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 5, Limit: 20, RecoveryMinutes: 30},
			},
			{
				InstanceID: 3, VMID: 103, Name: "crash-after-pve", Type: "qemu", Cores: 4, CPUAllowance: intPtr(100),
				CPU: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 5, Limit: 20, RecoveryMinutes: 30},
			},
		},
	}
	_ = store.SaveRules(rules)

	unexpiredUntil := nowMs + int64(20*time.Minute/time.Millisecond)
	crashUntil := nowMs + int64(30*time.Minute/time.Millisecond)
	_ = store.SaveState(&PersistentState{
		PanelID: "panel-1", PanelURL: "https://panel.example.com", NodeID: 1,
		Mode: ModeAgent, Generation: 2, Seq: 10,
		Instances: map[int]*InstanceState{
			1: {
				InstanceID: 1, VMID: 101, Name: "unexpired", Type: "qemu",
				CPU:     ResourceState{Status: StatusLimited, AppliedLimit: intPtr(20), Until: unexpiredUntil, TriggeredAt: nowMs - 600_000},
				Network: ResourceState{Status: StatusObserving, ObservingSince: nowMs - 30_000}, // 未触发观察计时重启后须清零
			},
			2: {
				InstanceID: 2, VMID: 102, Name: "expired", Type: "qemu",
				CPU: ResourceState{Status: StatusLimited, AppliedLimit: intPtr(20), Until: nowMs - 1000, TriggeredAt: nowMs - 1_801_000},
			},
			3: {
				// 模拟写入 PVE cpulimit=0.8 成功但 Agent 随后崩溃，只留下了 PendingIntent
				InstanceID: 3, VMID: 103, Name: "crash-after-pve", Type: "qemu",
				CPU: ResourceState{
					Status: StatusObserving,
					PendingIntent: &PendingIntent{
						Action: "APPLY", TargetCPULimit: float64Ptr(0.8),
						AppliedLimit: intPtr(20), Until: crashUntil, TriggeredAt: nowMs - 5000,
						Reason: "crash test", CreatedAt: nowMs - 5000,
					},
				},
			},
		},
	})

	exec := &fakeExecutor{
		configs: map[GuestKey]GuestConfigSnapshot{
			{Type: "qemu", VMID: 101}: {CPULimit: 0.8, HasCPULimit: true, Raw: map[string]string{"cpulimit": "0.8"}},
			{Type: "qemu", VMID: 102}: {CPULimit: 0.8, HasCPULimit: true, Raw: map[string]string{"cpulimit": "0.8"}},
			{Type: "qemu", VMID: 103}: {CPULimit: 0.8, HasCPULimit: true, Raw: map[string]string{"cpulimit": "0.8"}}, // PVE 已写入
		},
	}
	// 面板离线：验证重启恢复完全不等待面板心跳！
	fp := &fakePanel{signed: true, nodeID: 1, panelURL: "https://panel.example.com", offline: true}
	mgr := NewManager(fp, &fakeCollector{}, exec, NewFileStore(dir), clk)
	if err := mgr.Init(context.Background()); err != nil {
		t.Fatalf("Init failed: %v", err)
	}

	snap := mgr.SnapshotState()
	// 1. 未到期限制保持原有 Until，未触发观察计时已重置
	if snap.Instances[1].CPU.Status != StatusLimited || snap.Instances[1].CPU.Until != unexpiredUntil {
		t.Fatalf("unexpired cap altered: %+v", snap.Instances[1].CPU)
	}
	if snap.Instances[1].Network.Status != StatusNormal || snap.Instances[1].Network.ObservingSince != 0 {
		t.Fatalf("pre-restart observation must be cleared: %+v", snap.Instances[1].Network)
	}
	// 2. 已到期限制立即恢复为 0（未设置基础配额）
	if snap.Instances[2].CPU.Status != StatusNormal || snap.Instances[2].CPU.AppliedLimit != nil {
		t.Fatalf("expired cap should be restored on startup: %+v", snap.Instances[2].CPU)
	}
	if exec.configs[GuestKey{Type: "qemu", VMID: 102}].CPULimit != 0 {
		t.Fatalf("expected VMID 102 restored to cpulimit=0, got %v", exec.configs[GuestKey{Type: "qemu", VMID: 102}].CPULimit)
	}
	// 3. 写入 PVE 后崩溃的场景对账为 LIMITED 且不重复写入 PVE
	if snap.Instances[3].CPU.Status != StatusLimited || snap.Instances[3].CPU.Until != crashUntil || snap.Instances[3].CPU.PendingIntent != nil {
		t.Fatalf("crash-after-pve intent not reconciled: %+v", snap.Instances[3].CPU)
	}
	for _, call := range exec.calls {
		if call.VMID == 103 {
			t.Fatalf("already-applied PVE change on VMID 103 should not be rewritten")
		}
	}
}

func TestManagerRestoreFailureRetainsCapAndRetriesThenRuleDisableAndHandover(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "prot")
	clk := newFakeClock()
	exec := &fakeExecutor{
		configs: map[GuestKey]GuestConfigSnapshot{
			{Type: "qemu", VMID: 101}: {CPULimit: 0.8, HasCPULimit: true, Raw: map[string]string{"cpulimit": "0.8", "net0": "virtio=AA:BB:CC:DD:EE:01,bridge=vmbr0,rate=12.5"}},
		},
	}
	fp := &fakePanel{
		signed: true, nodeID: 1, panelURL: "https://panel.example.com",
		rules: &NodeRules{
			PanelID: "p1", NodeID: 1, PVENode: "pve", Mode: ModeTakeover, Generation: 2, Version: 1, Interval: 10, TrafficSource: "pve",
			Instances: []InstanceRule{{
				InstanceID: 10, VMID: 101, Name: "pd-10", Type: "qemu", Cores: 4, CPUAllowance: intPtr(50),
				CPU:         &Rule{Enabled: true, Threshold: 90, DurationMinutes: 5, Limit: 20, RecoveryMinutes: 30},
				InitialCaps: InitialCaps{CPU: &Cap{Limit: 20, Until: clk.Now().Add(5 * time.Minute).UnixMilli()}},
			}},
		},
	}
	mgr := NewManager(fp, &fakeCollector{}, exec, NewFileStore(dir), clk)
	ctx := context.Background()
	_ = mgr.Init(ctx)

	// 1. Takeover 接管面板已有限制并发送 TAKEOVER 确认
	if err := mgr.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	if err := mgr.FlushReports(ctx, false); err != nil {
		t.Fatal(err)
	}
	if len(fp.reports) == 0 || fp.reports[0].HandoverAck == nil || fp.reports[0].HandoverAck.Action != "TAKEOVER" {
		t.Fatalf("expected TAKEOVER ack, got %+v", fp.reports)
	}

	// 2. 模拟主动禁用规则，且第一次 PVE 恢复失败：必须保留待恢复状态，不得提前删除限制记录！
	exec.failNext = errors.New("pve temporary lock error")
	fp.rules.Mode = ModeAgent
	fp.rules.Version = 2
	fp.rules.Instances[0].CPU.Enabled = false
	fp.rules.Instances[0].CPUAllowance = intPtr(75) // 期间基础配额从 50% 改为 75%（3 核）
	if err := mgr.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	st := mgr.SnapshotState().Instances[10].CPU
	if st.Status != StatusRestoring || st.AppliedLimit == nil {
		t.Fatalf("failed restore must retain RESTORING and AppliedLimit, got %+v", st)
	}

	// 3. 退避窗口到期后重试恢复成功，且恢复为最新基础配额 75%（3.0 核）
	clk.Advance(20 * time.Second)
	mgr.Step(ctx)
	st = mgr.SnapshotState().Instances[10].CPU
	if st.Status != StatusNormal || st.AppliedLimit != nil {
		t.Fatalf("expected retry restore to succeed, got %+v", st)
	}
	if exec.configs[GuestKey{Type: "qemu", VMID: 101}].CPULimit != 3.0 {
		t.Fatalf("expected restored to latest base 75%% = 3.0 cores, got %v", exec.configs[GuestKey{Type: "qemu", VMID: 101}].CPULimit)
	}

	// 4. 优雅释放执行权回面板（mode=release）
	fp.rules.Mode = ModeRelease
	fp.rules.Generation = 3
	fp.rules.Version = 3
	if err := mgr.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	if err := mgr.FlushReports(ctx, false); err != nil {
		t.Fatal(err)
	}
	lastRep := fp.reports[len(fp.reports)-1]
	if lastRep.HandoverAck == nil || lastRep.HandoverAck.Action != "RELEASE" || lastRep.HandoverAck.Generation != 3 {
		t.Fatalf("expected RELEASE ack gen=3, got %+v", lastRep.HandoverAck)
	}
	if mgr.SnapshotState().Mode != ModePanel {
		t.Fatalf("expected local mode transitioned to panel")
	}
}

func TestPanelAdapterRejectsInvalidSignatureAndNetworkErrorsPreserveRules(t *testing.T) {
	// 搭建真实本地模拟面板 HTTP 服务，返回未签名/错误签名响应
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("content-type", "application/json")
		w.Header().Set("x-paledove-signature", "0000bad0000")
		_, _ = w.Write([]byte(`{"panelId":"p1","nodeId":1,"pveNode":"pve","mode":"agent","generation":2,"version":99,"interval":10,"instances":[]}`))
	}))
	defer srv.Close()

	client := panel.New(config.Config{PanelURL: srv.URL, NodeID: "1", Secret: "top-secret-key"})
	adapter := NewPanelAdapter(client)

	dir := filepath.Join(t.TempDir(), "prot")
	store := NewFileStore(dir)
	existing := &NodeRules{
		PanelID: "p1", NodeID: 1, PVENode: "pve", Mode: ModeAgent, Generation: 2, Version: 5, Interval: 10,
		Instances: []InstanceRule{{InstanceID: 1, VMID: 101, Name: "keep-me", Type: "qemu", Cores: 2}},
	}
	_ = store.SaveRules(existing)

	mgr := NewManager(adapter, &fakeCollector{}, &fakeExecutor{}, store, newFakeClock())
	_ = mgr.Init(context.Background())

	// 无效签名响应必须被拒绝，绝不能清空或替换已有规则！
	if err := mgr.SyncRules(context.Background()); err == nil {
		t.Fatalf("expected invalid signature error")
	}
	got := mgr.SnapshotRules()
	if got == nil || got.Version != 5 || len(got.Instances) != 1 || got.Instances[0].Name != "keep-me" {
		t.Fatalf("invalid signature must not alter existing rules, got %+v", got)
	}
}

func TestManagerManualReleaseCommandConfirmation(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "prot")
	clk := newFakeClock()
	exec := &fakeExecutor{
		configs: map[GuestKey]GuestConfigSnapshot{
			{Type: "qemu", VMID: 101}: {CPULimit: 0.8, HasCPULimit: true, Raw: map[string]string{"cpulimit": "0.8"}},
		},
	}
	fp := &fakePanel{
		signed: true, nodeID: 1, panelURL: "https://panel.example.com",
		rules: &NodeRules{
			PanelID: "p1", NodeID: 1, PVENode: "pve", Mode: ModeAgent, Generation: 2, Version: 1, Interval: 10,
			Instances: []InstanceRule{{
				InstanceID: 10, VMID: 101, Name: "pd-10", Type: "qemu", Cores: 4, CPUAllowance: intPtr(50),
				CPU: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 5, Limit: 20, RecoveryMinutes: 30},
			}},
		},
	}
	mgr := NewManager(fp, &fakeCollector{}, exec, NewFileStore(dir), clk)
	ctx := context.Background()
	_ = mgr.Init(ctx)
	_ = mgr.SyncRules(ctx)

	// 手动设置限速状态并下发 RELEASE 指令
	mgr.mu.Lock()
	mgr.state.Instances[10].CPU.Status = StatusLimited
	mgr.state.Instances[10].CPU.AppliedLimit = intPtr(20)
	mgr.state.Instances[10].CPU.Until = clk.Now().Add(20 * time.Minute).UnixMilli()
	mgr.mu.Unlock()

	fp.rules.Version = 2
	fp.rules.Commands = []Command{{
		ID: "rel_123", InstanceID: 10, VMID: intPtr(101), Name: "pd-10", Type: "qemu", Kind: "cpu", Action: "RELEASE",
	}}
	if err := mgr.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	if err := mgr.FlushReports(ctx, false); err != nil {
		t.Fatal(err)
	}
	if exec.configs[GuestKey{Type: "qemu", VMID: 101}].CPULimit != 2.0 {
		t.Fatalf("expected manual release to restore cpulimit=2.0")
	}
	last := fp.reports[len(fp.reports)-1]
	if len(last.CommandResults) != 1 || last.CommandResults[0].ID != "rel_123" || last.CommandResults[0].Status != "SUCCEEDED" {
		t.Fatalf("expected SUCCEEDED command result, got %+v", last.CommandResults)
	}
}

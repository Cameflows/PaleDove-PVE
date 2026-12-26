package protection

import (
	"context"
	"errors"
	"testing"
	"time"
)

type failingStore struct {
	Store
	fail bool
}

func (s *failingStore) SaveState(st *PersistentState) error {
	if s.fail {
		return errors.New("disk full")
	}
	return s.Store.SaveState(st)
}

func protectionFixture(t *testing.T) (*Manager, *fakePanel, *fakeExecutor, *failingStore, *fakeClock) {
	t.Helper()
	clk := newFakeClock()
	fp := &fakePanel{signed: true, nodeID: 1, panelURL: "https://example.test", rules: &NodeRules{
		PanelID: "p", NodeID: 1, PVENode: "pve", Mode: ModeAgent, Generation: 2, Version: 4, LastSeq: 33,
		Instances: []InstanceRule{{
			InstanceID: 1, VMID: 101, Type: "qemu", Name: "pd1", Cores: 4, CPUAllowance: intPtr(50),
			CPU: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 20, RecoveryMinutes: 3},
		}},
	}}
	key := GuestKey{"qemu", 101}
	ex := &fakeExecutor{configs: map[GuestKey]GuestConfigSnapshot{key: {CPULimit: 2, HasCPULimit: true}}}
	col := &fakeCollector{samples: map[GuestKey]GuestSample{key: {Running: true, CPUValid: true, CPUs: 4, CPURatio: 0.46}}}
	store := &failingStore{Store: NewFileStore(t.TempDir())}
	m := NewManager(fp, col, ex, store, clk)
	if err := m.Init(context.Background()); err != nil {
		t.Fatal(err)
	}
	if err := m.SyncRules(context.Background()); err != nil {
		t.Fatal(err)
	}
	return m, fp, ex, store, clk
}

func TestIntentDurabilityAndRetryWithLatestBase(t *testing.T) {
	m, fp, ex, store, clk := protectionFixture(t)
	ctx := context.Background()
	for i := 0; i < 6; i++ {
		m.Step(ctx)
		clk.Advance(10 * time.Second)
	}
	store.fail = true
	m.Step(ctx)
	pending := m.SnapshotState().Instances[1].CPU.PendingIntent
	if len(ex.calls) != 0 || pending == nil || pending.Action != "APPLY" {
		t.Fatalf("must persist intent before writing PVE: %+v %+v", pending, ex.calls)
	}
	if err := m.FlushReports(ctx, true); err == nil || len(fp.reports) != 0 {
		t.Fatal("unpersisted state must not be acknowledged")
	}
	store.fail = false
	clk.Advance(20 * time.Second)
	m.Step(ctx)
	cpu := m.SnapshotState().Instances[1].CPU
	if cpu.Status != StatusLimited || cpu.Until != pending.Until || cpu.TriggeredAt != pending.TriggeredAt || len(ex.calls) != 1 {
		t.Fatalf("retry changed the original window: %+v", cpu)
	}
	fp.rules.Version++
	fp.rules.Instances[0].Cores = 8
	if err := m.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	if got := *ex.calls[len(ex.calls)-1].SetCPULimit; got != 1.6 {
		t.Fatalf("resized cap %v", got)
	}
	fp.offline = true
	clk.Advance(3 * time.Minute)
	m.Step(ctx)
	if got := *ex.calls[len(ex.calls)-1].SetCPULimit; got != 4 {
		t.Fatalf("latest base %v", got)
	}
}

func TestCacheIsolationAndManualCommandIdentity(t *testing.T) {
	m, fp, ex, store, clk := protectionFixture(t)
	ctx := context.Background()
	fp.rules.Version++
	fp.rules.Commands = []Command{{ID: "old", Action: "RELEASE", Kind: "cpu", InstanceID: 1, Name: "pd1", Type: "qemu", VMID: intPtr(102)}}
	if err := m.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	if m.SnapshotState().HandledCommands["old"].Status != "FAILED" || len(ex.calls) != 0 {
		t.Fatal("stale release executed")
	}
	for _, other := range []*fakePanel{
		{signed: true, nodeID: 1, panelURL: "https://different.test"},
		{signed: true, nodeID: 2, panelURL: fp.panelURL},
		{signed: false, nodeID: 1, panelURL: fp.panelURL},
	} {
		restarted := NewManager(other, m.collector, ex, store, clk)
		if err := restarted.Init(ctx); err != nil {
			t.Fatal(err)
		}
		if restarted.SnapshotRules() != nil || restarted.SnapshotState().Mode != ModePanel {
			t.Fatal("re-registration inherited previous owner")
		}
	}
}

func TestFailedAckRetryAndPanelIsolation(t *testing.T) {
	m, fp, _, store, _ := protectionFixture(t)
	ctx := context.Background()
	fp.rules.Mode = ModeRelease
	fp.rules.Generation++
	fp.rules.Version++
	store.fail = true
	if err := m.SyncRules(ctx); err == nil {
		t.Fatal("disk failure must prevent release acknowledgement")
	}
	if err := m.FlushReports(ctx, true); err == nil || len(fp.reports) > 0 {
		t.Fatal("sent ack before durable release")
	}
	store.fail = false
	fp.reportResp = &StateReportResponse{Accepted: false, Generation: 3}
	if err := m.FlushReports(ctx, true); err == nil || m.SnapshotState().PendingAck == nil {
		t.Fatal("unaccepted release was dropped")
	}
	fp.reportResp = &StateReportResponse{Accepted: true, Generation: 3, Mode: ModePanel}
	if err := m.FlushReports(ctx, true); err != nil {
		t.Fatal(err)
	}
	rep := fp.reports[len(fp.reports)-1]
	if rep.Seq <= 33 || rep.HandoverAck == nil || rep.HandoverAck.Action != "RELEASE" {
		t.Fatalf("bad resumption %+v", rep)
	}
	count := len(fp.reports)
	if err := m.FlushReports(ctx, true); err != nil || len(fp.reports) != count {
		t.Fatal("panel-owned state cannot be overwritten")
	}
}

func TestRuleChangesRestartObservation(t *testing.T) {
	m, fp, ex, _, clk := protectionFixture(t)
	ctx := context.Background()
	for i := 0; i < 6; i++ {
		m.Step(ctx)
		clk.Advance(10 * time.Second)
	}
	fp.rules.Version++
	fp.rules.Instances[0].CPUAllowance = intPtr(45)
	if err := m.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	m.Step(ctx)
	if st := m.SnapshotState().Instances[1].CPU; st.ObservingSince != clk.Now().UnixMilli() || len(ex.calls) > 0 {
		t.Fatalf("changed quota inherited observation: %+v", st)
	}
	fp.rules.Version--
	if err := m.SyncRules(ctx); err == nil || m.SnapshotRules().Version != 5 {
		t.Fatal("old rule version accepted")
	}
}

func TestReinstallReusingVMIDDoesNotReapplyOldLimits(t *testing.T) {
	m, fp, ex, _, clk := protectionFixture(t)
	ctx := context.Background()
	for i := 0; i < 7; i++ {
		m.Step(ctx)
		clk.Advance(10 * time.Second)
	}
	if len(ex.calls) != 1 {
		t.Fatal("expected a temporary cap before reinstall")
	}
	fp.rules.Version++
	fp.rules.Instances[0].LastReinstallAt = clk.Now().UnixMilli()
	if err := m.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	clk.Advance(5 * time.Minute)
	m.Step(ctx)
	if len(ex.calls) != 1 || m.SnapshotState().Instances[1].CPU.AppliedLimit != nil {
		t.Fatal("old cap or recovery was carried across reinstall")
	}
}

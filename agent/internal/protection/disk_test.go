package protection

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/paledove/agent/internal/pve"
)

func diskRuleForTest() InstanceRule {
	return InstanceRule{Type: "qemu", InstanceID: 1, VMID: 101, Name: "pd1", DiskRead: 50, DiskWrite: 20,
		Disk: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 5, RecoveryMinutes: 1}}
}

func TestDiskObservation(t *testing.T) {
	for _, tc := range []struct {
		name                           string
		read, write, readMax, writeMax int
		want                           float64
	}{
		{"read", 47, 10, 50, 20, 94},
		{"write", 20, 18, 50, 20, 90},
		{"readUnlimited", 200, 17, 0, 20, 85},
		{"writeUnlimited", 45, 300, 50, 0, 90},
		{"independent", 44, 17, 50, 20, 88},
	} {
		t.Run(tc.name, func(t *testing.T) {
			inst := diskRuleForTest()
			inst.DiskRead, inst.DiskWrite = tc.readMax, tc.writeMax
			var st InstanceState
			for _, sec := range []int{0, 15, 36, 59, 60} {
				s := GuestSample{Running: true, DiskValid: true, Uptime: 100 + int64(sec),
					DiskBytes: [2]uint64{uint64(tc.read*sec) << 20, uint64(tc.write*sec) << 20}}
				p := evaluateDisk(&inst, &st, s, time.Unix(int64(sec+100), 0), time.Duration(sec)*time.Second, 45*time.Second)
				if (p != nil) != (sec == 60 && tc.want >= 90) {
					t.Fatalf("unexpected intent at %d: %+v", sec, p)
				}
				if sec > 0 && (st.Disk.UsagePercent == nil || *st.Disk.UsagePercent != tc.want || st.Disk.DiskRates == nil ||
					*st.Disk.DiskRates != [2]float64{float64(tc.read), float64(tc.write)}) {
					t.Fatalf("invalid disk stats: %+v", st.Disk)
				}
			}
		})
	}
}

func TestDiskBrokenIntervals(t *testing.T) {
	inst := diskRuleForTest()
	for _, reason := range []string{"missing", "reboot", "rollback", "stopped", "gap", "below"} {
		t.Run(reason, func(t *testing.T) {
			var st InstanceState
			for _, sec := range []int{0, 30, 60} {
				s := GuestSample{Running: true, DiskValid: true, Uptime: 100 + int64(sec), DiskBytes: [2]uint64{uint64(sec) * 50 << 20, 100}}
				if sec == 60 {
					switch reason {
					case "missing":
						s.DiskValid = false
					case "reboot":
						s.Uptime = 5
					case "rollback":
						s.DiskBytes[1] = 0
					case "stopped":
						s.Running = false
					case "gap":
						sec = 100
					case "below":
						s.DiskBytes[0] = 30 * 50 << 20
					}
				}
				if p := evaluateDisk(&inst, &st, s, time.Unix(int64(sec+100), 0), time.Duration(sec)*time.Second, 45*time.Second); p != nil {
					t.Fatal("unexpected trigger", p)
				}
			}
			if st.Disk.Status != StatusNormal || st.Disk.ObservingSince != 0 {
				t.Fatalf("observation not reset: %+v", st.Disk)
			}
		})
	}
}

func TestDiskOnlyCollection(t *testing.T) {
	c := pve.New()
	n := 0
	c.RunSeparate = func(_ context.Context, name string, args ...string) ([]byte, string, error) {
		n++
		if name != "pvesh" || !strings.Contains(strings.Join(args, " "), "/qemu --full 1") {
			t.Fatal("unexpected query", name, args)
		}
		return []byte(`[{"vmid":101,"status":"running","uptime":100,"diskread":9007199254740993,"diskwrite":0},
			{"vmid":102,"status":"running","uptime":100,"diskread":42}]`), "", nil
	}
	col := NewPVECollector(c, nil)
	rs := &NodeRules{PVENode: c.LocalNode(), Instances: []InstanceRule{diskRuleForTest(), diskRuleForTest()}}
	rs.Instances[1].VMID = 102
	collect := func() map[GuestKey]GuestSample {
		s, err := col.Collect(context.Background(), rs)
		if err != nil {
			t.Fatal(err)
		}
		return s
	}
	collect()
	rs.DiskManaged = true
	s := collect()
	got := s[GuestKey{"qemu", 101}]
	if !got.DiskValid || got.DiskBytes[0] != 9007199254740993 || s[GuestKey{"qemu", 102}].DiskValid {
		t.Fatalf("bad disk counters: %+v", s)
	}
	rs.Instances[0].Type = "lxc"
	rs.Instances[1].DiskRead, rs.Instances[1].DiskWrite = 0, 0
	collect()
	if n != 1 {
		t.Fatalf("expected one batched QEMU query, got %d", n)
	}
}

func TestDiskConfigMerge(t *testing.T) {
	cfg := map[string]string{
		"scsi0": "none,media=cdrom", "virtio0": "pool:disk,mbps_rd=3.0,cache=none,iops_rd=100",
		"scsi1": "pool:cloudinit", "scsi2": "pool:disk2,discard=on,mbps_wr=50",
		"scsi9": "pool:other", "ide0": "pool:other", "virtio1": "pool:other",
	}
	inst := diskRuleForTest()
	inst.DiskRead, inst.DiskWrite = 3, 0
	target := diskTargets(&inst, intPtr(5))
	if target != [2]int{3, 5} {
		t.Fatal(target)
	}
	args, err := diskConfigArgs(cfg, target)
	if err != nil || !slices.Equal(args, []string{"--virtio0", cfg["virtio0"] + ",mbps_wr=5", "--scsi2", "pool:disk2,discard=on,mbps_rd=3,mbps_wr=5"}) {
		t.Fatal(args, err)
	}
	cfg["virtio0"], cfg["scsi2"] = args[1], args[3]
	if args, err := diskConfigArgs(cfg, target); err != nil || len(args) > 0 {
		t.Fatal(args, err)
	}
	args, err = diskConfigArgs(cfg, diskTargets(&inst, nil))
	if err != nil || len(args) != 4 || strings.Contains(strings.Join(args, " "), "mbps_wr") {
		t.Fatal(args, err)
	}
	cfg["scsi2"] = "pool:disk2,mbps=4"
	if _, err := diskConfigArgs(cfg, target); err == nil {
		t.Fatal("total mbps must not be overwritten")
	}
}

func TestDiskConfigConflictDoesNotBlockCPURecovery(t *testing.T) {
	m, fp, ex, _, clk := protectionFixture(t)
	ctx := context.Background()
	inst := diskRuleForTest()
	inst.CPU = fp.rules.Instances[0].CPU
	inst.Cores, inst.CPUAllowance = 4, intPtr(50)
	fp.rules.DiskManaged, fp.rules.Instances[0] = true, inst
	fp.rules.Version++
	if err := m.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	st := m.state.Instances[1]
	st.Disk.Status, st.Disk.AppliedLimit, st.Disk.Until = StatusLimited, intPtr(5), clk.Now().UnixMilli()
	st.CPU.Status, st.CPU.AppliedLimit, st.CPU.Until = StatusLimited, intPtr(20), clk.Now().UnixMilli()
	ex.configs[GuestKey{"qemu", 101}] = GuestConfigSnapshot{HasCPULimit: true, CPULimit: 0.8}
	ex.failNext = errDiskConfig
	m.Step(ctx)
	if st.Disk.Status != StatusRestoring || st.Disk.PendingIntent == nil || st.CPU.AppliedLimit != nil ||
		len(ex.calls) != 1 || ex.calls[0].DiskLimits != nil || *ex.calls[0].SetCPULimit != 2 {
		t.Fatalf("disk failure blocked CPU restore: %+v %+v", st, ex.calls)
	}
}

func TestDiskReleaseBeforeFirstSyncPreservesPanelState(t *testing.T) {
	m, fp, _, _, _ := protectionFixture(t)
	ctx := context.Background()
	fp.rules.Mode, fp.rules.DiskManaged = ModeRelease, true
	fp.rules.Generation++
	fp.rules.Version++
	fp.rules.Instances[0].InitialCaps.Disk = &Cap{Limit: 5, Until: time.Now().Add(time.Hour).UnixMilli()}
	if err := m.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	if err := m.FlushReports(ctx, true); err != nil {
		t.Fatal(err)
	}
	rep := fp.reports[len(fp.reports)-1]
	if rep.HandoverAck == nil || rep.Instances[0].Disk != nil {
		t.Fatalf("unowned disk reported: %+v", rep)
	}
}

func TestDiskUpgradeOfflineRestartRetryAndRelease(t *testing.T) {
	for _, action := range []string{"restart", "manual", "disable"} {
		t.Run(action, func(t *testing.T) {
			ctx := context.Background()
			m, fp, ex, store, clk := protectionFixture(t)
			inst := diskRuleForTest()
			until := clk.Now().Add(35 * time.Second).UnixMilli()
			inst.InitialCaps.Disk = &Cap{Limit: 5, Until: until}
			fp.rules.DiskManaged = true
			fp.rules.Instances[0] = inst
			syncRules := func() {
				fp.rules.Version++
				if err := m.SyncRules(ctx); err != nil {
					t.Fatal(err)
				}
			}
			syncRules()
			d := m.SnapshotState().Instances[1].Disk
			if d.Until != until || d.Status != StatusLimited || *ex.calls[0].DiskLimits != [2]int{5, 5} {
				t.Fatal(d, ex.calls)
			}
			clk.Advance(10 * time.Second)
			fp.rules.Instances[0].DiskRead = 60
			fp.rules.Instances[0].DiskWrite = 0
			syncRules()
			if m.SnapshotState().Instances[1].Disk.Until != until {
				t.Fatal("deadline extended")
			}
			switch action {
			case "restart":
				fp.offline = true
				clk.Advance(time.Minute)
				ex.failNext = errors.New("busy")
				m = NewManager(fp, &fakeCollector{}, ex, store, clk)
				if err := m.Init(ctx); err != nil {
					t.Fatal(err)
				}
				d = m.SnapshotState().Instances[1].Disk
				if d.Status != StatusRestoring || d.AppliedLimit == nil || d.PendingIntent == nil {
					t.Fatal(d)
				}
				n := len(ex.calls)
				m.Step(ctx)
				if len(ex.calls) != n {
					t.Fatal("ignored retry delay")
				}
				clk.Advance(16 * time.Second)
				m.Step(ctx)
			case "disable":
				fp.rules.Instances[0].Disk.Enabled = false
				syncRules()
			case "manual":
				fp.rules.Commands = []Command{{ID: "d1", InstanceID: 1, VMID: intPtr(101), Type: "qemu", Name: "pd1", Kind: "disk", Action: "RELEASE"}}
				syncRules()
				if err := m.FlushReports(ctx, true); err != nil {
					t.Fatal(err)
				}
				rep := fp.reports[len(fp.reports)-1]
				if len(rep.CommandResults) != 1 || rep.CommandResults[0].Status != "SUCCEEDED" || rep.Instances[0].Disk.Status != StatusNormal {
					t.Fatalf("invalid release confirmation: %+v", rep)
				}
			}
			last := ex.calls[len(ex.calls)-1]
			d = m.SnapshotState().Instances[1].Disk
			if d.Status != StatusNormal || d.PendingIntent != nil || d.AppliedLimit != nil || *last.DiskLimits != [2]int{60, 0} || last.UpdateNetwork || last.SetCPULimit != nil {
				t.Fatalf("failed to restore latest disk rates: %+v %+v", d, last)
			}
		})
	}
}

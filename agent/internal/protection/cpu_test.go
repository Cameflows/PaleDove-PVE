package protection

import (
	"context"
	"math"
	"strings"
	"testing"
	"time"

	"github.com/paledove/agent/internal/pve"
)

func TestClusterCPUUsesPvestatdForBothGuestTypes(t *testing.T) {
	client := pve.New()
	calls := 0
	client.RunSeparate = func(ctx context.Context, name string, args ...string) ([]byte, string, error) {
		calls++
		if name != "pvesh" || strings.Join(args, " ") != "get /cluster/resources --type vm --output-format json" {
			t.Fatalf("unexpected CPU query %s %v", name, args)
		}
		return []byte(`[
			{"node":"pve","vmid":"101","type":"qemu","cpu":"0.45","maxcpu":4,"uptime":100,"status":"running"},
			{"node":"peer","vmid":101,"type":"qemu","cpu":0,"maxcpu":4,"uptime":100,"status":"running"},
			{"node":"pve","vmid":102,"type":"lxc","cpu":0.8,"maxcpu":"2","uptime":"50","status":"running"},
			{"node":"pve","vmid":103,"type":"qemu","maxcpu":1,"uptime":5,"status":"running"}
		]`), "", nil
	}
	col := NewPVECollector(client, nil)
	col.localNode = "pve"
	rule := &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 20, RecoveryMinutes: 5}
	rules := &NodeRules{PVENode: "pve", Instances: []InstanceRule{
		{VMID: 101, Type: "qemu", Cores: 4, CPUAllowance: intPtr(50), CPU: rule},
		{VMID: 102, Type: "lxc", Cores: 2, CPU: rule},
		{VMID: 103, Type: "qemu", Cores: 1, CPU: rule},
	}}
	samples, err := col.Collect(context.Background(), rules)
	vm, ct := samples[GuestKey{"qemu", 101}], samples[GuestKey{"lxc", 102}]
	if err != nil || calls != 1 || !vm.CPUValid || vm.CPURatio != 0.45 || !ct.CPUValid || ct.CPUs != 2 || samples[GuestKey{"qemu", 103}].CPUValid {
		t.Fatalf("bad cluster samples: %v %v", samples, err)
	}
	var st ResourceState
	clk := newFakeClock()
	for i := 0; i < 8; i++ {
		if EvaluateCPU(&rules.Instances[0], &st, vm, true, clk.Now(), clk.Mono(), 45*time.Second).NeedApply {
			t.Fatal("a frozen pvestatd snapshot must never trigger")
		}
		if i == 0 && (st.Status != StatusObserving || *st.UsagePercent != 90) {
			t.Fatalf("expected 90 percent of available quota, got %+v", st)
		}
		clk.Advance(10 * time.Second)
	}
	if st.Status != StatusNormal || st.UsagePercent != nil {
		t.Fatalf("stale CPU observation: %+v", st)
	}
}

func TestComputeCPULimitAndFormat(t *testing.T) {
	cases := []struct {
		cores int
		pct   *int
		want  float64
		str   string
	}{
		{1, intPtr(1), 0.01, "0.01"},
		{1, intPtr(50), 0.5, "0.5"},
		{2, intPtr(25), 0.5, "0.5"},
		{4, intPtr(20), 0.8, "0.8"},
		{4, intPtr(100), 4.0, "4"},
		{4, nil, 0.0, "0"},
		{1, intPtr(3), 0.03, "0.03"}, // 不得将低于 5% 的配额强制抬高为 5%
	}
	for _, tc := range cases {
		got := ComputeCPULimit(tc.cores, tc.pct)
		if math.Abs(got-tc.want) > 1e-9 {
			t.Fatalf("ComputeCPULimit(%d, %v) = %v, want %v", tc.cores, tc.pct, got, tc.want)
		}
		if s := FormatCPULimit(got); s != tc.str {
			t.Fatalf("FormatCPULimit(%v) = %q, want %q", got, s, tc.str)
		}
	}
}

func TestComputeCPUUsagePctWithBaseAllowance(t *testing.T) {
	// 4 核、基础配额 50% => 可用 2 核；实际使用 1.8 核（PVE 返回 cpu=0.45, cpus=4）=> 占用比例 90%
	pct, ok := ComputeCPUUsagePct(0.45, 4, 4, intPtr(50))
	if !ok || math.Abs(pct-90.0) > 1e-6 {
		t.Fatalf("got pct=%v ok=%v, want 90.0", pct, ok)
	}
	// 未设置基础配额 => 可用 4 核；PVE 返回 cpu=0.9, cpus=4 => 90%
	pct2, ok2 := ComputeCPUUsagePct(0.9, 4, 4, nil)
	if !ok2 || math.Abs(pct2-90.0) > 1e-6 {
		t.Fatalf("got pct=%v ok=%v, want 90.0", pct2, ok2)
	}
	// 100% 基础配额 => 可用 4 核
	pct3, ok3 := ComputeCPUUsagePct(0.9, 4, 4, intPtr(100))
	if !ok3 || math.Abs(pct3-90.0) > 1e-6 {
		t.Fatalf("got pct=%v ok=%v, want 90.0", pct3, ok3)
	}
	// 非法负数被拒绝
	if _, ok := ComputeCPUUsagePct(-0.1, 4, 4, nil); ok {
		t.Fatalf("expected negative cpu ratio to be rejected")
	}
}

func TestEvaluateCPUSustainedDropAndNoExtend(t *testing.T) {
	inst := &InstanceRule{
		InstanceID:   1,
		VMID:         101,
		Name:         "pd-cpu",
		Type:         "qemu",
		Cores:        4,
		CPUAllowance: intPtr(50),
		CPU: &Rule{
			Enabled:         true,
			Threshold:       90,
			DurationMinutes: 5,
			Limit:           20,
			RecoveryMinutes: 30,
		},
	}
	st := &ResourceState{Status: StatusNormal}
	baseTime := time.Date(2026, 12, 19, 10, 0, 0, 0, time.UTC)
	mono := 10 * time.Second

	// 1. 首次达到 90%（0.45 * 4 / 2 = 90%）进入 OBSERVING
	dec := EvaluateCPU(inst, st, GuestSample{Running: true, CPUValid: true, CPURatio: 0.45, CPUs: 4, Uptime: 100}, true, baseTime, mono, 45*time.Second)
	if dec.NeedApply || st.Status != StatusObserving {
		t.Fatalf("expected OBSERVING, got status=%s dec=%+v", st.Status, dec)
	}

	// 2. 3 分钟后中途降到 80%（0.40 * 4 / 2 = 80%），必须清空连续计时
	mono += 3 * time.Minute
	dec = EvaluateCPU(inst, st, GuestSample{Running: true, CPUValid: true, CPURatio: 0.40, CPUs: 4, Uptime: 280}, true, baseTime.Add(3*time.Minute), mono, 5*time.Minute)
	if dec.NeedApply || st.Status != StatusNormal || st.ObservingSince != 0 {
		t.Fatalf("expected reset to NORMAL, got status=%s obs=%d", st.Status, st.ObservingSince)
	}

	// 3. 重新开始计时：连续 5 分钟 >= 90% 触发限制
	tStart := baseTime.Add(4 * time.Minute)
	mono += time.Minute
	EvaluateCPU(inst, st, GuestSample{Running: true, CPUValid: true, CPURatio: 0.46, CPUs: 4, Uptime: 340}, true, tStart, mono, 45*time.Second)
	for i := 1; i <= 29; i++ {
		mono += 10 * time.Second
		d := EvaluateCPU(inst, st, GuestSample{Running: true, CPUValid: true, CPURatio: 0.46, CPUs: 4, Uptime: int64(340 + i*10)}, true, tStart.Add(time.Duration(i)*10*time.Second), mono, 45*time.Second)
		if d.NeedApply {
			t.Fatalf("triggered too early at step %d", i)
		}
	}
	mono += 10 * time.Second
	tTrig := tStart.Add(5 * time.Minute)
	dec = EvaluateCPU(inst, st, GuestSample{Running: true, CPUValid: true, CPURatio: 0.46, CPUs: 4, Uptime: 640}, true, tTrig, mono, 45*time.Second)
	if !dec.NeedApply || dec.TargetLimit == nil || *dec.TargetLimit != 20 {
		t.Fatalf("expected NeedApply limit=20, got %+v", dec)
	}
	wantUntil := tTrig.Add(30 * time.Minute).UnixMilli()
	if dec.TargetUntil != wantUntil {
		t.Fatalf("until=%d, want %d", dec.TargetUntil, wantUntil)
	}

	// 4. 模拟 PVE 写入成功后进入 LIMITED；限制期间持续高负载不得延长 Until
	st.Status = StatusLimited
	st.AppliedLimit = dec.TargetLimit
	st.TriggeredAt = tTrig.UnixMilli()
	st.Until = dec.TargetUntil
	resetObservation(st)

	mono += 10 * time.Minute
	decDuring := EvaluateCPU(inst, st, GuestSample{Running: true, CPUValid: true, CPURatio: 0.99, CPUs: 4, Uptime: 1240}, true, tTrig.Add(10*time.Minute), mono, 45*time.Second)
	if decDuring.NeedApply || decDuring.NeedRestore || st.Until != wantUntil {
		t.Fatalf("cap must not retrigger or extend until: dec=%+v until=%d want=%d", decDuring, st.Until, wantUntil)
	}

	// 5. 到期后自动进入 RESTORING 并触发恢复
	mono += 20 * time.Minute
	decExpire := EvaluateCPU(inst, st, GuestSample{Running: true, CPUValid: true, CPURatio: 0.99, CPUs: 4, Uptime: 2440}, true, tTrig.Add(30*time.Minute), mono, 45*time.Second)
	if !decExpire.NeedRestore || st.Status != StatusRestoring {
		t.Fatalf("expected NeedRestore on expiry, got status=%s dec=%+v", st.Status, decExpire)
	}
}

func TestEffectiveCPULimitPriority(t *testing.T) {
	// 基础配额 50%，临时限额 20% => 0.8 核
	if got := EffectiveCPULimit(4, intPtr(50), intPtr(20)); math.Abs(got-0.8) > 1e-9 {
		t.Fatalf("got %v, want 0.8", got)
	}
	// 若管理员在防护期间将基础配额调低至 10%（比临时 20% 更严格），最终生效取 10% => 0.4 核
	if got := EffectiveCPULimit(4, intPtr(10), intPtr(20)); math.Abs(got-0.4) > 1e-9 {
		t.Fatalf("got %v, want 0.4", got)
	}
	// 防护恢复（cap=nil）时若管理员已修改基础配额为 75%，恢复为最新 75% => 3.0 核
	if got := EffectiveCPULimit(4, intPtr(75), nil); math.Abs(got-3.0) > 1e-9 {
		t.Fatalf("got %v, want 3.0", got)
	}
	// 未设置基础配额恢复为 0
	if got := EffectiveCPULimit(4, nil, nil); got != 0 {
		t.Fatalf("got %v, want 0", got)
	}
}

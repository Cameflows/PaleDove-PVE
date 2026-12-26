package protection

import (
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"
)

var errDiskConfig = errors.New("硬盘配置不兼容")

type diskBaseline struct {
	valid  bool
	at     time.Duration
	uptime int64
	bytes  [2]uint64
}

func diskEnabled(inst *InstanceRule) bool {
	r := inst.Disk
	return inst.Type == "qemu" && r != nil && r.Enabled &&
		r.Limit > 0 && r.Limit < max(inst.DiskRead, inst.DiskWrite) &&
		r.Threshold > 0 && r.Threshold <= 100 && r.DurationMinutes > 0 && r.RecoveryMinutes > 0
}

func diskTargets(inst *InstanceRule, cap *int) [2]int {
	out := [2]int{inst.DiskRead, inst.DiskWrite}
	for i, base := range out {
		if cap != nil && *cap > 0 && (base <= 0 || *cap < base) {
			out[i] = *cap
		}
	}
	return out
}

func resetDiskObservation(st *InstanceState) {
	st.diskBaseline = diskBaseline{}
	resetObservation(&st.Disk)
	st.Disk.DiskRates, st.Disk.UsagePercent, st.Disk.SampledAt = nil, nil, 0
	if st.Disk.Status == StatusObserving || st.Disk.Status == "" {
		st.Disk.Status = StatusNormal
	}
}

// PVE diskread/diskwrite 为整台 KVM 从开机至今的读写字节数，与面板使用相同的 2^20 换算。
func evaluateDisk(inst *InstanceRule, st *InstanceState, s GuestSample, now time.Time, mono, maxGap time.Duration) *PendingIntent {
	d := &st.Disk
	nowMs := now.UnixMilli()
	if d.PendingIntent != nil {
		return nil
	}
	enabled := diskEnabled(inst)
	if d.AppliedLimit != nil && (!enabled || d.Until <= nowMs || d.Status == StatusRestoring) {
		return &PendingIntent{Action: "RESTORE", Reason: "硬盘限速已到期或规则已关闭", CreatedAt: nowMs}
	}
	if !enabled || !s.Running || !s.DiskValid {
		resetDiskObservation(st)
		return nil
	}
	prev := st.diskBaseline
	dt := mono - prev.at
	st.diskBaseline = diskBaseline{true, mono, s.Uptime, s.DiskBytes}
	d.DiskRates, d.UsagePercent, d.SampledAt = nil, nil, 0
	if !prev.valid || dt <= 0 || dt > maxGap || s.Uptime < prev.uptime ||
		s.DiskBytes[0] < prev.bytes[0] || s.DiskBytes[1] < prev.bytes[1] {
		resetObservation(d)
		if d.Status == StatusObserving {
			d.Status = StatusNormal
		}
		return nil
	}
	var rates [2]float64
	var pct float64
	for i, limit := range []int{inst.DiskRead, inst.DiskWrite} {
		speed := float64(s.DiskBytes[i]-prev.bytes[i]) / dt.Seconds() / (1 << 20)
		rates[i] = round2(speed)
		if limit > 0 {
			pct = math.Max(pct, speed*100/float64(limit))
		}
	}
	d.DiskRates, d.UsagePercent, d.SampledAt = &rates, float64Ptr(round1(pct)), nowMs
	if d.AppliedLimit != nil {
		return nil
	}
	r := inst.Disk
	if pct < float64(r.Threshold) {
		resetObservation(d)
		d.Status = StatusNormal
		return nil
	}
	if d.Status != StatusObserving {
		// 首个有效区间已持续 dt，与原面板端计时口径一致。
		d.obsMono, d.ObservingSince = prev.at, now.Add(-dt).UnixMilli()
		d.Status = StatusObserving
	}
	if mono-d.obsMono < time.Duration(r.DurationMinutes)*time.Minute {
		return nil
	}
	return &PendingIntent{
		Action: "APPLY", AppliedLimit: intPtr(r.Limit), TriggeredAt: nowMs, CreatedAt: nowMs,
		Until:  now.Add(time.Duration(r.RecoveryMinutes) * time.Minute).UnixMilli(),
		Reason: fmt.Sprintf("硬盘带宽连续 %d 分钟达到阈值，读 %.2f MB/s，写 %.2f MB/s", r.DurationMinutes, rates[0], rates[1]),
	}
}

func reconcileDisk(inst, prev *InstanceRule, st *InstanceState, inherit bool, now int64) *PendingIntent {
	d := &st.Disk
	if prev == nil || !rulesEqual(prev.Disk, inst.Disk) || prev.DiskRead != inst.DiskRead || prev.DiskWrite != inst.DiskWrite {
		resetDiskObservation(st)
	}
	if inherit {
		if cap := inst.InitialCaps.Disk; cap != nil && cap.Limit > 0 && cap.Until > 0 {
			d.Status, d.AppliedLimit, d.Until = StatusLimited, intPtr(cap.Limit), cap.Until
			d.TriggeredAt = now
			d.Reason = "接管已有硬盘临时限速"
			st.Dirty = true
		}
	}
	if d.PendingIntent != nil || d.AppliedLimit == nil {
		return nil
	}
	if !diskEnabled(inst) || d.Until <= now {
		return &PendingIntent{Action: "RESTORE", Reason: "同步最新硬盘基础限速", CreatedAt: now}
	}
	return &PendingIntent{Action: "APPLY", AppliedLimit: intPtr(inst.Disk.Limit), Until: d.Until, TriggeredAt: d.TriggeredAt,
		Reason: d.Reason, CreatedAt: now}
}

func (m *Manager) finishDiskLocked(ist *InstanceState, intent *PendingIntent, now int64, err error) {
	d := &ist.Disk
	ist.Dirty = true
	event := PendingEvent{InstanceID: intPtr(ist.InstanceID), VMID: intPtr(ist.VMID), Name: ist.Name, Kind: "disk",
		Reason: intent.Reason, UsagePercent: cloneFloatPtr(d.UsagePercent), OccurredAt: now, LimitValue: cloneIntPtr(intent.AppliedLimit)}
	if err != nil {
		event.Action = "ERROR"
		event.Error = fmt.Sprintf("%.400s", err.Error())
		d.LastError = event.Error
		d.Status = StatusError
		if intent.Action != "APPLY" {
			d.Status = StatusRestoring
		}
		d.RetryCount++
		d.NextRetryAt = now + backoffDuration(d.RetryCount).Milliseconds()
	} else {
		wasLimited := d.AppliedLimit != nil
		d.PendingIntent, d.LastError, d.NextRetryAt, d.RetryCount = nil, "", 0, 0
		d.AppliedLimit, d.Until, d.TriggeredAt = cloneIntPtr(intent.AppliedLimit), intent.Until, intent.TriggeredAt
		d.Reason = intent.Reason
		resetObservation(d)
		switch intent.Action {
		case "APPLY":
			d.Status = StatusLimited
			if wasLimited {
				return
			}
			event.Action = "TRIGGERED"
			event.OccurredAt = intent.TriggeredAt
		case "RELEASE":
			resetDiskObservation(ist)
			d.Status, event.Action = StatusNormal, "RELEASED"
		default:
			resetDiskObservation(ist)
			d.Status, event.Action = StatusNormal, "RECOVERED"
		}
	}
	event.EventKey = fmt.Sprintf("disk-%s-%d-%d-%d", event.Action, m.state.Generation, ist.InstanceID, event.OccurredAt)
	m.enqueueEventLocked(event)
}

// 与 Rust detect_qemu_root_key 和 is_volume_slot 对齐。保留 IOPS、缓存、备份及未知选项。
func diskConfigArgs(cfg map[string]string, limits [2]int) ([]string, error) {
	var slots []string
	valid := func(raw string) bool {
		return raw != "" && !strings.Contains(raw, "media=cdrom") && !strings.Contains(raw, ":cloudinit") && !strings.HasPrefix(raw, "none")
	}
	for _, key := range []string{"scsi0", "virtio0", "sata0", "ide0"} {
		if valid(cfg[key]) {
			slots = append(slots, key)
			break
		}
	}
	if len(slots) == 0 {
		return nil, fmt.Errorf("未找到 KVM 系统盘，暂停修改硬盘限速")
	}
	for n := 1; n <= 8; n++ {
		key := "scsi" + strconv.Itoa(n)
		if valid(cfg[key]) {
			slots = append(slots, key)
		}
	}
	var args []string
	for _, key := range slots {
		raw := cfg[key]
		parts := strings.Split(raw, ",")
		keep := make([]string, 0, len(parts)+2)
		var found [2]bool
		for _, part := range parts {
			k, v, _ := strings.Cut(strings.TrimSpace(part), "=")
			if k == "mbps" {
				return nil, fmt.Errorf("%s 使用总带宽 mbps，与分向硬盘限速冲突", key)
			}
			if k == "mbps_rd" || k == "mbps_wr" {
				i := 0
				if k == "mbps_wr" {
					i = 1
				}
				value, err := strconv.ParseFloat(v, 64)
				if err != nil || limits[i] <= 0 || found[i] || value != float64(limits[i]) {
					continue
				}
				found[i] = true
			}
			keep = append(keep, part)
		}
		for i, k := range []string{"mbps_rd", "mbps_wr"} {
			if !found[i] && limits[i] > 0 {
				keep = append(keep, k+"="+strconv.Itoa(limits[i]))
			}
		}
		if next := strings.Join(keep, ","); next != raw {
			args = append(args, "--"+key, next)
		}
	}
	return args, nil
}

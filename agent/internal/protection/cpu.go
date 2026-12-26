package protection

import (
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"
)

// ComputeCPUUsagePct 按实际可用 CPU 配额计算防护占用比例（%）：
//
//	基础可用核心数 = 分配核心数 × 基础配额百分比（未配置基础配额时视为分配核心数）
//	实际使用核心数 = PVE 归一化 CPU 使用率 × PVE 实际分配核心数
//	防护占用比例 = 实际使用核心数 ÷ 基础可用核心数 × 100%
func ComputeCPUUsagePct(cpuRatio, pveCPUs float64, allocCores int, baseAllowance *int) (float64, bool) {
	if math.IsNaN(cpuRatio) || math.IsInf(cpuRatio, 0) || cpuRatio < 0 || allocCores <= 0 {
		return 0, false
	}
	denomCPUs := pveCPUs
	if math.IsNaN(denomCPUs) || math.IsInf(denomCPUs, 0) || denomCPUs <= 0 {
		denomCPUs = float64(allocCores)
	}
	effectiveCores := float64(allocCores)
	if baseAllowance != nil && *baseAllowance > 0 {
		pct := *baseAllowance
		if pct > 100 {
			pct = 100
		}
		effectiveCores = float64(allocCores) * float64(pct) / 100.0
	}
	if effectiveCores <= 0 {
		return 0, false
	}
	usedCores := cpuRatio * denomCPUs
	pct := (usedCores / effectiveCores) * 100.0
	if math.IsNaN(pct) || math.IsInf(pct, 0) || pct < 0 {
		return 0, false
	}
	return pct, true
}

// ComputeCPULimit 计算 PVE 原生 cpulimit 值（与 Rust 后端 spec::cpu_limit_value 严格一致）：
//
//	1 核 × 1% = 0.01
//	1 核 × 50% = 0.5
//	2 核 × 25% = 0.5
//	4 核 × 20% = 0.8
//	4 核 × 100% = 4
//	未设置基础配额 = 0
func ComputeCPULimit(allocCores int, pct *int) float64 {
	if allocCores <= 0 || pct == nil || *pct <= 0 || *pct > 100 {
		return 0
	}
	return math.Round(float64(allocCores)*float64(*pct)) / 100.0
}

// EffectiveCPULimit 计算最终生效的 PVE cpulimit（取正常基础配额与临时防护限额中的更严格值）。
func EffectiveCPULimit(allocCores int, baseAllowance *int, capLimit *int) float64 {
	var effectivePct *int
	switch {
	case capLimit != nil && *capLimit > 0:
		v := *capLimit
		if baseAllowance != nil && *baseAllowance > 0 && *baseAllowance < v {
			v = *baseAllowance
		}
		effectivePct = &v
	case baseAllowance != nil && *baseAllowance > 0:
		v := *baseAllowance
		effectivePct = &v
	}
	return ComputeCPULimit(allocCores, effectivePct)
}

// FormatCPULimit 格式化 PVE cpulimit 参数值，去除多余尾随零。
func FormatCPULimit(v float64) string {
	if v <= 0 || math.IsNaN(v) || math.IsInf(v, 0) {
		return "0"
	}
	rounded := math.Round(v*100) / 100
	if math.Abs(rounded-math.Round(rounded)) < 1e-6 {
		return strconv.FormatInt(int64(math.Round(rounded)), 10)
	}
	s := strconv.FormatFloat(rounded, 'f', 2, 64)
	s = strings.TrimRight(s, "0")
	s = strings.TrimRight(s, ".")
	return s
}

func round1(v float64) float64 {
	return math.Round(v*10) / 10
}

// EvaluateCPU 推进单台实例的 CPU 防护状态机。
func EvaluateCPU(
	inst *InstanceRule,
	st *ResourceState,
	sample GuestSample,
	hasSample bool,
	now time.Time,
	mono time.Duration,
	maxGap time.Duration,
) EvalDecision {
	nowMs := now.UnixMilli()
	var dec EvalDecision
	prevStatus := st.Status
	if st.Status == "" {
		st.Status = StatusNormal
	}
	if inst.CPUAllowance != nil && *inst.CPUAllowance > 0 {
		st.NormalLimit = intPtr(*inst.CPUAllowance)
	} else {
		st.NormalLimit = nil
	}

	rule := inst.CPU
	enabled := rule != nil && rule.Enabled
	// pvestatd 停止更新时，重复的集群快照不能累计成持续超限。
	if sample.CPUValid && sample.CPUUptime > 0 {
		if sample.CPUUptime != st.lastCPUUptime {
			if sample.CPUUptime < st.lastCPUUptime {
				resetObservation(st)
			}
			st.lastCPUUptime, st.lastCPUUpdate = sample.CPUUptime, mono
		} else if mono-st.lastCPUUpdate >= 30*time.Second {
			sample.CPUValid = false
		}
	}
	if !enabled || !hasSample || !sample.Running || !sample.CPUValid {
		st.UsagePercent, st.SampledAt = nil, 0
	}

	// 1. 规则被禁用：如果当前仍处于临时限制或待恢复，尽快恢复正常基础配额。
	if !enabled {
		resetObservation(st)
		if st.AppliedLimit != nil || st.Status == StatusLimited || st.Status == StatusRestoring {
			st.Status = StatusRestoring
			dec.NeedRestore = true
			dec.Reason = "CPU 防护规则已禁用，恢复正常配额"
			dec.StateChanged = st.Status != prevStatus
			return dec
		}
		if st.Status != StatusNormal && st.Status != StatusError {
			st.Status = StatusNormal
			dec.StateChanged = true
		}
		return dec
	}

	// 2. 已经在等待恢复（例如上次恢复失败或到期）：继续尝试恢复，不重新计时。
	if st.Status == StatusRestoring {
		resetObservation(st)
		dec.NeedRestore = true
		dec.Reason = "临时 CPU 限制待恢复"
		return dec
	}

	// 3. 当前已处于临时限制（或上次恢复出错但仍有未解除限额）：
	// 限制期间不重复触发，也不延长恢复时间；到期后进入恢复。
	if st.AppliedLimit != nil && (st.Status == StatusLimited || st.Status == StatusError) {
		resetObservation(st)
		if st.Until <= nowMs {
			st.Status = StatusRestoring
			dec.NeedRestore = true
			dec.Reason = "临时 CPU 限制已到期，自动恢复正常配额"
			dec.StateChanged = st.Status != prevStatus
			return dec
		}
		// 限制期内仍更新最新采样占比供面板展示，但绝不延长 Until。
		if hasSample && sample.Running && sample.CPUValid {
			if pct, ok := ComputeCPUUsagePct(sample.CPURatio, sample.CPUs, inst.Cores, inst.CPUAllowance); ok {
				st.UsagePercent = float64Ptr(round1(pct))
				st.SampledAt = nowMs
			}
		}
		return dec
	}

	// 4. 正常或观察状态：采集失败、实例未运行或指标异常绝不视为 0 或持续超限，必须重置观察计时。
	if !hasSample || !sample.Running || !sample.CPUValid {
		if st.obsMono > 0 || st.Status == StatusObserving {
			resetObservation(st)
			st.Status = StatusNormal
			dec.StateChanged = true
		}
		st.lastSampleMono = 0
		return dec
	}

	// 采样间隔过长或实例重启（uptime 变小）：重置观察计时。
	if st.lastSampleMono > 0 && mono-st.lastSampleMono > maxGap {
		resetObservation(st)
	}
	if st.lastUptime > 0 && sample.Uptime > 0 && sample.Uptime < st.lastUptime {
		resetObservation(st)
	}
	st.lastSampleMono = mono
	st.lastUptime = sample.Uptime

	pct, ok := ComputeCPUUsagePct(sample.CPURatio, sample.CPUs, inst.Cores, inst.CPUAllowance)
	if !ok {
		resetObservation(st)
		if st.Status == StatusObserving {
			st.Status = StatusNormal
			dec.StateChanged = true
		}
		return dec
	}
	st.UsagePercent = float64Ptr(round1(pct))
	st.SampledAt = nowMs

	if pct < float64(rule.Threshold) {
		if st.obsMono > 0 || st.Status == StatusObserving || st.Status == StatusError {
			resetObservation(st)
			st.Status = StatusNormal
			st.LastError = ""
			dec.StateChanged = true
		}
		return dec
	}

	// 达到或超过阈值
	if st.obsMono == 0 {
		st.obsMono = mono
		st.ObservingSince = nowMs
		st.Status = StatusObserving
		st.Reason = fmt.Sprintf("CPU 占用 %.1f%% >= 阈值 %d%%", pct, rule.Threshold)
		dec.StateChanged = st.Status != prevStatus
		return dec
	}

	elapsed := mono - st.obsMono
	required := time.Duration(rule.DurationMinutes) * time.Minute
	if elapsed < required {
		st.Status = StatusObserving
		dec.StateChanged = st.Status != prevStatus
		return dec
	}

	// 持续超限满足条件，触发临时限制
	until := now.Add(time.Duration(rule.RecoveryMinutes) * time.Minute).UnixMilli()
	dec.NeedApply = true
	dec.TargetLimit = intPtr(rule.Limit)
	dec.TargetUntil = until
	dec.Reason = fmt.Sprintf("CPU 连续 %d 分钟达到 %.1f%%（阈值 %d%%），临时限制为 %d%%", rule.DurationMinutes, pct, rule.Threshold, rule.Limit)
	dec.StateChanged = true
	return dec
}

func resetObservation(st *ResourceState) {
	st.obsMono = 0
	st.ObservingSince = 0
}

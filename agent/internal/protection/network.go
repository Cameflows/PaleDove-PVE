package protection

import (
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"
)

// EffectiveBaseBandwidthMbps 计算 PVE 网卡实际生效的对称基础带宽（Mbps）。
// PVE 单张网卡只支持单个对称 rate 限速，上下行均非零时取较小值，确保防护阈值可达。
func EffectiveBaseBandwidthMbps(inMbps, outMbps int) int {
	if inMbps > 0 && outMbps > 0 {
		if inMbps < outMbps {
			return inMbps
		}
		return outMbps
	}
	if inMbps > outMbps {
		return inMbps
	}
	return outMbps
}

// EffectiveTargetBandwidthMbps 按优先级叠加最终生效带宽（Mbps）：
// 取正常套餐带宽、流量超额限速（若启用）、网络滥用防护临时限速（若启用）三者中的最严格正值。
func EffectiveTargetBandwidthMbps(inMbps, outMbps int, throttled bool, throttleRate int, capLimit *int) int {
	effOut := outMbps
	effIn := inMbps
	if throttled && throttleRate > 0 {
		if effOut > 0 {
			if throttleRate < effOut {
				effOut = throttleRate
			}
		} else {
			effOut = throttleRate
		}
		if effIn > 0 {
			if throttleRate < effIn {
				effIn = throttleRate
			}
		} else {
			effIn = throttleRate
		}
	}
	mbps := EffectiveBaseBandwidthMbps(effIn, effOut)
	if capLimit != nil && *capLimit > 0 {
		if mbps <= 0 || *capLimit < mbps {
			mbps = *capLimit
		}
	}
	return mbps
}

// MbpsToRateMBS 将 Mbps 换算为 PVE 网卡 rate 参数（MB/s，精确 3 位小数，与 Rust 后端完全一致）：
//
//	100 Mbps = 12.5 MB/s
//	50 Mbps  = 6.25 MB/s
//	10 Mbps  = 1.25 MB/s
//	1 Mbps   = 0.125 MB/s
func MbpsToRateMBS(mbps int) (float64, bool) {
	if mbps <= 0 {
		return 0, false
	}
	val := math.Round((float64(mbps)/8.0)*1000.0) / 1000.0
	if val < 0.001 {
		val = 0.001
	}
	return val, true
}

// FormatRateMBS 格式化 PVE 网卡 rate 值，去除多余尾随零。
func FormatRateMBS(mbs float64) string {
	if mbs <= 0 || math.IsNaN(mbs) || math.IsInf(mbs, 0) {
		return ""
	}
	rounded := math.Round(mbs*1000) / 1000
	if math.Abs(rounded-math.Round(rounded)) < 1e-6 {
		return strconv.FormatInt(int64(math.Round(rounded)), 10)
	}
	s := strconv.FormatFloat(rounded, 'f', 3, 64)
	s = strings.TrimRight(s, "0")
	s = strings.TrimRight(s, ".")
	return s
}

// ExtractNICRate 从 PVE 网卡配置字符串中提取 rate 参数（MB/s）。
func ExtractNICRate(raw string) (float64, bool) {
	for _, part := range strings.Split(raw, ",") {
		p := strings.TrimSpace(part)
		if strings.HasPrefix(p, "rate=") {
			v, err := strconv.ParseFloat(strings.TrimSpace(strings.TrimPrefix(p, "rate=")), 64)
			if err == nil && !math.IsNaN(v) && !math.IsInf(v, 0) && v > 0 {
				return v, true
			}
		}
	}
	return 0, false
}

// UpdateNICRate 仅替换、新增或删除网卡配置中的 rate 字段，完整保留 MAC、bridge、firewall、tag、mtu、queues、ip、gw、型号及未知参数。
// 返回更新后的字符串以及是否发生了实质性数值变化。
func UpdateNICRate(raw string, rateMBS *float64) (string, bool) {
	curRate, hasCur := ExtractNICRate(raw)
	if rateMBS == nil || *rateMBS <= 0 {
		if !hasCur {
			return raw, false
		}
	} else if hasCur && math.Abs(curRate-*rateMBS) < 1e-6 {
		return raw, false
	}

	var parts []string
	replaced := false
	for _, part := range strings.Split(raw, ",") {
		trimmed := strings.TrimSpace(part)
		if trimmed == "" {
			continue
		}
		if strings.HasPrefix(trimmed, "rate=") {
			if rateMBS != nil && *rateMBS > 0 && !replaced {
				parts = append(parts, "rate="+FormatRateMBS(*rateMBS))
				replaced = true
			}
			continue
		}
		parts = append(parts, trimmed)
	}
	if !replaced && rateMBS != nil && *rateMBS > 0 {
		parts = append(parts, "rate="+FormatRateMBS(*rateMBS))
	}
	next := strings.Join(parts, ",")
	return next, next != raw
}

func round2(v float64) float64 {
	return math.Round(v*100) / 100
}

// EvaluateNetwork 推进单台实例的网络滥用防护状态机。
// 使用真实采样时间差计算入站与出站 Mbps，取较高者作为判断依据；
// 计数器重置、代次变化、实例重启、网卡变更、缺少逐网卡数据或采样间隔过长时均中断观察并重建基线。
func EvaluateNetwork(
	inst *InstanceRule,
	st *ResourceState,
	base *NetBaseline,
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

	baseMbps := EffectiveBaseBandwidthMbps(inst.BandwidthIn, inst.BandwidthOut)
	if baseMbps > 0 {
		st.NormalLimit = intPtr(baseMbps)
	} else {
		st.NormalLimit = nil
	}

	rule := inst.Network
	enabled := rule != nil && rule.Enabled && baseMbps > 0
	// 只展示本轮有效的速率，计数器中断后不复用旧占比。
	st.UsagePercent, st.CurrentMbps, st.SampledAt = nil, nil, 0

	// 1. 规则禁用或基础带宽未配置：若有残留临时限速，尽快恢复。
	if !enabled {
		resetObservation(st)
		*base = NetBaseline{}
		if st.AppliedLimit != nil || st.Status == StatusLimited || st.Status == StatusRestoring {
			st.Status = StatusRestoring
			dec.NeedRestore = true
			dec.Reason = "网络防护规则已禁用，恢复正常带宽"
			dec.StateChanged = st.Status != prevStatus
			return dec
		}
		if st.Status != StatusNormal && st.Status != StatusError {
			st.Status = StatusNormal
			dec.StateChanged = true
		}
		return dec
	}

	// 2. 等待恢复中：继续尝试恢复。
	if st.Status == StatusRestoring {
		resetObservation(st)
		dec.NeedRestore = true
		dec.Reason = "临时网络限速待恢复"
		return dec
	}

	// 3. 处于临时限速（或恢复出错仍有未解除限速）：到期后恢复，期间绝不延长恢复时间。
	// 采集异常不影响已有临时限速的到期恢复。
	if st.AppliedLimit != nil && (st.Status == StatusLimited || st.Status == StatusError) {
		resetObservation(st)
		if st.Until <= nowMs {
			st.Status = StatusRestoring
			dec.NeedRestore = true
			dec.Reason = "临时网络限速已到期，自动恢复正常带宽"
			dec.StateChanged = st.Status != prevStatus
			return dec
		}
		// 限速期内若样本有效，仍刷新当前观测速率（不改变限速与恢复时间）
		if hasSample && sample.Running && sample.NetValid {
			if mbps, ok := computeNetMbps(base, sample, mono, maxGap); ok {
				pct := mbps / float64(baseMbps) * 100.0
				st.CurrentMbps = float64Ptr(round2(mbps))
				st.UsagePercent = float64Ptr(round1(pct))
				st.SampledAt = nowMs
			}
		} else {
			*base = NetBaseline{}
		}
		return dec
	}

	// 4. 正常或观察状态：缺少逐网卡数据或实例未运行时，中断连续超限并清空基线。
	if !hasSample || !sample.Running || !sample.NetValid {
		*base = NetBaseline{}
		if st.obsMono > 0 || st.Status == StatusObserving {
			resetObservation(st)
			st.Status = StatusNormal
			dec.StateChanged = true
		}
		return dec
	}

	maxMbps, ok := computeNetMbps(base, sample, mono, maxGap)
	if !ok {
		// 首次建立基线、计数器重置、代次变更、网卡重建、重启或间隔过长：中断本次连续观察。
		if st.obsMono > 0 || st.Status == StatusObserving {
			resetObservation(st)
			st.Status = StatusNormal
			dec.StateChanged = true
		}
		return dec
	}

	usagePct := maxMbps / float64(baseMbps) * 100.0
	st.CurrentMbps = float64Ptr(round2(maxMbps))
	st.UsagePercent = float64Ptr(round1(usagePct))
	st.SampledAt = nowMs

	if usagePct < float64(rule.Threshold) {
		if st.obsMono > 0 || st.Status == StatusObserving || st.Status == StatusError {
			resetObservation(st)
			st.Status = StatusNormal
			st.LastError = ""
			dec.StateChanged = true
		}
		return dec
	}

	if st.obsMono == 0 {
		st.obsMono = mono
		st.ObservingSince = nowMs
		st.Status = StatusObserving
		st.Reason = fmt.Sprintf("公网带宽 %.2f Mbps（%.1f%%）>= 阈值 %d%%", maxMbps, usagePct, rule.Threshold)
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

	until := now.Add(time.Duration(rule.RecoveryMinutes) * time.Minute).UnixMilli()
	dec.NeedApply = true
	dec.TargetLimit = intPtr(rule.Limit)
	dec.TargetUntil = until
	dec.Reason = fmt.Sprintf("公网带宽连续 %d 分钟达到 %.2f Mbps（%.1f%%，阈值 %d%%），临时限速为 %d Mbps", rule.DurationMinutes, maxMbps, usagePct, rule.Threshold, rule.Limit)
	dec.StateChanged = true
	return dec
}

// computeNetMbps 使用真实时间差计算入站与出站 Mbps 并取较大值；
// 若基线不存在、间隔过长、计数器回绕/重置、代次变化、网卡变化或实例重启，则重建基线并返回 false。
func computeNetMbps(base *NetBaseline, sample GuestSample, mono time.Duration, maxGap time.Duration) (float64, bool) {
	nextBase := NetBaseline{
		perNIC:    sample.perNIC,
		Valid:     true,
		Mono:      mono,
		Uptime:    sample.Uptime,
		Rx:        sample.NetRx,
		Tx:        sample.NetTx,
		Gen:       sample.NetGen,
		NICSetKey: sample.NICSetKey,
	}
	if !base.Valid {
		*base = nextBase
		return 0, false
	}
	dt := mono - base.Mono
	if dt <= 0 || dt > maxGap {
		*base = nextBase
		return 0, false
	}
	if base.Uptime > 0 && sample.Uptime > 0 && sample.Uptime < base.Uptime {
		*base = nextBase
		return 0, false
	}
	if base.Gen != sample.NetGen || base.NICSetKey != sample.NICSetKey {
		*base = nextBase
		return 0, false
	}
	if sample.NetRx < base.Rx || sample.NetTx < base.Tx {
		*base = nextBase
		return 0, false
	}
	for i, counters := range sample.perNIC {
		if counters[0] < base.perNIC[i][0] || counters[1] < base.perNIC[i][1] {
			*base = nextBase
			return 0, false
		}
	}
	dtSec := dt.Seconds()
	rxMbps := float64(sample.NetRx-base.Rx) * 8.0 / dtSec / 1_000_000.0
	txMbps := float64(sample.NetTx-base.Tx) * 8.0 / dtSec / 1_000_000.0
	*base = nextBase
	if rxMbps > txMbps {
		return rxMbps, true
	}
	return txMbps, true
}

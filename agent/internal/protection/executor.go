package protection

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/paledove/agent/internal/pve"
)

var (
	ErrOwnershipMismatch = errors.New("PVE 实例归属校验失败，拒绝修改")
	ErrTemplateGuest     = errors.New("目标实例为模板，拒绝修改")
	ErrInstanceLocked    = errors.New("目标实例处于 PVE 锁定状态（迁移/备份/重装中）")
	ErrDigestConflict    = errors.New("PVE 配置 digest 并发冲突")
)

const (
	defaultWriteConcurrency = 4
	maxDigestRetries        = 3
	defaultTaskPollInterval = 500 * time.Millisecond
	defaultTaskWaitTimeout  = 2 * time.Minute
)

// PVEExecutor 通过本机 pvesh 调用 PVE 原生配置接口执行 CPU（cpulimit）和公网网卡（rate）限制及恢复。
// 特点：
// 1. 每次修改前重新读取配置并严格核验节点、类型、VMID、paledove-id、paledove-name、模板与锁定状态；
// 2. 同一实例写操作串行化，节点总写并发受限；
// 3. 仅下发发生变化的 cpulimit 与 net0/net1，绝不触碰 net2（VPC）、cpuunits、cores、内存、磁盘等无关字段；
// 4. 携带 digest 并发保护并在冲突时重读重试；
// 5. 若 PVE 返回异步 UPID，轮询任务完成并验证 exitstatus 后才标记成功。
type PVEExecutor struct {
	pve              *pve.Client
	localNode        string
	sem              chan struct{}
	instMuLock       sync.Mutex
	instMu           map[int]*sync.Mutex
	taskPollInterval time.Duration
	taskWaitTimeout  time.Duration
}

func NewPVEExecutor(pveClient *pve.Client) *PVEExecutor {
	return &PVEExecutor{
		pve:              pveClient,
		localNode:        pveClient.LocalNode(),
		sem:              make(chan struct{}, defaultWriteConcurrency),
		instMu:           map[int]*sync.Mutex{},
		taskPollInterval: defaultTaskPollInterval,
		taskWaitTimeout:  defaultTaskWaitTimeout,
	}
}

func (e *PVEExecutor) lockInstance(instanceID int) func() {
	e.instMuLock.Lock()
	mu, ok := e.instMu[instanceID]
	if !ok {
		mu = &sync.Mutex{}
		e.instMu[instanceID] = mu
	}
	e.instMuLock.Unlock()
	mu.Lock()
	return mu.Unlock
}

func (e *PVEExecutor) ReadConfig(ctx context.Context, pveNode, guestType string, vmid int) (GuestConfigSnapshot, error) {
	if !pve.ValidNodeName(pveNode) || pveNode != e.localNode {
		return GuestConfigSnapshot{}, fmt.Errorf("%w：目标节点 %q 与本机 %q 不匹配", ErrOwnershipMismatch, pveNode, e.localNode)
	}
	if guestType != "qemu" && guestType != "lxc" {
		return GuestConfigSnapshot{}, fmt.Errorf("无效的实例类型 %q", guestType)
	}
	if vmid < 100 {
		return GuestConfigSnapshot{}, fmt.Errorf("无效的 VMID %d", vmid)
	}
	apiPath := fmt.Sprintf("/nodes/%s/%s/%d/config", pveNode, guestType, vmid)
	raw, stderr, err := e.pve.RunJSON(ctx, "pvesh", "get", apiPath, "--output-format", "json")
	if err != nil {
		return GuestConfigSnapshot{}, fmt.Errorf("读取 PVE 实例配置失败（%s）：%w (%s)", apiPath, err, stderr)
	}
	var obj map[string]json.RawMessage
	if err := json.Unmarshal(raw, &obj); err != nil {
		return GuestConfigSnapshot{}, fmt.Errorf("解析 PVE 实例配置失败（%s）：%w", apiPath, err)
	}
	snap := GuestConfigSnapshot{
		Raw: map[string]string{},
	}
	for k, v := range obj {
		s := rawToString(v)
		snap.Raw[k] = s
	}
	snap.Digest = strings.TrimSpace(snap.Raw["digest"])
	snap.Description = snap.Raw["description"]
	snap.Lock = strings.TrimSpace(snap.Raw["lock"])
	if tpl := strings.TrimSpace(snap.Raw["template"]); tpl == "1" || strings.EqualFold(tpl, "true") {
		snap.Template = true
	}
	if cpuStr := strings.TrimSpace(snap.Raw["cpulimit"]); cpuStr != "" {
		if val, err := strconv.ParseFloat(cpuStr, 64); err == nil && !math.IsNaN(val) && !math.IsInf(val, 0) && val >= 0 {
			snap.CPULimit = val
			snap.HasCPULimit = true
		}
	}
	return snap, nil
}

func (e *PVEExecutor) Apply(ctx context.Context, req ApplyRequest) error {
	if !pve.ValidNodeName(req.PVENode) {
		return fmt.Errorf("无效的 PVE 节点名 %q", req.PVENode)
	}
	if req.GuestType != "qemu" && req.GuestType != "lxc" {
		return fmt.Errorf("无效的实例类型 %q", req.GuestType)
	}
	if req.VMID < 100 || req.InstanceID <= 0 || strings.TrimSpace(req.InstanceName) == "" {
		return fmt.Errorf("实例身份参数不完整（id=%d name=%q vmid=%d）", req.InstanceID, req.InstanceName, req.VMID)
	}
	if req.SetCPULimit != nil && (math.IsNaN(*req.SetCPULimit) || math.IsInf(*req.SetCPULimit, 0) || *req.SetCPULimit < 0) {
		return fmt.Errorf("无效的 cpulimit 数值：%v", *req.SetCPULimit)
	}
	if req.TargetNetRateMBS != nil && (math.IsNaN(*req.TargetNetRateMBS) || math.IsInf(*req.TargetNetRateMBS, 0) || *req.TargetNetRateMBS < 0) {
		return fmt.Errorf("无效的网卡 rate 数值：%v", *req.TargetNetRateMBS)
	}

	// 同实例串行化
	unlock := e.lockInstance(req.InstanceID)
	defer unlock()

	// 全局写操作并发受限
	select {
	case e.sem <- struct{}{}:
		defer func() { <-e.sem }()
	case <-ctx.Done():
		return ctx.Err()
	}

	var lastErr error
	for attempt := 0; attempt < maxDigestRetries; attempt++ {
		if err := ctx.Err(); err != nil {
			return err
		}
		cfg, err := e.ReadConfig(ctx, req.PVENode, req.GuestType, req.VMID)
		if err != nil {
			return err
		}
		if err := verifyGuestIdentity(req, cfg); err != nil {
			return err
		}

		apiPath := fmt.Sprintf("/nodes/%s/%s/%d/config", req.PVENode, req.GuestType, req.VMID)
		args := []string{"set", apiPath}
		changed := false

		// CPU 防护：仅修改 cpulimit，绝不触碰 cores / sockets / cpuunits / memory / swap / disk
		if req.SetCPULimit != nil {
			target := *req.SetCPULimit
			if req.GuestType == "qemu" && target > 128 {
				return fmt.Errorf("KVM cpulimit 超过上限 128：%v", target)
			}
			current := 0.0
			if cfg.HasCPULimit {
				current = cfg.CPULimit
			}
			if math.Abs(target-current) > 1e-6 {
				args = append(args, "--cpulimit", FormatCPULimit(target))
				changed = true
			}
		}

		// 网络防护：仅修改白名单内的 net0 / net1 的 rate 字段，完整保留所有其他网卡选项，绝不触碰 net2
		if req.UpdateNetwork {
			nics := sanitizePublicNICs(req.PublicNICs)
			for _, nic := range nics {
				raw, exists := cfg.Raw[nic]
				if !exists || strings.TrimSpace(raw) == "" {
					return fmt.Errorf("实例 %d（VMID %d）缺少公网网卡 %s 配置，已停止修改", req.InstanceID, req.VMID, nic)
				}
				next, nicChanged := UpdateNICRate(raw, req.TargetNetRateMBS)
				if nicChanged {
					args = append(args, "--"+nic, next)
					changed = true
				}
			}
		}

		if req.DiskLimits != nil {
			if req.GuestType != "qemu" {
				return errors.New("仅 KVM 支持硬盘带宽限制")
			}
			diskArgs, err := diskConfigArgs(cfg.Raw, *req.DiskLimits)
			if err != nil {
				return fmt.Errorf("%w: %w", errDiskConfig, err)
			}
			args = append(args, diskArgs...)
			changed = changed || len(diskArgs) > 0
		}

		// 防止重复写入相同的 PVE 参数
		if !changed {
			return nil
		}

		if cfg.Digest == "" {
			return fmt.Errorf("实例 %d 缺少 PVE 配置 digest，拒绝覆盖", req.InstanceID)
		}
		args = append(args, "--digest", cfg.Digest)
		args = append(args, "--output-format", "json")

		out, stderr, err := e.pve.RunJSON(ctx, "pvesh", args...)
		if err != nil {
			combined := strings.ToLower(stderr + " " + string(out) + " " + err.Error())
			if strings.Contains(combined, "digest") || strings.Contains(combined, "modified configuration") {
				lastErr = fmt.Errorf("%w: %s", ErrDigestConflict, strings.TrimSpace(stderr))
				continue
			}
			if strings.Contains(combined, "lock") {
				return fmt.Errorf("%w: %s", ErrInstanceLocked, strings.TrimSpace(stderr))
			}
			return fmt.Errorf("PVE 配置更新失败（%s）：%w (%s)", apiPath, err, strings.TrimSpace(stderr))
		}

		// 若 PVE 返回异步任务 UPID，必须等待任务完成并确认最终结果
		if upid := extractUPID(out); upid != "" {
			if err := e.waitTask(ctx, req.PVENode, upid); err != nil {
				return err
			}
		}
		return nil
	}
	if lastErr != nil {
		return lastErr
	}
	return ErrDigestConflict
}

func verifyGuestIdentity(req ApplyRequest, cfg GuestConfigSnapshot) error {
	if cfg.Template {
		return fmt.Errorf("%w（VMID %d）", ErrTemplateGuest, req.VMID)
	}
	if cfg.Lock != "" {
		return fmt.Errorf("%w：%s（VMID %d）", ErrInstanceLocked, cfg.Lock, req.VMID)
	}
	id, name := pve.ParseMetadata(cfg.Description)
	if id != req.InstanceID || name != req.InstanceName {
		return fmt.Errorf("%w：期望 id=%d name=%q，实际 id=%d name=%q（VMID %d）",
			ErrOwnershipMismatch, req.InstanceID, req.InstanceName, id, name, req.VMID)
	}
	return nil
}

func sanitizePublicNICs(nics []string) []string {
	seen := map[string]bool{}
	var out []string
	if len(nics) == 0 {
		return []string{"net0"}
	}
	for _, n := range nics {
		if (n == "net0" || n == "net1") && !seen[n] {
			seen[n] = true
			out = append(out, n)
		}
	}
	if len(out) == 0 {
		return []string{"net0"}
	}
	return out
}

func extractUPID(out []byte) string {
	trimmed := strings.TrimSpace(string(out))
	if trimmed == "" || trimmed == "null" {
		return ""
	}
	var s string
	if err := json.Unmarshal([]byte(trimmed), &s); err == nil {
		trimmed = strings.TrimSpace(s)
	}
	if strings.HasPrefix(trimmed, "UPID:") {
		return trimmed
	}
	return ""
}

func (e *PVEExecutor) waitTask(ctx context.Context, pveNode, upid string) error {
	// 简单验证 UPID 不含路径穿越字符
	if strings.ContainsAny(upid, "/\\ \t\r\n") {
		return fmt.Errorf("无效的 PVE 任务 UPID：%q", upid)
	}
	waitCtx := ctx
	var cancel context.CancelFunc
	if _, hasDeadline := ctx.Deadline(); !hasDeadline {
		waitCtx, cancel = context.WithTimeout(ctx, e.taskWaitTimeout)
		defer cancel()
	}
	apiPath := fmt.Sprintf("/nodes/%s/tasks/%s/status", pveNode, upid)
	ticker := time.NewTicker(e.taskPollInterval)
	defer ticker.Stop()

	for {
		raw, stderr, err := e.pve.RunJSON(waitCtx, "pvesh", "get", apiPath, "--output-format", "json")
		if err != nil {
			return fmt.Errorf("查询 PVE 异步任务状态失败（%s）：%w (%s)", upid, err, stderr)
		}
		var st struct {
			Status     string `json:"status"`
			ExitStatus string `json:"exitstatus"`
		}
		if err := json.Unmarshal(raw, &st); err != nil {
			return fmt.Errorf("解析 PVE 异步任务状态失败（%s）：%w", upid, err)
		}
		if strings.EqualFold(st.Status, "stopped") {
			if st.ExitStatus == "OK" || strings.HasPrefix(st.ExitStatus, "WARNINGS:") {
				return nil
			}
			return fmt.Errorf("PVE 异步任务执行失败（%s）：%s", upid, st.ExitStatus)
		}
		select {
		case <-waitCtx.Done():
			return fmt.Errorf("等待 PVE 异步任务超时（%s）：%w", upid, waitCtx.Err())
		case <-ticker.C:
		}
	}
}

func rawToString(raw json.RawMessage) string {
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" || trimmed == "null" {
		return ""
	}
	var s string
	if err := json.Unmarshal(raw, &s); err == nil {
		return s
	}
	return trimmed
}

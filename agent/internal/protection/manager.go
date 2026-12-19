package protection

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"math"
	"net/http"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/paledove/agent/internal/logx"
	"github.com/paledove/agent/internal/panel"
)

const (
	periodicReconcileEvery = 5 * time.Minute
	periodicReportEvery    = 60 * time.Second
	maxPendingEvents       = 500
	maxHandledCommands     = 200
)

// PanelClientAdapter 将 panel.Client 适配为 PanelAPI，并严格校验签名与响应完整性。
type PanelClientAdapter struct {
	client *panel.Client
}

func NewPanelAdapter(client *panel.Client) *PanelClientAdapter {
	return &PanelClientAdapter{client: client}
}

func (p *PanelClientAdapter) Signed() bool     { return p.client != nil && p.client.Signed() }
func (p *PanelClientAdapter) PanelURL() string { return p.client.Config().PanelURL }
func (p *PanelClientAdapter) NodeID() int {
	id, _ := strconv.Atoi(strings.TrimSpace(p.client.Config().NodeID))
	return id
}

func (p *PanelClientAdapter) FetchRules(ctx context.Context) (*NodeRules, error) {
	if !p.Signed() {
		return nil, errors.New("未启用 HMAC 签名认证，拒绝拉取防护规则")
	}
	res, err := p.client.Request(ctx, http.MethodGet, "/api/agent/nodes/protection", nil)
	if err != nil {
		return nil, err
	}
	if res.Status != http.StatusOK {
		return nil, fmt.Errorf("面板返回 HTTP %d：%s", res.Status, logx.Truncate(strings.TrimSpace(string(res.Body)), 200))
	}
	if !res.Verified {
		return nil, errors.New("防护规则响应签名校验失败，拒绝覆盖本地规则")
	}
	var rules NodeRules
	if err := json.Unmarshal(res.Body, &rules); err != nil {
		return nil, fmt.Errorf("防护规则 JSON 解析失败：%w", err)
	}
	if rules.NodeID <= 0 || rules.NodeID != p.NodeID() {
		return nil, fmt.Errorf("防护规则节点 ID 不匹配（期望 %d，实际 %d）", p.NodeID(), rules.NodeID)
	}
	if strings.TrimSpace(rules.PanelID) == "" || rules.Generation <= 0 || rules.Version <= 0 {
		return nil, errors.New("防护规则响应不完整（缺少 panelId、generation 或 version）")
	}
	if !isValidWireMode(rules.Mode) {
		return nil, fmt.Errorf("防护规则包含未知执行模式 %q", rules.Mode)
	}
	return &rules, nil
}

func (p *PanelClientAdapter) ReportState(ctx context.Context, report StateReport) (*StateReportResponse, error) {
	if !p.Signed() {
		return nil, errors.New("未启用 HMAC 签名认证，无法上报防护状态")
	}
	body, err := json.Marshal(report)
	if err != nil {
		return nil, err
	}
	res, err := p.client.Request(ctx, http.MethodPost, "/api/agent/nodes/protection-state", body)
	if err != nil {
		return nil, err
	}
	if res.Status != http.StatusOK {
		return nil, fmt.Errorf("状态上报失败 HTTP %d：%s", res.Status, logx.Truncate(strings.TrimSpace(string(res.Body)), 200))
	}
	if !res.Verified {
		return nil, errors.New("状态上报响应签名校验失败")
	}
	var out StateReportResponse
	if err := json.Unmarshal(res.Body, &out); err != nil {
		return nil, fmt.Errorf("解析状态上报响应失败：%w", err)
	}
	return &out, nil
}

func isValidWireMode(m string) bool {
	return m == ModePanel || m == ModeTakeover || m == ModeAgent || m == ModeRelease
}

// Manager 宿主机本地资源防护管理器：独立于面板心跳自主运行采样、判断、PVE 限速与到期恢复。
type Manager struct {
	panel     PanelAPI
	collector Collector
	executor  Executor
	store     Store
	clock     Clock

	mu            sync.Mutex
	rules         *NodeRules
	state         *PersistentState
	nodeError     string
	corruptStore  bool
	syncedOnce    bool
	panelOffline  bool
	needFullSync  bool
	lastReportAt  time.Time
	lastSyncAt    time.Time
	pendingHint   *Hint
	hintCh        chan struct{}
	flushCh       chan struct{}
	intervalCh    chan time.Duration
	currentPeriod time.Duration
}

func NewManager(panelAPI PanelAPI, collector Collector, executor Executor, store Store, clock Clock) *Manager {
	if clock == nil {
		clock = NewRealClock()
	}
	return &Manager{
		panel:         panelAPI,
		collector:     collector,
		executor:      executor,
		store:         store,
		clock:         clock,
		hintCh:        make(chan struct{}, 1),
		flushCh:       make(chan struct{}, 1),
		intervalCh:    make(chan time.Duration, 1),
		currentPeriod: DefaultInterval,
	}
}

// NotifyHint 接收来自签名心跳的轻量规则版本提示（非阻塞，不耦合心跳生命周期）。
func (m *Manager) NotifyHint(hint *Hint) {
	if hint == nil {
		return
	}
	cp := *hint
	m.mu.Lock()
	m.pendingHint = &cp
	m.mu.Unlock()
	select {
	case m.hintCh <- struct{}{}:
	default:
	}
}

func (m *Manager) signalFlush() {
	select {
	case m.flushCh <- struct{}{}:
	default:
	}
}

// Init 启动阶段加载本地持久化规则与状态、验证面板/节点归属、清理重启前观察计时、
// 对账崩溃前未完成意图并立即尝试恢复已到期限制——绝不等待面板心跳成功！
func (m *Manager) Init(ctx context.Context) error {
	m.mu.Lock()
	defer m.mu.Unlock()

	loadedRules, rErr := m.store.LoadRules()
	loadedState, sErr := m.store.LoadState()
	if errors.Is(rErr, ErrCorruptStore) || errors.Is(sErr, ErrCorruptStore) {
		m.corruptStore = true
		m.nodeError = fmt.Sprintf("本地防护状态文件损坏，已停止盲目修改 PVE 配置：%v %v", rErr, sErr)
		log.Printf("[protection] %s", m.nodeError)
		return fmt.Errorf("%w", ErrCorruptStore)
	}
	if rErr != nil {
		log.Printf("[protection] 读取 rules.json 失败：%v", rErr)
	}
	if sErr != nil {
		log.Printf("[protection] 读取 state.json 失败：%v", sErr)
	}

	// 校验本地缓存是否属于当前面板和当前节点，防止重新注册到其他面板或节点时误用旧状态
	expectedNodeID := m.panel.NodeID()
	expectedURL := strings.TrimRight(m.panel.PanelURL(), "/")

	if loadedRules != nil && expectedNodeID > 0 && loadedRules.NodeID != expectedNodeID {
		log.Printf("[protection] 本地 rules.json 属于节点 %d（当前节点 %d），已忽略旧缓存", loadedRules.NodeID, expectedNodeID)
		loadedRules = nil
	}
	if loadedState != nil {
		urlMismatch := loadedState.PanelURL != "" && expectedURL != "" && strings.TrimRight(loadedState.PanelURL, "/") != expectedURL
		nodeMismatch := expectedNodeID > 0 && loadedState.NodeID > 0 && loadedState.NodeID != expectedNodeID
		panelIDMismatch := loadedRules != nil && loadedState.PanelID != "" && loadedRules.PanelID != "" && loadedState.PanelID != loadedRules.PanelID
		if urlMismatch || nodeMismatch || panelIDMismatch {
			log.Printf("[protection] 本地 state.json 归属与当前面板/节点不匹配（stored node=%d url=%s），已隔离旧状态且不修改 PVE", loadedState.NodeID, loadedState.PanelURL)
			loadedState = nil
		}
	}

	if loadedState == nil {
		loadedState = &PersistentState{
			PanelURL:        expectedURL,
			NodeID:          expectedNodeID,
			Mode:            ModePanel,
			Generation:      0,
			HandledCommands: map[string]CommandResult{},
			Instances:       map[int]*InstanceState{},
		}
		if loadedRules != nil {
			loadedState.PanelID = loadedRules.PanelID
			loadedState.Mode = loadedRules.Mode
			loadedState.Generation = loadedRules.Generation
		}
	}
	if loadedState.Instances == nil {
		loadedState.Instances = map[int]*InstanceState{}
	}
	if loadedState.HandledCommands == nil {
		loadedState.HandledCommands = map[string]CommandResult{}
	}

	// 重启后清理未触发的观察计时（不延长、不清除已生效临时限制）
	for _, ist := range loadedState.Instances {
		resetObservation(&ist.CPU)
		if ist.CPU.Status == StatusObserving {
			ist.CPU.Status = StatusNormal
		}
		resetObservation(&ist.Network)
		if ist.Network.Status == StatusObserving {
			ist.Network.Status = StatusNormal
		}
		ist.netBaseline = NetBaseline{}
	}

	m.rules = loadedRules
	m.state = loadedState
	if loadedRules != nil && loadedRules.Interval > 0 {
		m.setIntervalLocked(loadedRules.Interval)
	}

	// 启动后立即处理崩溃遗留意图与已到期限制（无需等待面板上线）
	if m.rules != nil && (m.state.Mode == ModeAgent || m.state.Mode == ModeTakeover) {
		m.reconcilePendingIntentsLocked(ctx)
		m.restoreExpiredOnStartupLocked(ctx)
		_ = m.store.SaveState(m.state)
	}
	return nil
}

// Run 启动独立的宿主机防护主循环，在 ctx 取消时优雅退出并落盘状态。
func (m *Manager) Run(ctx context.Context) {
	if err := m.Init(ctx); err != nil && !errors.Is(err, ErrCorruptStore) {
		log.Printf("[protection] 初始化警告：%v", err)
	}
	// 启动后尝试拉取一次最新规则（失败不影响已缓存规则本地运行）
	if m.panel.Signed() {
		_ = m.SyncRules(ctx)
	}

	m.mu.Lock()
	period := m.currentPeriod
	m.mu.Unlock()

	sampleTicker := time.NewTicker(period)
	reconcileTicker := time.NewTicker(periodicReconcileEvery)
	reportTicker := time.NewTicker(periodicReportEvery)
	defer sampleTicker.Stop()
	defer reconcileTicker.Stop()
	defer reportTicker.Stop()

	for {
		select {
		case <-ctx.Done():
			m.mu.Lock()
			if m.state != nil && !m.corruptStore {
				_ = m.store.SaveState(m.state)
			}
			m.mu.Unlock()
			return

		case nextPeriod := <-m.intervalCh:
			sampleTicker.Reset(nextPeriod)

		case <-m.hintCh:
			m.handleHint(ctx)

		case <-sampleTicker.C:
			m.Step(ctx)

		case <-m.flushCh:
			_ = m.FlushReports(ctx, false)

		case <-reconcileTicker.C:
			if m.panel.Signed() {
				_ = m.SyncRules(ctx)
			}

		case <-reportTicker.C:
			if m.panel.Signed() {
				_ = m.FlushReports(ctx, false)
			}
		}
	}
}

func (m *Manager) setIntervalLocked(sec int) {
	d := time.Duration(sec) * time.Second
	if d < MinInterval {
		d = DefaultInterval
	}
	if d > MaxInterval {
		d = MaxInterval
	}
	if d != m.currentPeriod {
		m.currentPeriod = d
		select {
		case m.intervalCh <- d:
		default:
		}
	}
}

func (m *Manager) handleHint(ctx context.Context) {
	m.mu.Lock()
	hint := m.pendingHint
	m.pendingHint = nil
	needSync := false
	if hint != nil {
		if hint.Interval > 0 {
			m.setIntervalLocked(hint.Interval)
		}
		if !m.syncedOnce || m.rules == nil || m.corruptStore {
			needSync = true
		} else if hint.Generation > m.state.Generation ||
			(hint.Generation == m.state.Generation && hint.Version > m.rules.Version) ||
			hint.Mode != m.state.Mode {
			needSync = true
		}
	}
	needFlush := m.panelOffline || m.needFullSync || (m.state != nil && m.state.PendingAck != nil)
	m.mu.Unlock()

	if needSync {
		_ = m.SyncRules(ctx)
	}
	if needFlush {
		_ = m.FlushReports(ctx, true)
	}
}

// SyncRules 从面板拉取经过签名的完整防护规则，仅在验证通过且代次/版本未回滚时替换本地规则。
func (m *Manager) SyncRules(ctx context.Context) error {
	if !m.panel.Signed() {
		return nil
	}
	fetchCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()

	newRules, err := m.panel.FetchRules(fetchCtx)
	if err != nil {
		m.mu.Lock()
		m.panelOffline = true
		m.needFullSync = true
		m.mu.Unlock()
		logx.Once("protection-sync-err:"+err.Error(), "[protection] 拉取防护规则失败，保留本地有效规则继续运行：%v", err)
		return err
	}

	m.mu.Lock()
	defer m.mu.Unlock()

	wasOffline := m.panelOffline
	m.panelOffline = false
	if wasOffline {
		m.needFullSync = true
	}

	// 防回滚：拒绝旧代次或同代次旧版本覆盖本地有效规则
	if !m.corruptStore && m.state != nil && m.rules != nil {
		if newRules.Generation < m.state.Generation {
			return fmt.Errorf("忽略旧代次规则（got %d < local %d）", newRules.Generation, m.state.Generation)
		}
		if newRules.Generation == m.state.Generation && newRules.Version < m.rules.Version {
			return fmt.Errorf("忽略旧版本规则（got %d < local %d）", newRules.Version, m.rules.Version)
		}
	}
	// 防止跨面板规则意外覆盖
	if m.state != nil && m.state.PanelID != "" && newRules.PanelID != m.state.PanelID && m.state.Generation > 0 {
		log.Printf("[protection] 检测到面板标识变化（%s -> %s），重置本地绑定并采用新签名规则", m.state.PanelID, newRules.PanelID)
		m.state.Instances = map[int]*InstanceState{}
		m.state.HandledCommands = map[string]CommandResult{}
		m.state.PendingEvents = nil
	}

	// 如果之前因为本地文件损坏暂停写入，收到全新合法签名规则后可安全重建
	if m.corruptStore {
		m.corruptStore = false
		m.nodeError = ""
	}
	if m.state == nil {
		m.state = &PersistentState{
			HandledCommands: map[string]CommandResult{},
			Instances:       map[int]*InstanceState{},
		}
	}
	m.state.PanelID = newRules.PanelID
	m.state.PanelURL = strings.TrimRight(m.panel.PanelURL(), "/")
	m.state.NodeID = newRules.NodeID
	m.state.Generation = newRules.Generation
	if newRules.Interval > 0 {
		m.setIntervalLocked(newRules.Interval)
	}

	m.rules = newRules
	m.syncedOnce = true
	m.lastSyncAt = m.clock.Now()

	// 处理执行权交接模式
	switch newRules.Mode {
	case ModeRelease:
		// 优雅释放执行权回面板：立即停止新判定，同步全部生效限制并发送 RELEASE 确认
		m.state.Mode = ModePanel
		m.state.PendingAck = &HandoverAck{
			Action:      "RELEASE",
			Generation:  newRules.Generation,
			RuleVersion: newRules.Version,
		}
		for _, ist := range m.state.Instances {
			resetObservation(&ist.CPU)
			if ist.CPU.Status == StatusObserving {
				ist.CPU.Status = StatusNormal
			}
			resetObservation(&ist.Network)
			if ist.Network.Status == StatusObserving {
				ist.Network.Status = StatusNormal
			}
			ist.Dirty = true
		}
		m.needFullSync = true
		_ = m.store.SaveRules(m.rules)
		_ = m.store.SaveState(m.state)
		m.signalFlush()
		return nil

	case ModePanel:
		m.state.Mode = ModePanel
		m.state.PendingAck = nil
		_ = m.store.SaveRules(m.rules)
		_ = m.store.SaveState(m.state)
		return nil

	case ModeTakeover:
		m.state.Mode = ModeAgent
		m.reconcileRulesLocked(ctx, newRules, true)
		m.state.PendingAck = &HandoverAck{
			Action:      "TAKEOVER",
			Generation:  newRules.Generation,
			RuleVersion: newRules.Version,
		}
		m.needFullSync = true
		_ = m.store.SaveRules(m.rules)
		_ = m.store.SaveState(m.state)
		m.signalFlush()
		return nil

	case ModeAgent:
		m.state.Mode = ModeAgent
		if m.state.PendingAck != nil && m.state.PendingAck.Generation < newRules.Generation {
			m.state.PendingAck = nil
		}
		m.reconcileRulesLocked(ctx, newRules, false)
		m.executeCommandsLocked(ctx, newRules)
		_ = m.store.SaveRules(m.rules)
		_ = m.store.SaveState(m.state)
		if m.needFullSync || m.hasDirtyLocked() {
			m.signalFlush()
		}
		return nil
	}
	return nil
}

// reconcileRulesLocked 对齐面板最新实例列表与规则：
// - 不再存在于本节点列表中的实例（已删除或已迁走）：停止跟踪，绝不修改其 PVE 配置；
// - 仍在列表中的实例：合并接管初始限额、规则未变时保留计时、规则禁用时立即恢复、基础配额更严格时立即收紧。
func (m *Manager) reconcileRulesLocked(ctx context.Context, rules *NodeRules, isTakeover bool) {
	nowMs := m.clock.Now().UnixMilli()
	activeIDs := map[int]bool{}
	for i := range rules.Instances {
		inst := &rules.Instances[i]
		activeIDs[inst.InstanceID] = true

		ist, exists := m.state.Instances[inst.InstanceID]
		if !exists {
			ist = &InstanceState{
				InstanceID: inst.InstanceID,
				VMID:       inst.VMID,
				Name:       inst.Name,
				Type:       inst.Type,
				CPU:        ResourceState{Status: StatusNormal},
				Network:    ResourceState{Status: StatusNormal},
			}
			m.state.Instances[inst.InstanceID] = ist
		}
		// 若同 ID 实例 VMID 变化（例如重装/迁回），清理旧的观察基线
		if ist.VMID != inst.VMID || ist.Type != inst.Type {
			resetObservation(&ist.CPU)
			resetObservation(&ist.Network)
			ist.netBaseline = NetBaseline{}
		}
		ist.VMID = inst.VMID
		ist.Name = inst.Name
		ist.Type = inst.Type
		ist.LastRuleVersion = rules.Version

		// 规则内容变化时重置未触发的观察计时；内容未变时保留观察计时和恢复时间！
		if !rulesEqual(ist.LastCPURule, inst.CPU) {
			resetObservation(&ist.CPU)
			if ist.CPU.Status == StatusObserving {
				ist.CPU.Status = StatusNormal
			}
			ist.LastCPURule = cloneRule(inst.CPU)
		}
		if !rulesEqual(ist.LastNetRule, inst.Network) {
			resetObservation(&ist.Network)
			if ist.Network.Status == StatusObserving {
				ist.Network.Status = StatusNormal
			}
			ist.LastNetRule = cloneRule(inst.Network)
		}

		// 接管时继承面板已生效的临时限额及剩余恢复时间（若本地已有未过期记录则不延长）
		if isTakeover {
			if cap := inst.InitialCaps.CPU; cap != nil && cap.Limit > 0 && cap.Until > nowMs && ist.CPU.AppliedLimit == nil {
				ist.CPU.Status = StatusLimited
				ist.CPU.AppliedLimit = intPtr(cap.Limit)
				ist.CPU.Until = cap.Until
				if ist.CPU.TriggeredAt == 0 {
					ist.CPU.TriggeredAt = nowMs
				}
				ist.CPU.Reason = "从面板接管已生效的 CPU 临时限制"
				ist.Dirty = true
			}
			if cap := inst.InitialCaps.Network; cap != nil && cap.Limit > 0 && cap.Until > nowMs && ist.Network.AppliedLimit == nil {
				ist.Network.Status = StatusLimited
				ist.Network.AppliedLimit = intPtr(cap.Limit)
				ist.Network.Until = cap.Until
				if ist.Network.TriggeredAt == 0 {
					ist.Network.TriggeredAt = nowMs
				}
				ist.Network.Reason = "从面板接管已生效的网络临时限速"
				ist.Dirty = true
			}
		}

		// 若基础配额/超额限速发生变化，或接管对账，或规则被主动禁用：立即计算当前生效目标并必要时与 PVE 对账
		var needCPU, needNet bool
		var cpuRestore, netRestore bool

		if ist.CPU.AppliedLimit != nil {
			if inst.CPU == nil || !inst.CPU.Enabled || ist.CPU.Until <= nowMs {
				ist.CPU.Status = StatusRestoring
				needCPU = true
				cpuRestore = true
			} else if isTakeover {
				needCPU = true
			} else {
				// 若管理员把基础配额调得比当前临时限额还低，立即收紧 PVE 生效值
				eff := EffectiveCPULimit(inst.Cores, inst.CPUAllowance, ist.CPU.AppliedLimit)
				capOnly := ComputeCPULimit(inst.Cores, ist.CPU.AppliedLimit)
				if eff < capOnly-1e-6 {
					needCPU = true
				}
			}
		}

		baseMbps := EffectiveBaseBandwidthMbps(inst.BandwidthIn, inst.BandwidthOut)
		if ist.Network.AppliedLimit != nil {
			if inst.Network == nil || !inst.Network.Enabled || baseMbps <= 0 || ist.Network.Until <= nowMs {
				ist.Network.Status = StatusRestoring
				needNet = true
				netRestore = true
			} else if isTakeover {
				needNet = true
			} else {
				// 流量超额限速与临时防护叠加：若超额限速更严格，确保立即下发最严格值
				needNet = true
			}
		}

		if needCPU || needNet {
			m.applyInstanceChangesLocked(ctx, inst, ist, changePlan{
				applyCPU:   needCPU && !cpuRestore,
				restoreCPU: cpuRestore,
				cpuReason:  "规则同步与对账",
				applyNet:   needNet && !netRestore,
				restoreNet: netRestore,
				netReason:  "规则同步与对账",
			})
		}
	}

	// 已从面板节点列表移除的实例（删除或已迁往其他节点）：直接从本地追踪中删除，严禁对其 VMID 执行恢复
	for id := range m.state.Instances {
		if !activeIDs[id] {
			delete(m.state.Instances, id)
		}
	}
}

// Step 执行一个完整的本地采样、判断、PVE 写入与恢复周期。
// 完全独立于面板连接状态，可在面板离线期间自主触发与恢复。
func (m *Manager) Step(ctx context.Context) {
	m.mu.Lock()
	defer m.mu.Unlock()

	if m.corruptStore || m.rules == nil || m.state == nil {
		return
	}
	if m.state.Mode != ModeAgent && m.state.Mode != ModeTakeover {
		return
	}

	now := m.clock.Now()
	nowMs := now.UnixMilli()
	mono := m.clock.Mono()
	maxGap := m.currentPeriod * 3
	if maxGap < 45*time.Second {
		maxGap = 45 * time.Second
	}

	// 先处理上次崩溃残留的 PendingIntent
	m.reconcilePendingIntentsLocked(ctx)

	// 批量采集节点级指标（失败时不阻断已有临时限制的到期恢复！）
	collectCtx, cancel := context.WithTimeout(ctx, 8*time.Second)
	samples, collectErr := m.collector.Collect(collectCtx, m.rules)
	cancel()
	if collectErr != nil {
		m.nodeError = logx.Truncate(collectErr.Error(), 400)
		logx.Once("protection-collect:"+m.nodeError, "[protection] 指标采集部分异常（已有临时限制仍会到期恢复）：%v", collectErr)
	} else if m.nodeError != "" {
		m.nodeError = ""
	}

	// 分别评估每台实例的 CPU 与网络状态机（两者完全独立，但同周期同时变化时合并一次 PVE 更新）
	var immediateFlush bool
	for i := range m.rules.Instances {
		inst := &m.rules.Instances[i]
		ist, ok := m.state.Instances[inst.InstanceID]
		if !ok {
			ist = &InstanceState{
				InstanceID:      inst.InstanceID,
				VMID:            inst.VMID,
				Name:            inst.Name,
				Type:            inst.Type,
				LastRuleVersion: m.rules.Version,
				LastCPURule:     cloneRule(inst.CPU),
				LastNetRule:     cloneRule(inst.Network),
				CPU:             ResourceState{Status: StatusNormal},
				Network:         ResourceState{Status: StatusNormal},
			}
			m.state.Instances[inst.InstanceID] = ist
		}

		sample, hasSample := samples[GuestKey{Type: inst.Type, VMID: inst.VMID}]
		cpuDec := EvaluateCPU(inst, &ist.CPU, sample, hasSample, now, mono, maxGap)
		netDec := EvaluateNetwork(inst, &ist.Network, &ist.netBaseline, sample, hasSample, now, mono, maxGap)

		if cpuDec.StateChanged || netDec.StateChanged {
			ist.Dirty = true
		}

		// 检查退避重试窗口
		canExecCPU := (cpuDec.NeedApply || cpuDec.NeedRestore) && (ist.CPU.NextRetryAt == 0 || nowMs >= ist.CPU.NextRetryAt)
		canExecNet := (netDec.NeedApply || netDec.NeedRestore) && (ist.Network.NextRetryAt == 0 || nowMs >= ist.Network.NextRetryAt)

		if canExecCPU || canExecNet {
			plan := changePlan{
				applyCPU:   canExecCPU && cpuDec.NeedApply,
				restoreCPU: canExecCPU && cpuDec.NeedRestore,
				cpuLimit:   cpuDec.TargetLimit,
				cpuUntil:   cpuDec.TargetUntil,
				cpuReason:  cpuDec.Reason,
				applyNet:   canExecNet && netDec.NeedApply,
				restoreNet: canExecNet && netDec.NeedRestore,
				netLimit:   netDec.TargetLimit,
				netUntil:   netDec.TargetUntil,
				netReason:  netDec.Reason,
			}
			if m.applyInstanceChangesLocked(ctx, inst, ist, plan) {
				immediateFlush = true
			}
		}
	}

	m.state.UpdatedAt = nowMs
	_ = m.store.SaveState(m.state)

	if immediateFlush {
		m.signalFlush()
	}
}

type changePlan struct {
	applyCPU   bool
	restoreCPU bool
	cpuLimit   *int
	cpuUntil   int64
	cpuReason  string
	cpuCmdID   string

	applyNet   bool
	restoreNet bool
	netLimit   *int
	netUntil   int64
	netReason  string
	netCmdID   string
}

// applyInstanceChangesLocked 执行单台实例的 CPU/网络合并 PVE 写入：
// 1. 写入 PVE 前先持久化 PendingIntent；
// 2. 调用 PVE 原生接口（身份校验 + digest + UPID 等待）；
// 3. 成功后更新最终状态与事件；失败时保留待恢复/限额状态并按退避策略重试。
func (m *Manager) applyInstanceChangesLocked(ctx context.Context, inst *InstanceRule, ist *InstanceState, plan changePlan) bool {
	nowMs := m.clock.Now().UnixMilli()
	pveNode := strings.TrimSpace(m.rules.PVENode)
	req := ApplyRequest{
		PVENode:      pveNode,
		GuestType:    inst.Type,
		VMID:         inst.VMID,
		InstanceID:   inst.InstanceID,
		InstanceName: inst.Name,
		PublicNICs:   inst.PublicNICs,
	}

	if plan.applyCPU || plan.restoreCPU {
		var capLimit *int
		var action string
		var until int64
		var triggeredAt int64
		if plan.applyCPU {
			capLimit = plan.cpuLimit
			if capLimit == nil {
				capLimit = ist.CPU.AppliedLimit
			}
			action = "APPLY"
			until = plan.cpuUntil
			if until == 0 {
				until = ist.CPU.Until
			}
			triggeredAt = ist.CPU.TriggeredAt
			if triggeredAt == 0 {
				triggeredAt = nowMs
			}
		} else {
			action = "RESTORE"
			if plan.cpuCmdID != "" {
				action = "RELEASE"
			}
		}
		targetCPU := EffectiveCPULimit(inst.Cores, inst.CPUAllowance, capLimit)
		req.SetCPULimit = float64Ptr(targetCPU)
		ist.CPU.PendingIntent = &PendingIntent{
			Action:         action,
			TargetCPULimit: float64Ptr(targetCPU),
			AppliedLimit:   cloneIntPtr(capLimit),
			Until:          until,
			TriggeredAt:    triggeredAt,
			CommandID:      plan.cpuCmdID,
			Reason:         plan.cpuReason,
			CreatedAt:      nowMs,
		}
	}

	if plan.applyNet || plan.restoreNet {
		var capLimit *int
		var action string
		var until int64
		var triggeredAt int64
		if plan.applyNet {
			capLimit = plan.netLimit
			if capLimit == nil {
				capLimit = ist.Network.AppliedLimit
			}
			action = "APPLY"
			until = plan.netUntil
			if until == 0 {
				until = ist.Network.Until
			}
			triggeredAt = ist.Network.TriggeredAt
			if triggeredAt == 0 {
				triggeredAt = nowMs
			}
		} else {
			action = "RESTORE"
			if plan.netCmdID != "" {
				action = "RELEASE"
			}
		}
		targetMbps := EffectiveTargetBandwidthMbps(inst.BandwidthIn, inst.BandwidthOut, inst.TrafficThrottled, inst.ThrottleRate, capLimit)
		var targetRate *float64
		if mbs, ok := MbpsToRateMBS(targetMbps); ok {
			targetRate = float64Ptr(mbs)
		}
		req.UpdateNetwork = true
		req.TargetNetRateMBS = targetRate
		ist.Network.PendingIntent = &PendingIntent{
			Action:        action,
			TargetNetRate: targetRate,
			AppliedLimit:  cloneIntPtr(capLimit),
			Until:         until,
			TriggeredAt:   triggeredAt,
			CommandID:     plan.netCmdID,
			Reason:        plan.netReason,
			CreatedAt:     nowMs,
		}
	}

	// 写入 PVE 前先持久化待执行意图，保证写入 PVE 后崩溃也可对账恢复
	m.state.UpdatedAt = nowMs
	_ = m.store.SaveState(m.state)

	execCtx, cancel := context.WithTimeout(ctx, 30*time.Second)
	err := m.executor.Apply(execCtx, req)
	cancel()

	if err != nil {
		errText := logx.Truncate(err.Error(), 400)
		if plan.applyCPU || plan.restoreCPU {
			ist.CPU.PendingIntent = nil
			ist.CPU.LastError = errText
			ist.CPU.RetryCount++
			ist.CPU.NextRetryAt = nowMs + backoffDuration(ist.CPU.RetryCount).Milliseconds()
			if plan.restoreCPU {
				// 恢复失败不得提前删除限制记录！保留 AppliedLimit 和 RESTORING 状态等待重试。
				ist.CPU.Status = StatusRestoring
			} else {
				ist.CPU.Status = StatusError
			}
			m.enqueueEventLocked(PendingEvent{
				EventKey:     fmt.Sprintf("err-%d-%d-cpu-%d-%d", m.state.Generation, inst.InstanceID, nowMs, ist.CPU.RetryCount),
				InstanceID:   intPtr(inst.InstanceID),
				VMID:         intPtr(inst.VMID),
				Name:         inst.Name,
				Kind:         "cpu",
				Action:       "ERROR",
				LimitValue:   cloneIntPtr(ist.CPU.AppliedLimit),
				UsagePercent: cloneFloatPtr(ist.CPU.UsagePercent),
				Reason:       plan.cpuReason,
				Error:        errText,
				OccurredAt:   nowMs,
			})
		}
		if plan.applyNet || plan.restoreNet {
			ist.Network.PendingIntent = nil
			ist.Network.LastError = errText
			ist.Network.RetryCount++
			ist.Network.NextRetryAt = nowMs + backoffDuration(ist.Network.RetryCount).Milliseconds()
			if plan.restoreNet {
				ist.Network.Status = StatusRestoring
			} else {
				ist.Network.Status = StatusError
			}
			m.enqueueEventLocked(PendingEvent{
				EventKey:     fmt.Sprintf("err-%d-%d-net-%d-%d", m.state.Generation, inst.InstanceID, nowMs, ist.Network.RetryCount),
				InstanceID:   intPtr(inst.InstanceID),
				VMID:         intPtr(inst.VMID),
				Name:         inst.Name,
				Kind:         "network",
				Action:       "ERROR",
				LimitValue:   cloneIntPtr(ist.Network.AppliedLimit),
				UsagePercent: cloneFloatPtr(ist.Network.UsagePercent),
				Reason:       plan.netReason,
				Error:        errText,
				OccurredAt:   nowMs,
			})
		}
		ist.Dirty = true
		logx.Once(fmt.Sprintf("prot-exec-err:%d:%s", inst.InstanceID, errText),
			"[protection] 实例 #%d（VMID %d）执行 PVE 限额变更失败：%v", inst.InstanceID, inst.VMID, err)
		return true
	}

	// PVE 执行成功：提交最终状态并生成事件
	if plan.applyCPU {
		wasLimited := ist.CPU.AppliedLimit != nil && ist.CPU.Status == StatusLimited
		intent := ist.CPU.PendingIntent
		ist.CPU.PendingIntent = nil
		ist.CPU.Status = StatusLimited
		ist.CPU.AppliedLimit = cloneIntPtr(intent.AppliedLimit)
		ist.CPU.TriggeredAt = intent.TriggeredAt
		ist.CPU.Until = intent.Until
		ist.CPU.Reason = plan.cpuReason
		ist.CPU.LastError = ""
		ist.CPU.RetryCount = 0
		ist.CPU.NextRetryAt = 0
		resetObservation(&ist.CPU)
		if !wasLimited {
			m.enqueueEventLocked(PendingEvent{
				EventKey:     fmt.Sprintf("trig-%d-%d-cpu-%d", m.state.Generation, inst.InstanceID, intent.TriggeredAt),
				InstanceID:   intPtr(inst.InstanceID),
				VMID:         intPtr(inst.VMID),
				Name:         inst.Name,
				Kind:         "cpu",
				Action:       "TRIGGERED",
				LimitValue:   cloneIntPtr(ist.CPU.AppliedLimit),
				UsagePercent: cloneFloatPtr(ist.CPU.UsagePercent),
				Reason:       plan.cpuReason,
				OccurredAt:   nowMs,
			})
		}
	} else if plan.restoreCPU {
		action := "RECOVERED"
		if plan.cpuCmdID != "" {
			action = "RELEASED"
		}
		ist.CPU.PendingIntent = nil
		ist.CPU.Status = StatusNormal
		ist.CPU.AppliedLimit = nil
		ist.CPU.TriggeredAt = 0
		ist.CPU.Until = 0
		ist.CPU.Reason = plan.cpuReason
		ist.CPU.LastError = ""
		ist.CPU.RetryCount = 0
		ist.CPU.NextRetryAt = 0
		resetObservation(&ist.CPU)
		m.enqueueEventLocked(PendingEvent{
			EventKey:     fmt.Sprintf("%s-%d-%d-cpu-%d", strings.ToLower(action), m.state.Generation, inst.InstanceID, nowMs),
			InstanceID:   intPtr(inst.InstanceID),
			VMID:         intPtr(inst.VMID),
			Name:         inst.Name,
			Kind:         "cpu",
			Action:       action,
			LimitValue:   cloneIntPtr(inst.CPUAllowance),
			UsagePercent: cloneFloatPtr(ist.CPU.UsagePercent),
			Reason:       plan.cpuReason,
			OccurredAt:   nowMs,
		})
	}

	if plan.applyNet {
		wasLimited := ist.Network.AppliedLimit != nil && ist.Network.Status == StatusLimited
		intent := ist.Network.PendingIntent
		ist.Network.PendingIntent = nil
		ist.Network.Status = StatusLimited
		ist.Network.AppliedLimit = cloneIntPtr(intent.AppliedLimit)
		ist.Network.TriggeredAt = intent.TriggeredAt
		ist.Network.Until = intent.Until
		ist.Network.Reason = plan.netReason
		ist.Network.LastError = ""
		ist.Network.RetryCount = 0
		ist.Network.NextRetryAt = 0
		resetObservation(&ist.Network)
		if !wasLimited {
			m.enqueueEventLocked(PendingEvent{
				EventKey:     fmt.Sprintf("trig-%d-%d-net-%d", m.state.Generation, inst.InstanceID, intent.TriggeredAt),
				InstanceID:   intPtr(inst.InstanceID),
				VMID:         intPtr(inst.VMID),
				Name:         inst.Name,
				Kind:         "network",
				Action:       "TRIGGERED",
				LimitValue:   cloneIntPtr(ist.Network.AppliedLimit),
				UsagePercent: cloneFloatPtr(ist.Network.UsagePercent),
				Reason:       plan.netReason,
				OccurredAt:   nowMs,
			})
		}
	} else if plan.restoreNet {
		action := "RECOVERED"
		if plan.netCmdID != "" {
			action = "RELEASED"
		}
		baseMbps := EffectiveBaseBandwidthMbps(inst.BandwidthIn, inst.BandwidthOut)
		ist.Network.PendingIntent = nil
		ist.Network.Status = StatusNormal
		ist.Network.AppliedLimit = nil
		ist.Network.TriggeredAt = 0
		ist.Network.Until = 0
		ist.Network.Reason = plan.netReason
		ist.Network.LastError = ""
		ist.Network.RetryCount = 0
		ist.Network.NextRetryAt = 0
		resetObservation(&ist.Network)
		m.enqueueEventLocked(PendingEvent{
			EventKey:     fmt.Sprintf("%s-%d-%d-net-%d", strings.ToLower(action), m.state.Generation, inst.InstanceID, nowMs),
			InstanceID:   intPtr(inst.InstanceID),
			VMID:         intPtr(inst.VMID),
			Name:         inst.Name,
			Kind:         "network",
			Action:       action,
			LimitValue:   intPtr(baseMbps),
			UsagePercent: cloneFloatPtr(ist.Network.UsagePercent),
			Reason:       plan.netReason,
			OccurredAt:   nowMs,
		})
	}

	ist.Dirty = true
	return true
}

// reconcilePendingIntentsLocked 处理“写入 PVE 成功但 Agent 随后崩溃”的恢复对账：
// 读取当前 PVE 配置，若已达到意图目标则直接提交状态，否则重试执行。
func (m *Manager) reconcilePendingIntentsLocked(ctx context.Context) {
	if m.rules == nil {
		return
	}
	byID := map[int]*InstanceRule{}
	for i := range m.rules.Instances {
		byID[m.rules.Instances[i].InstanceID] = &m.rules.Instances[i]
	}
	nowMs := m.clock.Now().UnixMilli()
	for id, ist := range m.state.Instances {
		if ist.CPU.PendingIntent == nil && ist.Network.PendingIntent == nil {
			continue
		}
		inst, ok := byID[id]
		if !ok {
			ist.CPU.PendingIntent = nil
			ist.Network.PendingIntent = nil
			continue
		}
		readCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
		cfg, err := m.executor.ReadConfig(readCtx, m.rules.PVENode, inst.Type, inst.VMID)
		cancel()

		var plan changePlan
		if intent := ist.CPU.PendingIntent; intent != nil {
			matched := false
			if err == nil && intent.TargetCPULimit != nil {
				cur := 0.0
				if cfg.HasCPULimit {
					cur = cfg.CPULimit
				}
				if math.Abs(cur-*intent.TargetCPULimit) < 1e-6 {
					matched = true
				}
			}
			if matched {
				// PVE 写入在崩溃前已生效，直接提交本地状态，避免重复写 PVE 或重复延长恢复时间
				ist.CPU.PendingIntent = nil
				if intent.Action == "APPLY" {
					ist.CPU.Status = StatusLimited
					ist.CPU.AppliedLimit = cloneIntPtr(intent.AppliedLimit)
					ist.CPU.TriggeredAt = intent.TriggeredAt
					ist.CPU.Until = intent.Until
					ist.CPU.Reason = intent.Reason
					ist.CPU.LastError = ""
					m.enqueueEventLocked(PendingEvent{
						EventKey:   fmt.Sprintf("trig-%d-%d-cpu-%d", m.state.Generation, inst.InstanceID, intent.TriggeredAt),
						InstanceID: intPtr(inst.InstanceID),
						VMID:       intPtr(inst.VMID),
						Name:       inst.Name,
						Kind:       "cpu",
						Action:     "TRIGGERED",
						LimitValue: cloneIntPtr(intent.AppliedLimit),
						Reason:     intent.Reason,
						OccurredAt: nowMs,
					})
				} else {
					ist.CPU.Status = StatusNormal
					ist.CPU.AppliedLimit = nil
					ist.CPU.TriggeredAt = 0
					ist.CPU.Until = 0
					ist.CPU.Reason = intent.Reason
					ist.CPU.LastError = ""
					act := "RECOVERED"
					if intent.Action == "RELEASE" {
						act = "RELEASED"
					}
					m.enqueueEventLocked(PendingEvent{
						EventKey:   fmt.Sprintf("%s-%d-%d-cpu-%d", strings.ToLower(act), m.state.Generation, inst.InstanceID, intent.CreatedAt),
						InstanceID: intPtr(inst.InstanceID),
						VMID:       intPtr(inst.VMID),
						Name:       inst.Name,
						Kind:       "cpu",
						Action:     act,
						Reason:     intent.Reason,
						OccurredAt: nowMs,
					})
				}
				ist.Dirty = true
			} else {
				if intent.Action == "APPLY" {
					plan.applyCPU = true
					plan.cpuLimit = cloneIntPtr(intent.AppliedLimit)
					plan.cpuUntil = intent.Until
					plan.cpuReason = intent.Reason
				} else {
					plan.restoreCPU = true
					plan.cpuReason = intent.Reason
					plan.cpuCmdID = intent.CommandID
				}
			}
		}

		if intent := ist.Network.PendingIntent; intent != nil {
			matched := false
			if err == nil {
				if rawNet0, ok := cfg.Raw["net0"]; ok {
					curRate, hasRate := ExtractNICRate(rawNet0)
					if intent.TargetNetRate == nil || *intent.TargetNetRate <= 0 {
						matched = !hasRate
					} else if hasRate && math.Abs(curRate-*intent.TargetNetRate) < 1e-6 {
						matched = true
					}
				}
			}
			if matched {
				ist.Network.PendingIntent = nil
				if intent.Action == "APPLY" {
					ist.Network.Status = StatusLimited
					ist.Network.AppliedLimit = cloneIntPtr(intent.AppliedLimit)
					ist.Network.TriggeredAt = intent.TriggeredAt
					ist.Network.Until = intent.Until
					ist.Network.Reason = intent.Reason
					ist.Network.LastError = ""
					m.enqueueEventLocked(PendingEvent{
						EventKey:   fmt.Sprintf("trig-%d-%d-net-%d", m.state.Generation, inst.InstanceID, intent.TriggeredAt),
						InstanceID: intPtr(inst.InstanceID),
						VMID:       intPtr(inst.VMID),
						Name:       inst.Name,
						Kind:       "network",
						Action:     "TRIGGERED",
						LimitValue: cloneIntPtr(intent.AppliedLimit),
						Reason:     intent.Reason,
						OccurredAt: nowMs,
					})
				} else {
					ist.Network.Status = StatusNormal
					ist.Network.AppliedLimit = nil
					ist.Network.TriggeredAt = 0
					ist.Network.Until = 0
					ist.Network.Reason = intent.Reason
					ist.Network.LastError = ""
					act := "RECOVERED"
					if intent.Action == "RELEASE" {
						act = "RELEASED"
					}
					m.enqueueEventLocked(PendingEvent{
						EventKey:   fmt.Sprintf("%s-%d-%d-net-%d", strings.ToLower(act), m.state.Generation, inst.InstanceID, intent.CreatedAt),
						InstanceID: intPtr(inst.InstanceID),
						VMID:       intPtr(inst.VMID),
						Name:       inst.Name,
						Kind:       "network",
						Action:     act,
						Reason:     intent.Reason,
						OccurredAt: nowMs,
					})
				}
				ist.Dirty = true
			} else {
				if intent.Action == "APPLY" {
					plan.applyNet = true
					plan.netLimit = cloneIntPtr(intent.AppliedLimit)
					plan.netUntil = intent.Until
					plan.netReason = intent.Reason
				} else {
					plan.restoreNet = true
					plan.netReason = intent.Reason
					plan.netCmdID = intent.CommandID
				}
			}
		}

		if plan.applyCPU || plan.restoreCPU || plan.applyNet || plan.restoreNet {
			m.applyInstanceChangesLocked(ctx, inst, ist, plan)
		}
	}
}

// restoreExpiredOnStartupLocked 启动后立即恢复已过期的限制（不等待面板心跳）。
func (m *Manager) restoreExpiredOnStartupLocked(ctx context.Context) {
	if m.rules == nil {
		return
	}
	nowMs := m.clock.Now().UnixMilli()
	byID := map[int]*InstanceRule{}
	for i := range m.rules.Instances {
		byID[m.rules.Instances[i].InstanceID] = &m.rules.Instances[i]
	}
	for id, ist := range m.state.Instances {
		inst, ok := byID[id]
		if !ok {
			continue
		}
		var plan changePlan
		if (ist.CPU.AppliedLimit != nil || ist.CPU.Status == StatusRestoring) && (ist.CPU.Until <= nowMs || ist.CPU.Status == StatusRestoring) {
			plan.restoreCPU = true
			plan.cpuReason = "Agent 重启后恢复已到期 CPU 限制"
		}
		if (ist.Network.AppliedLimit != nil || ist.Network.Status == StatusRestoring) && (ist.Network.Until <= nowMs || ist.Network.Status == StatusRestoring) {
			plan.restoreNet = true
			plan.netReason = "Agent 重启后恢复已到期网络限速"
		}
		if plan.restoreCPU || plan.restoreNet {
			m.applyInstanceChangesLocked(ctx, inst, ist, plan)
		}
	}
}

// executeCommandsLocked 执行面板签名下发的手动解除限制等指令，并在 PVE 确认完成后回传回执。
func (m *Manager) executeCommandsLocked(ctx context.Context, rules *NodeRules) {
	if len(rules.Commands) == 0 {
		return
	}
	byID := map[int]*InstanceRule{}
	for i := range rules.Instances {
		byID[rules.Instances[i].InstanceID] = &rules.Instances[i]
	}
	nowMs := m.clock.Now().UnixMilli()
	for _, cmd := range rules.Commands {
		if cmd.ID == "" || cmd.Action != "RELEASE" {
			continue
		}
		if prev, done := m.state.HandledCommands[cmd.ID]; done {
			if !prev.Reported {
				m.signalFlush()
			}
			continue
		}
		inst, ok := byID[cmd.InstanceID]
		if !ok {
			m.recordCommandResultLocked(CommandResult{
				ID:          cmd.ID,
				InstanceID:  cmd.InstanceID,
				Status:      "FAILED",
				Error:       "实例不在当前节点规则列表中，拒绝执行",
				CompletedAt: nowMs,
			})
			continue
		}
		ist, exists := m.state.Instances[cmd.InstanceID]
		if !exists {
			ist = &InstanceState{
				InstanceID: inst.InstanceID,
				VMID:       inst.VMID,
				Name:       inst.Name,
				Type:       inst.Type,
				CPU:        ResourceState{Status: StatusNormal},
				Network:    ResourceState{Status: StatusNormal},
			}
			m.state.Instances[cmd.InstanceID] = ist
		}
		var plan changePlan
		if cmd.Kind == "cpu" || cmd.Kind == "all" {
			plan.restoreCPU = true
			plan.cpuReason = "管理员手动解除 CPU 临时限制"
			plan.cpuCmdID = cmd.ID
		}
		if cmd.Kind == "network" || cmd.Kind == "all" {
			plan.restoreNet = true
			plan.netReason = "管理员手动解除网络临时限速"
			plan.netCmdID = cmd.ID
		}
		if !plan.restoreCPU && !plan.restoreNet {
			continue
		}
		m.applyInstanceChangesLocked(ctx, inst, ist, plan)

		var cmdErr string
		if plan.restoreCPU && ist.CPU.LastError != "" {
			cmdErr = ist.CPU.LastError
		}
		if plan.restoreNet && ist.Network.LastError != "" {
			if cmdErr != "" {
				cmdErr += "; "
			}
			cmdErr += ist.Network.LastError
		}
		status := "SUCCEEDED"
		if cmdErr != "" {
			status = "FAILED"
		}
		m.recordCommandResultLocked(CommandResult{
			ID:          cmd.ID,
			InstanceID:  cmd.InstanceID,
			Status:      status,
			Error:       cmdErr,
			CompletedAt: m.clock.Now().UnixMilli(),
		})
		m.signalFlush()
	}
}

func (m *Manager) recordCommandResultLocked(res CommandResult) {
	if m.state.HandledCommands == nil {
		m.state.HandledCommands = map[string]CommandResult{}
	}
	m.state.HandledCommands[res.ID] = res
	if len(m.state.HandledCommands) > maxHandledCommands {
		// 清理已上报的较早回执
		for k, v := range m.state.HandledCommands {
			if v.Reported && len(m.state.HandledCommands) > maxHandledCommands {
				delete(m.state.HandledCommands, k)
			}
		}
	}
}

func (m *Manager) enqueueEventLocked(ev PendingEvent) {
	m.state.PendingEvents = append(m.state.PendingEvents, ev)
	if len(m.state.PendingEvents) > maxPendingEvents {
		m.state.PendingEvents = m.state.PendingEvents[len(m.state.PendingEvents)-maxPendingEvents:]
	}
}

func (m *Manager) hasDirtyLocked() bool {
	if m.state == nil {
		return false
	}
	if m.state.PendingAck != nil || len(m.state.PendingEvents) > 0 {
		return true
	}
	for _, cmd := range m.state.HandledCommands {
		if !cmd.Reported {
			return true
		}
	}
	for _, ist := range m.state.Instances {
		if ist.Dirty {
			return true
		}
	}
	return false
}

// FlushReports 向面板分批签名上报状态、事件、交接确认与指令回执。
func (m *Manager) FlushReports(ctx context.Context, forceFull bool) error {
	if !m.panel.Signed() {
		return nil
	}
	m.mu.Lock()
	if m.state == nil || m.state.Generation <= 0 {
		m.mu.Unlock()
		return nil
	}
	full := forceFull || m.needFullSync
	if !full && !m.hasDirtyLocked() && m.nodeError == "" && m.clock.Now().Sub(m.lastReportAt) < periodicReportEvery {
		m.mu.Unlock()
		return nil
	}

	nowMs := m.clock.Now().UnixMilli()
	ruleVersion := int64(0)
	if m.rules != nil {
		ruleVersion = m.rules.Version
	}
	m.state.Seq++
	seq := m.state.Seq
	gen := m.state.Generation
	nodeErr := m.nodeError
	var ack *HandoverAck
	if m.state.PendingAck != nil {
		cp := *m.state.PendingAck
		ack = &cp
	}

	var cmdResults []CommandResult
	for _, cr := range m.state.HandledCommands {
		if !cr.Reported {
			cmdResults = append(cmdResults, cr)
		}
	}

	// 收集需要上报的实例（全量或脏项）
	var ids []int
	for id, ist := range m.state.Instances {
		if full || ist.Dirty || ist.CPU.Status != StatusNormal || ist.Network.Status != StatusNormal {
			ids = append(ids, id)
		}
	}
	sort.Ints(ids)
	instReports := make([]InstanceStateReport, 0, len(ids))
	for _, id := range ids {
		ist := m.state.Instances[id]
		instReports = append(instReports, buildInstanceReport(ist, ruleVersion, seq))
	}

	events := make([]PendingEvent, len(m.state.PendingEvents))
	copy(events, m.state.PendingEvents)
	_ = m.store.SaveState(m.state)
	m.mu.Unlock()

	// 分批上报，控制单次请求体大小
	totalBatches := 1
	if n := (len(instReports) + MaxBatchInstances - 1) / MaxBatchInstances; n > totalBatches {
		totalBatches = n
	}
	if n := (len(events) + MaxBatchEvents - 1) / MaxBatchEvents; n > totalBatches {
		totalBatches = n
	}

	var staleResp *StateReportResponse
	for batch := 0; batch < totalBatches; batch++ {
		iStart := batch * MaxBatchInstances
		iEnd := iStart + MaxBatchInstances
		if iStart > len(instReports) {
			iStart = len(instReports)
		}
		if iEnd > len(instReports) {
			iEnd = len(instReports)
		}
		eStart := batch * MaxBatchEvents
		eEnd := eStart + MaxBatchEvents
		if eStart > len(events) {
			eStart = len(events)
		}
		if eEnd > len(events) {
			eEnd = len(events)
		}
		rep := StateReport{
			Generation:  gen,
			RuleVersion: ruleVersion,
			Seq:         seq,
			ReportedAt:  nowMs,
			NodeError:   nodeErr,
			Instances:   instReports[iStart:iEnd],
			Events:      events[eStart:eEnd],
		}
		// 交接确认与指令回执放在最后一批，确保全部状态先到达面板
		if batch == totalBatches-1 {
			rep.HandoverAck = ack
			rep.CommandResults = cmdResults
		}

		reqCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
		resp, err := m.panel.ReportState(reqCtx, rep)
		cancel()
		if err != nil {
			m.mu.Lock()
			m.panelOffline = true
			m.needFullSync = true
			m.mu.Unlock()
			logx.Once("protection-report-err:"+err.Error(), "[protection] 上报防护状态失败，待网络恢复后同步：%v", err)
			return err
		}
		if resp.Stale {
			staleResp = resp
			break
		}
	}

	m.mu.Lock()
	m.panelOffline = false
	m.lastReportAt = m.clock.Now()
	if staleResp != nil {
		// 面板代次已推进，尽快拉取最新规则
		m.mu.Unlock()
		_ = m.SyncRules(ctx)
		return nil
	}
	m.needFullSync = false
	if ack != nil && m.state.PendingAck != nil && m.state.PendingAck.Generation == ack.Generation && m.state.PendingAck.Action == ack.Action {
		m.state.PendingAck = nil
	}
	for _, cr := range cmdResults {
		if existing, ok := m.state.HandledCommands[cr.ID]; ok {
			existing.Reported = true
			m.state.HandledCommands[cr.ID] = existing
		}
	}
	if len(events) > 0 && len(m.state.PendingEvents) >= len(events) {
		m.state.PendingEvents = m.state.PendingEvents[len(events):]
	}
	for _, id := range ids {
		if ist, ok := m.state.Instances[id]; ok {
			ist.Dirty = false
		}
	}
	_ = m.store.SaveState(m.state)
	m.mu.Unlock()
	return nil
}

func buildInstanceReport(ist *InstanceState, ruleVersion, seq int64) InstanceStateReport {
	var sampledAt *int64
	if ist.CPU.SampledAt > 0 || ist.Network.SampledAt > 0 {
		s := ist.CPU.SampledAt
		if ist.Network.SampledAt > s {
			s = ist.Network.SampledAt
		}
		sampledAt = int64Ptr(s)
	}
	return InstanceStateReport{
		InstanceID:  ist.InstanceID,
		VMID:        ist.VMID,
		Name:        ist.Name,
		RuleVersion: ruleVersion,
		Seq:         seq,
		SampledAt:   sampledAt,
		CPU:         buildResourceReport(&ist.CPU),
		Network:     buildResourceReport(&ist.Network),
	}
}

func buildResourceReport(rs *ResourceState) *ResourceStateReport {
	status := rs.Status
	if status == "" {
		status = StatusNormal
	}
	rep := &ResourceStateReport{
		Status:       status,
		UsagePercent: cloneFloatPtr(rs.UsagePercent),
		CurrentMbps:  cloneFloatPtr(rs.CurrentMbps),
		AppliedLimit: cloneIntPtr(rs.AppliedLimit),
		NormalLimit:  cloneIntPtr(rs.NormalLimit),
		Reason:       rs.Reason,
		LastError:    rs.LastError,
	}
	if rs.ObservingSince > 0 {
		rep.ObservingSince = int64Ptr(rs.ObservingSince)
	}
	if rs.TriggeredAt > 0 {
		rep.TriggeredAt = int64Ptr(rs.TriggeredAt)
	}
	if rs.Until > 0 {
		rep.Until = int64Ptr(rs.Until)
	}
	return rep
}

func backoffDuration(retries int) time.Duration {
	switch {
	case retries <= 1:
		return 15 * time.Second
	case retries == 2:
		return 30 * time.Second
	case retries == 3:
		return 60 * time.Second
	case retries == 4:
		return 120 * time.Second
	default:
		return 300 * time.Second
	}
}

func cloneRule(r *Rule) *Rule {
	if r == nil {
		return nil
	}
	cp := *r
	return &cp
}

func cloneIntPtr(p *int) *int {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneFloatPtr(p *float64) *float64 {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

// SnapshotState 返回当前内部状态副本（用于单元测试断言）。
func (m *Manager) SnapshotState() PersistentState {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.state == nil {
		return PersistentState{}
	}
	raw, _ := json.Marshal(m.state)
	var cp PersistentState
	_ = json.Unmarshal(raw, &cp)
	return cp
}

// SnapshotRules 返回当前规则副本（用于单元测试断言）。
func (m *Manager) SnapshotRules() *NodeRules {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.rules == nil {
		return nil
	}
	raw, _ := json.Marshal(m.rules)
	var cp NodeRules
	_ = json.Unmarshal(raw, &cp)
	return &cp
}

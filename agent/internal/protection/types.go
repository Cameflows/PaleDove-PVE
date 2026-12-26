// Package protection 在 Proxmox VE 宿主机本地自主执行 CPU、硬盘和网络滥用防护：
// 定时批量采集 PVE 原生监控指标或宿主机公网过滤计数、本地判断持续超限、通过 PVE 原生 API 执行限速与到期自动恢复、
// 本地持久化运行状态并在面板离线期间持续运行、面板重连后同步最终状态。
package protection

import (
	"context"
	"time"

	"github.com/paledove/agent/internal/traffic"
)

const (
	Capability        = "resource-protection-v1"
	DefaultStoreDir   = "/var/lib/paledove/protection"
	DefaultInterval   = 10 * time.Second
	MinInterval       = 5 * time.Second
	MaxInterval       = 5 * time.Minute
	MaxBatchInstances = 100
	MaxBatchEvents    = 80
)

// 资源防护状态常量
const (
	StatusNormal    = "NORMAL"
	StatusObserving = "OBSERVING"
	StatusLimited   = "LIMITED"
	StatusRestoring = "RESTORING"
	StatusError     = "ERROR"
)

// 节点执行模式（协议 wire mode）
const (
	ModePanel    = "panel"
	ModeTakeover = "takeover"
	ModeAgent    = "agent"
	ModeRelease  = "release"
)

// Hint 来自签名心跳回复的轻量规则版本提示
type Hint struct {
	Mode       string `json:"mode"`
	Generation int64  `json:"generation"`
	Version    int64  `json:"version"`
	Interval   int    `json:"interval"`
}

// Rule 单项资源防护规则（沿用面板现有字段语义）
type Rule struct {
	Enabled         bool `json:"enabled"`
	Threshold       int  `json:"threshold"`
	DurationMinutes int  `json:"durationMinutes"`
	Limit           int  `json:"limit"`
	RecoveryMinutes int  `json:"recoveryMinutes"`
}

func rulesEqual(a, b *Rule) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}

// Cap 生效中的临时限额（CPU 百分比、硬盘 MB/s 或网络 Mbps，until 为 UTC 毫秒时间戳）
type Cap struct {
	Limit int   `json:"limit"`
	Until int64 `json:"until"`
}

type InitialCaps struct {
	Disk    *Cap `json:"disk,omitempty"`
	CPU     *Cap `json:"cpu,omitempty"`
	Network *Cap `json:"network,omitempty"`
}

// InstanceRule 面板签名下发的单台实例完整基础配置与防护规则
type InstanceRule struct {
	InstanceID       int         `json:"instanceId"`
	Name             string      `json:"name"`
	VMID             int         `json:"vmid"`
	Type             string      `json:"type"` // "qemu" | "lxc"
	Status           string      `json:"status"`
	LastReinstallAt  int64       `json:"lastReinstallAt,omitempty"`
	Cores            int         `json:"cores"`
	CPUAllowance     *int        `json:"cpuAllowance"`
	DiskRead         int         `json:"diskRead"`
	DiskWrite        int         `json:"diskWrite"`
	Disk             *Rule       `json:"disk,omitempty"`
	BandwidthIn      int         `json:"bandwidthIn"`
	BandwidthOut     int         `json:"bandwidthOut"`
	TrafficThrottled bool        `json:"trafficThrottled"`
	ThrottleRate     int         `json:"throttleRate"`
	PublicNICs       []string    `json:"publicNics"`
	CPU              *Rule       `json:"cpu"`
	Network          *Rule       `json:"network"`
	InitialCaps      InitialCaps `json:"initialCaps"`
}

// Command 面板下发的签名操作指令（例如管理员手动解除临时限制）
type Command struct {
	ID         string `json:"id"`
	InstanceID int    `json:"instanceId"`
	VMID       *int   `json:"vmid,omitempty"`
	Name       string `json:"name"`
	Type       string `json:"type"`
	Kind       string `json:"kind"`   // "cpu" | "network" | "disk" | "all"
	Action     string `json:"action"` // "RELEASE"
	CreatedAt  int64  `json:"createdAt"`
}

// NodeRules GET /api/agent/nodes/protection 签名响应结构
type NodeRules struct {
	PanelID        string           `json:"panelId"`
	NodeID         int              `json:"nodeId"`
	PVENode        string           `json:"pveNode"`
	Mode           string           `json:"mode"`
	Generation     int64            `json:"generation"`
	Version        int64            `json:"version"`
	LastSeq        int64            `json:"lastSeq,omitempty"`
	DiskManaged    bool             `json:"diskManaged"`
	Interval       int              `json:"interval"`
	TrafficSource  string           `json:"trafficSource"`
	TrafficTargets *traffic.Targets `json:"trafficTargets,omitempty"`
	Instances      []InstanceRule   `json:"instances"`
	Commands       []Command        `json:"commands"`
}

// PendingIntent 写入 PVE 前持久化的待执行意图，用于处理写入 PVE 成功但 Agent 随后崩溃的对账恢复
type PendingIntent struct {
	Action         string   `json:"action"` // "APPLY" | "RESTORE" | "RELEASE"
	TargetCPULimit *float64 `json:"targetCpuLimit,omitempty"`
	TargetNetRate  *float64 `json:"targetNetRate,omitempty"`
	AppliedLimit   *int     `json:"appliedLimit,omitempty"`
	Until          int64    `json:"until,omitempty"`
	TriggeredAt    int64    `json:"triggeredAt,omitempty"`
	CommandID      string   `json:"commandId,omitempty"`
	Reason         string   `json:"reason,omitempty"`
	CreatedAt      int64    `json:"createdAt"`
}

// ResourceState 单台实例的单项资源运行状态
type ResourceState struct {
	DiskRates      *[2]float64    `json:"diskRates,omitempty"`
	Status         string         `json:"status"`
	UsagePercent   *float64       `json:"usagePercent,omitempty"`
	CurrentMbps    *float64       `json:"currentMbps,omitempty"`
	ObservingSince int64          `json:"observingSince,omitempty"`
	TriggeredAt    int64          `json:"triggeredAt,omitempty"`
	Until          int64          `json:"until,omitempty"`
	AppliedLimit   *int           `json:"appliedLimit,omitempty"`
	EffectiveLimit *float64       `json:"effectiveLimit,omitempty"` // PVE 已确认的 CPU 核数或单卡 Mbps
	NormalLimit    *int           `json:"normalLimit,omitempty"`
	Reason         string         `json:"reason,omitempty"`
	LastError      string         `json:"lastError,omitempty"`
	SampledAt      int64          `json:"sampledAt,omitempty"`
	NextRetryAt    int64          `json:"nextRetryAt,omitempty"`
	RetryCount     int            `json:"retryCount,omitempty"`
	PendingIntent  *PendingIntent `json:"pendingIntent,omitempty"`

	// 运行期单调时钟起点（不持久化，重启后重新建立观察计时）
	obsMono        time.Duration
	lastSampleMono time.Duration
	lastUptime     int64
	lastCPUUptime  int64
	lastCPUUpdate  time.Duration
}

// InstanceState 单台实例持久化与运行状态
type InstanceState struct {
	InstanceID      int           `json:"instanceId"`
	VMID            int           `json:"vmid"`
	Name            string        `json:"name"`
	Type            string        `json:"type"`
	LastRuleVersion int64         `json:"lastRuleVersion"`
	LastReinstallAt int64         `json:"lastReinstallAt,omitempty"`
	LastCPURule     *Rule         `json:"lastCpuRule,omitempty"`
	LastNetRule     *Rule         `json:"lastNetRule,omitempty"`
	DiskManaged     bool          `json:"diskManaged,omitempty"`
	Disk            ResourceState `json:"disk"`
	diskBaseline    diskBaseline
	CPU             ResourceState `json:"cpu"`
	Network         ResourceState `json:"network"`
	Dirty           bool          `json:"dirty,omitempty"`

	// 仅运行期使用的网络基线（重启后自动重建）
	netBaseline NetBaseline
}

// NetBaseline 网络采样上一次基线（纯内存，使用单调时钟）
type NetBaseline struct {
	perNIC    nicCounters
	Valid     bool
	Mono      time.Duration
	Uptime    int64
	Rx        uint64
	Tx        uint64
	Gen       string
	NICSetKey string
}

// PendingEvent 待上报事件（含幂等键 eventKey，防重复入库）
type PendingEvent struct {
	EventKey     string   `json:"eventKey"`
	InstanceID   *int     `json:"instanceId,omitempty"`
	VMID         *int     `json:"vmid,omitempty"`
	Name         string   `json:"name,omitempty"`
	Kind         string   `json:"kind"`   // "cpu" | "network" | "disk" | "handover"
	Action       string   `json:"action"` // "TRIGGERED" | "RECOVERED" | "RELEASED" | "ERROR" | "HANDOVER"
	LimitValue   *int     `json:"limitValue,omitempty"`
	UsagePercent *float64 `json:"usagePercent,omitempty"`
	Reason       string   `json:"reason,omitempty"`
	Error        string   `json:"error,omitempty"`
	OccurredAt   int64    `json:"occurredAt"`
}

// CommandResult 手动解除等指令的执行回执
type CommandResult struct {
	ID          string `json:"id"`
	InstanceID  int    `json:"instanceId"`
	Status      string `json:"status"` // "SUCCEEDED" | "FAILED"
	Error       string `json:"error,omitempty"`
	CompletedAt int64  `json:"completedAt"`
	Reported    bool   `json:"reported,omitempty"`
}

// HandoverAck 执行权交接确认
type HandoverAck struct {
	Action      string `json:"action"` // "TAKEOVER" | "RELEASE"
	Generation  int64  `json:"generation"`
	RuleVersion int64  `json:"ruleVersion"`
}

// PersistentState 持久化到 /var/lib/paledove/protection/state.json 的完整本地状态（严禁保存密钥/令牌）
type PersistentState struct {
	PanelID         string                   `json:"panelId"`
	PanelURL        string                   `json:"panelUrl"`
	NodeID          int                      `json:"nodeId"`
	Mode            string                   `json:"mode"`
	Generation      int64                    `json:"generation"`
	RuleVersion     int64                    `json:"ruleVersion,omitempty"`
	Seq             int64                    `json:"seq"`
	PendingAck      *HandoverAck             `json:"pendingAck,omitempty"`
	HandledCommands map[string]CommandResult `json:"handledCommands,omitempty"`
	Instances       map[int]*InstanceState   `json:"instances,omitempty"`
	PendingEvents   []PendingEvent           `json:"pendingEvents,omitempty"`
	UpdatedAt       int64                    `json:"updatedAt"`
}

// 上报到面板 POST /api/agent/nodes/protection-state 的数据结构
type ResourceStateReport struct {
	DiskRates      *[2]float64 `json:"diskRates,omitempty"`
	Status         string      `json:"status"`
	EffectiveLimit *float64    `json:"effectiveLimit,omitempty"`
	SampledAt      *int64      `json:"sampledAt"`
	UsagePercent   *float64    `json:"usagePercent,omitempty"`
	CurrentMbps    *float64    `json:"currentMbps,omitempty"`
	ObservingSince *int64      `json:"observingSince,omitempty"`
	TriggeredAt    *int64      `json:"triggeredAt,omitempty"`
	Until          *int64      `json:"until,omitempty"`
	AppliedLimit   *int        `json:"appliedLimit,omitempty"`
	NormalLimit    *int        `json:"normalLimit,omitempty"`
	Reason         string      `json:"reason,omitempty"`
	LastError      string      `json:"lastError,omitempty"`
}

type InstanceStateReport struct {
	Disk        *ResourceStateReport `json:"disk,omitempty"`
	InstanceID  int                  `json:"instanceId"`
	VMID        int                  `json:"vmid"`
	Name        string               `json:"name"`
	RuleVersion int64                `json:"ruleVersion"`
	Seq         int64                `json:"seq"`
	SampledAt   *int64               `json:"sampledAt,omitempty"`
	CPU         *ResourceStateReport `json:"cpu,omitempty"`
	Network     *ResourceStateReport `json:"network,omitempty"`
}

type StateReport struct {
	Generation     int64                 `json:"generation"`
	RuleVersion    int64                 `json:"ruleVersion"`
	Seq            int64                 `json:"seq"`
	ReportedAt     int64                 `json:"reportedAt"`
	NodeError      string                `json:"nodeError,omitempty"`
	HandoverAck    *HandoverAck          `json:"handoverAck,omitempty"`
	CommandResults []CommandResult       `json:"commandResults,omitempty"`
	Instances      []InstanceStateReport `json:"instances,omitempty"`
	Events         []PendingEvent        `json:"events,omitempty"`
}

type StateReportResponse struct {
	Accepted          bool   `json:"accepted"`
	Stale             bool   `json:"stale"`
	Generation        int64  `json:"generation"`
	Version           int64  `json:"version"`
	Mode              string `json:"mode"`
	HandoverCompleted string `json:"handoverCompleted,omitempty"`
}

// GuestKey 标识宿主机上的一个 PVE 实例
type GuestKey struct {
	Type string
	VMID int
}

// GuestSample 单个采样周期内采集到的实例指标
type GuestSample struct {
	DiskBytes [2]uint64
	DiskValid bool
	perNIC    nicCounters
	VMID      int
	Type      string
	Running   bool
	CPURatio  float64
	CPUValid  bool
	CPUUptime int64
	CPUs      float64
	Uptime    int64
	NetRx     uint64
	NetTx     uint64
	NetValid  bool
	NetGen    string
	NICSetKey string
}

// 保留两张公网网卡各自的收发计数，避免另一张卡的增量掩盖计数器重置。
type nicCounters [2][2]uint64

func (n *nicCounters) set(dev string, rx, tx uint64) {
	index := 0
	if dev == "net1" {
		index = 1
	}
	n[index] = [2]uint64{rx, tx}
}

// GuestConfigSnapshot 单台实例的 PVE 配置快照（写入前校验归属、锁定与 digest）
type GuestConfigSnapshot struct {
	Digest      string
	Description string
	Template    bool
	Lock        string
	CPULimit    float64
	HasCPULimit bool
	Raw         map[string]string
}

// ApplyRequest 合并后的单台实例 PVE 限额变更请求
type ApplyRequest struct {
	DiskLimits       *[2]int
	PVENode          string
	GuestType        string
	VMID             int
	InstanceID       int
	InstanceName     string
	SetCPULimit      *float64
	UpdateNetwork    bool
	PublicNICs       []string
	TargetNetRateMBS *float64
}

// EvalDecision 状态机评估结果
type EvalDecision struct {
	NeedApply    bool
	NeedRestore  bool
	TargetLimit  *int
	TargetUntil  int64
	Reason       string
	StateChanged bool
}

// Clock 可注入时间源（支持绝对时间与单调时钟）
type Clock interface {
	Now() time.Time
	Mono() time.Duration
}

type realClock struct {
	start time.Time
}

func NewRealClock() Clock {
	return &realClock{start: time.Now()}
}

func (c *realClock) Now() time.Time      { return time.Now() }
func (c *realClock) Mono() time.Duration { return time.Since(c.start) }

// Collector 指标采集抽象
type Collector interface {
	Collect(ctx context.Context, rules *NodeRules) (map[GuestKey]GuestSample, error)
}

// Executor PVE 原生配置读取与执行抽象
type Executor interface {
	ReadConfig(ctx context.Context, pveNode, guestType string, vmid int) (GuestConfigSnapshot, error)
	Apply(ctx context.Context, req ApplyRequest) error
}

// Store 本地持久化存储抽象
type Store interface {
	LoadRules() (*NodeRules, error)
	SaveRules(rules *NodeRules) error
	LoadState() (*PersistentState, error)
	SaveState(state *PersistentState) error
}

// PanelAPI 与面板通信的签名接口抽象
type PanelAPI interface {
	Signed() bool
	NodeID() int
	PanelURL() string
	FetchRules(ctx context.Context) (*NodeRules, error)
	ReportState(ctx context.Context, report StateReport) (*StateReportResponse, error)
}

func intPtr(v int) *int             { return &v }
func int64Ptr(v int64) *int64       { return &v }
func float64Ptr(v float64) *float64 { return &v }

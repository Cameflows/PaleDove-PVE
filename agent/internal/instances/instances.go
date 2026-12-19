package instances

// 实例资源上报：面板在回复里告知正在查看的实例（实例管理页面打开期间），Agent 每隔几秒通过本机
// Proxmox VE（pvesh）读取这些实例的实时状态（CPU、内存、磁盘、网络计数等）并上报；面板据此显示
// 「Agent 上报」的实时数据，不再从面板直接轮询 PVE API。没有实例被查看时不读取、不上报。

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"regexp"
	"strings"
	"sync"
	"time"

	"github.com/paledove/agent/internal/logx"
	"github.com/paledove/agent/internal/panel"
	"github.com/paledove/agent/internal/pve"
)

const (
	// 面板没有续期时，查看列表在这段时间后失效（页面关闭后自动停止上报）
	instanceWatchTTL = 30 * time.Second
	// 单次最多上报的实例数
	maxWatchedInstances     = 20
	minInstanceInterval     = 2 * time.Second
	maxInstanceInterval     = 30 * time.Second
	defaultInstanceInterval = 3 * time.Second
)

// 实例名称只允许安全字符
var instanceNameRe = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$`)

// Target 为面板下发的待采集 PVE 实例目标
type Target struct {
	Name string `json:"name"`
	VMID int    `json:"vmid"`
	Type string `json:"type"` // "lxc" | "qemu"
}

// Watch 为面板下发的查看列表：实例目标与上报间隔（秒）
type Watch struct {
	Names    []string `json:"names"`
	Targets  []Target `json:"targets"`
	Interval int      `json:"interval"`
}

// instanceStateReport 为一个实例的上报
type instanceStateReport struct {
	Name  string          `json:"name"`
	State json.RawMessage `json:"state,omitempty"`
	Error string          `json:"error,omitempty"`
}

type Reporter struct {
	pve      *pve.Client
	mu       sync.Mutex
	targets  []Target
	interval time.Duration
	until    time.Time
	running  bool
}

func New() *Reporter {
	return &Reporter{pve: pve.New(), interval: defaultInstanceInterval}
}

// setWatch 更新查看列表（过滤非法名称与无效 VMID、限制数量与间隔），返回是否有需要上报的实例
func (r *Reporter) setWatch(w *Watch) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	if w == nil {
		return len(r.targets) > 0 && time.Now().Before(r.until)
	}
	targets := make([]Target, 0, len(w.Targets))
	seen := map[string]bool{}
	for _, t := range w.Targets {
		if instanceNameRe.MatchString(t.Name) && t.VMID >= 100 && (t.Type == "lxc" || t.Type == "qemu") && !seen[t.Name] && len(targets) < maxWatchedInstances {
			seen[t.Name] = true
			targets = append(targets, t)
		}
	}
	r.targets = targets
	interval := time.Duration(w.Interval) * time.Second
	if interval < minInstanceInterval || interval > maxInstanceInterval {
		interval = defaultInstanceInterval
	}
	r.interval = interval
	r.until = time.Now().Add(instanceWatchTTL)
	return len(targets) > 0
}

// MaybeStart 收到面板的查看列表后调用：有需要上报的实例且上报循环未运行时启动
func (r *Reporter) MaybeStart(ctx context.Context, c *panel.Client, w *Watch) {
	if !r.setWatch(w) {
		return
	}
	r.mu.Lock()
	if r.running {
		r.mu.Unlock()
		return
	}
	r.running = true
	r.mu.Unlock()
	go r.loop(ctx, c)
}

func (r *Reporter) loop(ctx context.Context, c *panel.Client) {
	failures := 0
	for {
		r.mu.Lock()
		targets := append([]Target(nil), r.targets...)
		interval := r.interval
		expired := len(targets) == 0 || time.Now().After(r.until)
		if expired {
			r.running = false
			r.mu.Unlock()
			return
		}
		r.mu.Unlock()

		next, err := r.push(ctx, c, targets)
		if err != nil {
			failures++
			if failures == 1 || failures%30 == 0 {
				logx.Once("instances:"+err.Error(), "实例资源上报失败：%v", err)
			}
		} else {
			failures = 0
			// 面板在回复里续期查看列表（列表为空时随后停止）
			r.setWatch(next)
		}
		select {
		case <-ctx.Done():
			r.mu.Lock()
			r.running = false
			r.mu.Unlock()
			return
		case <-time.After(interval):
		}
	}
}

// collect 读取各实例的实时状态
func (r *Reporter) collect(ctx context.Context, targets []Target) []instanceStateReport {
	out := make([]instanceStateReport, 0, len(targets))
	for _, t := range targets {
		c, cancel := context.WithTimeout(ctx, 5*time.Second)
		state, err := r.pve.GuestState(c, "", t.Type, t.VMID)
		cancel()
		if err != nil {
			out = append(out, instanceStateReport{Name: t.Name, Error: logx.Truncate(err.Error(), 300)})
			continue
		}
		out = append(out, instanceStateReport{Name: t.Name, State: state})
	}
	return out
}

// push 上报一次，返回面板续期后的查看列表（回复签名无效时不采用）
func (r *Reporter) push(ctx context.Context, c *panel.Client, targets []Target) (*Watch, error) {
	body, err := json.Marshal(map[string]any{"states": r.collect(ctx, targets)})
	if err != nil {
		return nil, err
	}
	res, err := c.Request(ctx, http.MethodPost, "/api/agent/nodes/instance-states", body)
	if err != nil {
		return nil, err
	}
	if res.Status != http.StatusOK {
		return nil, fmt.Errorf("面板返回 %d：%s", res.Status, strings.TrimSpace(string(res.Body)))
	}
	if !c.Trusted(res) {
		return nil, fmt.Errorf("回复签名无效")
	}
	var reply struct {
		Watch *Watch `json:"watch"`
	}
	if err := json.Unmarshal(res.Body, &reply); err != nil {
		return nil, err
	}
	if reply.Watch == nil {
		// 面板不再需要：清空列表，循环随后停止
		return &Watch{}, nil
	}
	return reply.Watch, nil
}

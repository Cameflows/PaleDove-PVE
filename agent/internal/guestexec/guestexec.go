// Package guestexec 为 Proxmox VE 宿主机执行已签名的面板任务：
//   - LXC 容器：校验 /etc/pve/local/lxc/<vmid>.conf 中的 paledove-id 后，通过 pct exec 执行；
//   - KVM 虚拟机（QEMU Guest Agent 离线回退）：校验 /etc/pve/local/qemu-server/<vmid>.conf 后，通过 SSH 执行。
package guestexec

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/paledove/agent/internal/panel"
	"github.com/paledove/agent/internal/pve"
)

type Job struct {
	RequestID  string            `json:"requestId"`
	ID         int               `json:"id"`
	Name       string            `json:"name"`
	VMID       int               `json:"vmid"`
	GuestType  string            `json:"guestType"` // "lxc" | "qemu"
	PveNode    string            `json:"pveNode"`
	Host       string            `json:"host"`
	Password   string            `json:"password"`
	TrustEpoch string            `json:"trustEpoch"`
	Command    []string          `json:"command"`
	Env        map[string]string `json:"env"`
	Timeout    int               `json:"timeout"`
	Deadline   int64             `json:"deadline"`
}

type Result struct {
	RequestID string `json:"requestId"`
	ExitCode  int    `json:"exitCode"`
	Stdout    string `json:"stdout"`
	Stderr    string `json:"stderr"`
	Error     bool   `json:"error,omitempty"`
}

type cached struct {
	result Result
	at     time.Time
}

type Runner struct {
	mu      sync.Mutex
	running bool
	results map[string]cached
	pve     *pve.Client
}

func New() *Runner { return &Runner{results: map[string]cached{}, pve: pve.New()} }

var envName = regexp.MustCompile(`^[a-zA-Z_][a-zA-Z0-9_]*$`)
var instanceName = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9._-]{0,62}$`)

func quote(s string) string { return "'" + strings.ReplaceAll(s, "'", "'\"'\"'") + "'" }

// Script 不把环境变量、命令内容或密码放进宿主机的进程参数。
func Script(job Job) (string, error) {
	if len(job.Command) == 0 || len(job.Command) > 256 {
		return "", fmt.Errorf("invalid command")
	}
	var b strings.Builder
	for name, value := range job.Env {
		if !envName.MatchString(name) || strings.ContainsRune(value, 0) {
			return "", fmt.Errorf("invalid environment")
		}
		fmt.Fprintf(&b, "export %s=%s\n", name, quote(value))
	}
	b.WriteString("exec")
	for _, arg := range job.Command {
		if strings.ContainsRune(arg, 0) {
			return "", fmt.Errorf("invalid argument")
		}
		b.WriteByte(' ')
		b.WriteString(quote(arg))
	}
	b.WriteByte('\n')
	return b.String(), nil
}

type limitedBuffer struct{ bytes.Buffer }

func (b *limitedBuffer) Write(p []byte) (int, error) {
	n := len(p)
	left := 16384 - b.Len()
	if left > 0 {
		if len(p) > left {
			p = p[:left]
		}
		b.Buffer.Write(p)
	}
	return n, nil
}

func executeWith(ctx context.Context, client *pve.Client, job Job) Result {
	result := Result{RequestID: job.RequestID, ExitCode: -1, Error: true}
	if job.VMID < 100 || !instanceName.MatchString(job.Name) || job.ID <= 0 || (job.GuestType != "lxc" && job.GuestType != "qemu") || job.Timeout < 1 || job.Timeout > 60 || job.Deadline <= time.Now().UnixMilli() {
		return result
	}
	if job.GuestType == "qemu" && (net.ParseIP(job.Host) == nil || job.Password == "") {
		return result
	}
	script, err := Script(job)
	if err != nil {
		return result
	}
	ctx, cancel := context.WithTimeout(ctx, time.Duration(job.Timeout)*time.Second)
	defer cancel()
	ctx, deadlineCancel := context.WithDeadline(ctx, time.UnixMilli(job.Deadline))
	defer deadlineCancel()

	cfg, err := client.GuestConfig(job.GuestType, job.VMID)
	if err != nil || pve.PanelID(cfg) != job.ID {
		return result
	}

	var cmd *exec.Cmd
	var cleanup func()
	if job.GuestType == "lxc" {
		cmd = exec.CommandContext(ctx, "pct", "exec", strconv.Itoa(job.VMID), "--", "sh", "-s")
		cmd.Stdin = strings.NewReader(script)
	} else {
		dir, err := os.MkdirTemp("", "paledove-ssh-")
		if err != nil {
			return result
		}
		cleanup = func() { _ = os.RemoveAll(dir) }
		passwordPath := filepath.Join(dir, "password")
		askpass := filepath.Join(dir, "askpass")
		if os.WriteFile(passwordPath, []byte(job.Password), 0600) != nil || os.WriteFile(askpass, []byte("#!/bin/sh\nexec cat -- \"$PD_PASSWORD_FILE\"\n"), 0700) != nil {
			cleanup()
			return result
		}
		knownDir := "/var/lib/paledove/guest-known-hosts"
		if os.MkdirAll(knownDir, 0700) != nil {
			cleanup()
			return result
		}
		alias := fmt.Sprintf("paledove-%x", sha256.Sum256([]byte(fmt.Sprintf("%s:%d:%s", job.PveNode, job.VMID, job.TrustEpoch))))
		cmd = exec.CommandContext(ctx, "ssh", "-F", "/dev/null", "-o", "ConnectTimeout=10", "-o", "ConnectionAttempts=1", "-o", "NumberOfPasswordPrompts=1", "-o", "PreferredAuthentications=password,keyboard-interactive", "-o", "PubkeyAuthentication=no", "-o", "StrictHostKeyChecking=accept-new", "-o", "UserKnownHostsFile="+filepath.Join(knownDir, alias), "-o", "HostKeyAlias="+alias, "-o", "LogLevel=ERROR", "root@"+job.Host, "sh -s")
		cmd.Env = append(os.Environ(), "SSH_ASKPASS="+askpass, "SSH_ASKPASS_REQUIRE=force", "DISPLAY=paledove:0", "PD_PASSWORD_FILE="+passwordPath)
		cmd.Stdin = strings.NewReader(script)
	}
	if cleanup != nil {
		defer cleanup()
	}

	var stdout, stderr limitedBuffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err = cmd.Run()
	if ctx.Err() != nil {
		return result
	}
	result.ExitCode = 0
	if err != nil {
		if e, ok := err.(*exec.ExitError); ok && e.ExitCode() >= 0 && e.ExitCode() < 255 {
			result.ExitCode = e.ExitCode()
		} else {
			return result
		}
	}
	result.Error = false
	result.Stdout = stdout.String()
	result.Stderr = stderr.String()
	return result
}

func execute(ctx context.Context, job Job) Result {
	return executeWith(ctx, pve.New(), job)
}

// 已执行结果保留十分钟；回传失败时重传结果，避免密码等命令重复执行。
func (r *Runner) MaybeRun(ctx context.Context, c *panel.Client, jobs []Job) {
	r.mu.Lock()
	if r.running {
		r.mu.Unlock()
		return
	}
	r.running = true
	r.mu.Unlock()
	go func() {
		defer func() { r.mu.Lock(); r.running = false; r.mu.Unlock() }()
		for _, job := range jobs {
			if job.Deadline <= time.Now().UnixMilli() {
				continue
			}
			for id, old := range r.results {
				if time.Since(old.at) > 10*time.Minute {
					delete(r.results, id)
				}
			}
			old, ok := r.results[job.RequestID]
			if !ok {
				old = cached{executeWith(ctx, r.pve, job), time.Now()}
				r.results[job.RequestID] = old
			}
			body, _ := json.Marshal(old.result)
			// 连接失败时下次心跳继续回传缓存结果，不重跑命令。
			_, _ = c.Request(ctx, http.MethodPost, "/api/agent/nodes/guest-result", body)
		}
	}()
}

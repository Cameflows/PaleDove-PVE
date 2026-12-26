package protection

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/paledove/agent/internal/pve"
)

func TestExecutorIdentityCheckDigestRetryUPIDAndNoOp(t *testing.T) {
	pveClient := pve.New()
	cfg := map[string]any{
		"digest":      "d1",
		"description": "paledove-id: 42\npaledove-name: pd-vm42\nhostname: app",
		"cores":       4,
		"cpuunits":    100,
		"cpulimit":    2.0,
		"memory":      2048,
		"net0":        "virtio=AA:BB:CC:DD:EE:01,bridge=vmbr0,firewall=1,tag=100,rate=12.5",
		"net1":        "virtio=AA:BB:CC:DD:EE:02,bridge=vmbr1,rate=12.5",
		"net2":        "virtio=AA:BB:CC:DD:EE:03,bridge=vmbr1001,rate=25",
	}
	setCalls := 0
	digestConflictOnce := true
	taskPolls := 0

	pveClient.RunSeparate = func(_ context.Context, _ string, args ...string) ([]byte, string, error) {
		if len(args) < 2 {
			return nil, "bad args", errors.New("bad args")
		}
		if args[0] == "get" && args[1] == "/nodes/pve/qemu/101/config" {
			b, _ := json.Marshal(cfg)
			return b, "", nil
		}
		if args[0] == "get" && args[1] == "/nodes/pve/tasks/UPID:pve:1/status" {
			taskPolls++
			if taskPolls == 1 {
				return []byte(`{"status":"running"}`), "", nil
			}
			return []byte(`{"status":"stopped","exitstatus":"OK"}`), "", nil
		}
		if args[0] == "set" && args[1] == "/nodes/pve/qemu/101/config" {
			setCalls++
			// 第一次模拟 digest 冲突并更新配置 digest，验证自动重读重试
			if digestConflictOnce {
				digestConflictOnce = false
				cfg["digest"] = "d2"
				return nil, "400 detected modified configuration - digest mismatch", errors.New("exit status 255")
			}
			// 验证仅传了 cpulimit、net0、net1 与最新 digest，未传 net2/cores/cpuunits/memory
			joined := strings.Join(args, " ")
			if !strings.Contains(joined, "--digest d2") {
				t.Fatalf("expected updated digest d2, got args: %v", args)
			}
			for _, forbidden := range []string{"--net2", "--cores", "--cpuunits", "--memory"} {
				if strings.Contains(joined, forbidden) {
					t.Fatalf("must not touch %s, got args: %v", forbidden, args)
				}
			}
			// 应用变更到模拟配置
			for i := 2; i < len(args)-1; i++ {
				switch args[i] {
				case "--cpulimit":
					cfg["cpulimit"] = args[i+1]
				case "--net0":
					cfg["net0"] = args[i+1]
				case "--net1":
					cfg["net1"] = args[i+1]
				}
			}
			return []byte(`"UPID:pve:1"`), "", nil
		}
		return nil, "unexpected", errors.New("unexpected")
	}

	exec := NewPVEExecutor(pveClient)
	exec.localNode = "pve"
	exec.taskPollInterval = 5 * time.Millisecond

	// 合并一次提交 CPU=0.8 与 网络 rate=1.25
	req := ApplyRequest{
		PVENode:          "pve",
		GuestType:        "qemu",
		VMID:             101,
		InstanceID:       42,
		InstanceName:     "pd-vm42",
		SetCPULimit:      float64Ptr(0.8),
		UpdateNetwork:    true,
		PublicNICs:       []string{"net0", "net1", "net2"}, // 即便误传 net2 也必须被过滤
		TargetNetRateMBS: float64Ptr(1.25),
	}
	if err := exec.Apply(context.Background(), req); err != nil {
		t.Fatalf("Apply failed: %v", err)
	}
	if setCalls != 2 || taskPolls != 2 {
		t.Fatalf("expected 1 digest retry (2 set calls) and 2 task polls, got set=%d polls=%d", setCalls, taskPolls)
	}
	if cfg["cpulimit"] != "0.8" {
		t.Fatalf("expected cpulimit=0.8, got %v", cfg["cpulimit"])
	}
	if cfg["net0"] != "virtio=AA:BB:CC:DD:EE:01,bridge=vmbr0,firewall=1,tag=100,rate=1.25" {
		t.Fatalf("net0 corrupted: %v", cfg["net0"])
	}
	if cfg["net2"] != "virtio=AA:BB:CC:DD:EE:03,bridge=vmbr1001,rate=25" {
		t.Fatalf("VPC net2 must never be modified: %v", cfg["net2"])
	}

	// 再次提交完全相同的参数必须被去重（不调用 pvesh set）
	prevCalls := setCalls
	if err := exec.Apply(context.Background(), req); err != nil {
		t.Fatalf("no-op Apply failed: %v", err)
	}
	if setCalls != prevCalls {
		t.Fatalf("expected no-op write to be skipped")
	}

	// VMID 被其他实例复用时禁止修改
	cfg["description"] = "paledove-id: 999\npaledove-name: other-vm"
	if err := exec.Apply(context.Background(), ApplyRequest{
		PVENode:      "pve",
		GuestType:    "qemu",
		VMID:         101,
		InstanceID:   42,
		InstanceName: "pd-vm42",
		SetCPULimit:  float64Ptr(0),
	}); !errors.Is(err, ErrOwnershipMismatch) {
		t.Fatalf("expected ErrOwnershipMismatch on reused VMID, got %v", err)
	}
	if setCalls != prevCalls {
		t.Fatalf("reused VMID must never trigger pvesh set")
	}

	// 模板与锁定实例禁止修改
	cfg["description"] = "paledove-id: 42\npaledove-name: pd-vm42"
	cfg["lock"] = "migrate"
	if err := exec.Apply(context.Background(), ApplyRequest{
		PVENode: "pve", GuestType: "qemu", VMID: 101, InstanceID: 42, InstanceName: "pd-vm42", SetCPULimit: float64Ptr(0),
	}); !errors.Is(err, ErrInstanceLocked) {
		t.Fatalf("expected ErrInstanceLocked, got %v", err)
	}
	delete(cfg, "lock")
	delete(cfg, "digest")
	if err := exec.Apply(context.Background(), ApplyRequest{
		PVENode: "pve", GuestType: "qemu", VMID: 101, InstanceID: 42, InstanceName: "pd-vm42", SetCPULimit: float64Ptr(0),
	}); err == nil || setCalls != prevCalls {
		t.Fatal("missing digest must block writes")
	}
	if _, err := exec.ReadConfig(context.Background(), "other", "qemu", 101); !errors.Is(err, ErrOwnershipMismatch) {
		t.Fatalf("remote node must be rejected before pvesh: %v", err)
	}
	cfg["template"] = 1
	if err := exec.Apply(context.Background(), ApplyRequest{
		PVENode: "pve", GuestType: "qemu", VMID: 101, InstanceID: 42, InstanceName: "pd-vm42", SetCPULimit: float64Ptr(0),
	}); !errors.Is(err, ErrTemplateGuest) {
		t.Fatalf("expected ErrTemplateGuest, got %v", err)
	}
}

func TestExecutorLXCAndFailedUPID(t *testing.T) {
	pveClient := pve.New()
	pveClient.RunSeparate = func(_ context.Context, _ string, args ...string) ([]byte, string, error) {
		switch {
		case args[0] == "get" && args[1] == "/nodes/pve/lxc/202/config":
			return []byte(`{"digest":"lx1","description":"paledove-id%3A%2088%0Apaledove-name%3A%20pd-ct88","cpulimit":2,"net0":"name=eth0,bridge=vmbr0,ip=10.0.0.2/24,rate=12.5"}`), "", nil
		case args[0] == "set" && args[1] == "/nodes/pve/lxc/202/config":
			return []byte(`"UPID:pve:fail"`), "", nil
		case args[0] == "get" && args[1] == "/nodes/pve/tasks/UPID:pve:fail/status":
			return []byte(`{"status":"stopped","exitstatus":"TASK ERROR: disk full"}`), "", nil
		}
		return nil, "unexpected", errors.New("unexpected")
	}
	exec := NewPVEExecutor(pveClient)
	exec.localNode = "pve"
	exec.taskPollInterval = 5 * time.Millisecond
	err := exec.Apply(context.Background(), ApplyRequest{
		PVENode: "pve", GuestType: "lxc", VMID: 202, InstanceID: 88, InstanceName: "pd-ct88",
		SetCPULimit: float64Ptr(0.5),
	})
	if err == nil || !strings.Contains(err.Error(), "TASK ERROR") {
		t.Fatalf("expected failed UPID to return error, got %v", err)
	}
}

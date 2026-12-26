package protection

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/paledove/agent/internal/pve"
)

// 模拟宿主机 CLI 的完整数据流。一次性进程的 cpu 始终为零，
// 只有 pvestatd 采样随时间变化。最后同时中断面板与监控接口。
func TestPVEFlowMergedLimitsAndOfflineRecovery(t *testing.T) {
	ctx := context.Background()
	clk := newFakeClock()
	client := pve.New()
	node := client.LocalNode()
	const originalNIC = "virtio=AA:BB:CC:DD:EE:FF,bridge=vmbr0,tag=42,rate=12.5"
	const root = "local:vm-101-disk-0,cache=none,iops_rd=250,size=20G"
	const data = "zfs:vm-101-disk-1,discard=on,backup=0"
	const base = ",mbps_rd=50,mbps_wr=20"
	const limit = ",mbps_rd=5,mbps_wr=5"
	cfg := map[string]string{
		"scsi0": root + base, "scsi1": data + base, "scsi2": "none,media=cdrom",
		"description": "paledove-id: 10\npaledove-name: guest",
		"cpulimit":    "2", "cpuunits": "90", "net0": originalNIC,
		"net2": "virtio=AA:BB:CC:DD:EE:02,bridge=vpc", "digest": "d1",
	}
	tick, writes, clusterReads := 0, 0, 0
	metricsDown := false
	client.RunSeparate = func(_ context.Context, name string, args ...string) ([]byte, string, error) {
		if name != "pvesh" || len(args) < 2 {
			t.Fatalf("unexpected invocation %s %v", name, args)
		}
		path := "/nodes/" + node + "/qemu"
		if args[1] == path+"/101/config" {
			if args[0] == "get" {
				raw, err := json.Marshal(cfg)
				return raw, "", err
			}
			if args[0] != "set" {
				t.Fatalf("unexpected config command %v", args)
			}
			seen := map[string]string{}
			for i := 2; i < len(args); i += 2 {
				key := strings.TrimPrefix(args[i], "--")
				switch key {
				case "cpulimit", "net0", "scsi0", "scsi1", "digest", "output-format":
					seen[key] = args[i+1]
				default:
					t.Fatalf("unexpected PVE write to %s", key)
				}
			}
			if seen["digest"] != cfg["digest"] || seen["net0"] == "" || seen["cpulimit"] == "" || seen["scsi0"] == "" || seen["scsi1"] == "" {
				t.Fatalf("expected one digest-protected update for all resources: %v", args)
			}
			writes++
			cfg["scsi0"], cfg["scsi1"] = seen["scsi0"], seen["scsi1"]
			cfg["cpulimit"], cfg["net0"], cfg["digest"] = seen["cpulimit"], seen["net0"], fmt.Sprintf("d%d", writes+1)
			return []byte("null"), "", nil
		}
		if metricsDown {
			return nil, "metrics unavailable", errors.New("offline")
		}
		uptime := 100 + tick*10
		switch args[1] {
		case "/cluster/resources":
			clusterReads++
			ratio := 0.0
			if tick >= 2 {
				ratio = 0.46
			}
			return []byte(fmt.Sprintf(`[{"node":%q,"type":"qemu","vmid":101,"status":"running","uptime":%d,"cpu":%v,"maxcpu":4}]`, node, uptime, ratio)), "", nil
		case path:
			// 首个速率区间只有 net2 大流量，公网 net0 从第二个区间才开始跑满。
			return []byte(fmt.Sprintf(`[{"vmid":101,"status":"running","uptime":%d,"cpu":0,"diskread":0,"diskwrite":%d,"nics":{
				"tap101i0":{"netin":%d,"netout":0},"tap101i2":{"netin":%d,"netout":0}}}]`,
				uptime, int64(max(0, tick-2))*180*(1<<20), max(0, tick-1)*125_000_000, int64(tick)*9_000_000_000)), "", nil
		default:
			t.Fatalf("unexpected query %v", args)
		}
		return nil, "", nil
	}
	fp := &fakePanel{signed: true, nodeID: 1, panelURL: "https://example.test", rules: &NodeRules{
		PanelID: "demo", NodeID: 1, PVENode: node, Mode: ModeAgent, Generation: 2, Version: 10, TrafficSource: "pve",
		DiskManaged: true,
		Instances: []InstanceRule{{
			DiskRead: 50, DiskWrite: 20, Disk: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 5, RecoveryMinutes: 1},
			InstanceID: 10, VMID: 101, Type: "qemu", Name: "guest", Cores: 4, CPUAllowance: intPtr(50),
			PublicNICs: []string{"net0"}, BandwidthIn: 200, BandwidthOut: 100,
			CPU:     &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 20, RecoveryMinutes: 1},
			Network: &Rule{Enabled: true, Threshold: 90, DurationMinutes: 1, Limit: 1, RecoveryMinutes: 1},
		}},
	}}
	m := NewManager(fp, NewPVECollector(client, nil), NewPVEExecutor(client), NewFileStore(t.TempDir()), clk)
	if err := m.Init(ctx); err != nil {
		t.Fatal(err)
	}
	if err := m.SyncRules(ctx); err != nil {
		t.Fatal(err)
	}
	fp.offline = true
	for tick = 0; tick <= 8; tick++ {
		m.Step(ctx)
		if tick < 8 && writes > 0 {
			t.Fatalf("limit triggered early at tick %d", tick)
		}
		clk.Advance(10 * time.Second)
	}
	if writes != 1 || clusterReads != 9 || cfg["scsi0"] != root+limit || cfg["scsi1"] != data+limit || cfg["cpulimit"] != "0.8" || cfg["net0"] != strings.Replace(originalNIC, "12.5", "0.125", 1) {
		t.Fatalf("unexpected active limits: writes=%d queries=%d config=%v", writes, clusterReads, cfg)
	}
	metricsDown = true
	clk.Advance(time.Minute)
	m.Step(ctx)
	if writes != 2 || cfg["scsi0"] != root+base || cfg["scsi1"] != data+base || cfg["cpulimit"] != "2" || cfg["net0"] != originalNIC || cfg["cpuunits"] != "90" {
		t.Fatalf("failed offline recovery: writes=%d config=%v", writes, cfg)
	}
}

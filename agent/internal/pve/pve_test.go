package pve

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestVersionRefreshAndRecovery(t *testing.T) {
	c := New()
	c.EtcPveLocal = t.TempDir()
	calls := 0
	c.Run = func(ctx context.Context, name string, args ...string) ([]byte, error) {
		calls++
		if name != "pveversion" {
			t.Fatalf("unexpected command %s", name)
		}
		switch calls {
		case 1:
			return []byte("pve-manager/8.2.4/build"), nil
		case 2:
			return nil, os.ErrNotExist
		default:
			return []byte("pve-manager/8.4.1/build"), nil
		}
	}
	for i := 0; i < 6; i++ {
		if info := c.Detect(); !info.Available || info.Version != "8.2.4" || calls != 1 {
			t.Fatalf("version changed during cache lifetime: %+v, calls=%d", info, calls)
		}
	}
	c.versionUntil = time.Now().Add(-time.Second)
	if info := c.Detect(); info.Available || info.Error == "" || info.Version != "" {
		t.Fatalf("stale version on failed refresh: %+v", info)
	}
	if info := c.Detect(); !info.Available || info.Version != "8.4.1" || calls != 3 {
		t.Fatalf("did not retry after failure: %+v, calls=%d", info, calls)
	}
}

func TestParseConfigAndPanelID(t *testing.T) {
	conf := `#paledove-id: 42
#paledove-name: pd-1-abc
#hostname: web1
cores: 2
memory: 1024
net0: name=eth0,bridge=vmbr1,hwaddr=BC:24:11:AA:BB:CC,ip=10.88.0.10/16,gw=10.88.0.1
net1: name=eth1,bridge=vmbr0,ip6=2001:db8::10/64,gw6=fe80::1
[snap1]
cores: 99
`
	cfg := ParseConfig(conf)
	if cfg["cores"] != "2" || cfg["memory"] != "1024" {
		t.Fatalf("unexpected parsed config: %+v", cfg)
	}
	if PanelID(cfg) != 42 {
		t.Fatalf("expected panel ID 42, got %d", PanelID(cfg))
	}
	ips := ExtractConfigIPs(cfg)
	joined := strings.Join(ips, ",")
	if !strings.Contains(joined, "10.88.0.10") || !strings.Contains(joined, "2001:db8::10") {
		t.Fatalf("expected extracted IPs, got %v", ips)
	}
}

func TestDetectAndGuestState(t *testing.T) {
	dir := t.TempDir()
	os.MkdirAll(filepath.Join(dir, "lxc"), 0o755)
	os.MkdirAll(filepath.Join(dir, "qemu-server"), 0o755)
	os.MkdirAll(filepath.Join(dir, "run"), 0o755)
	os.WriteFile(filepath.Join(dir, "lxc", "101.conf"), []byte("#paledove-id: 7\nnet0: name=eth0,ip=10.88.0.5/16\n"), 0o644)
	os.WriteFile(filepath.Join(dir, "run", "102.pid"), []byte("54321\n"), 0o644)

	c := New()
	c.EtcPveLocal = dir
	c.RunQemuDir = filepath.Join(dir, "run")
	c.Run = func(_ context.Context, name string, args ...string) ([]byte, error) {
		if name == "pveversion" {
			return []byte("pve-manager/8.2.4/faa83925c9641325 (running kernel: 6.8.8-2-pve)\n"), nil
		}
		if name == "pvesh" {
			return []byte(`{"status":"running","cpu":0.25,"mem":268435456,"maxmem":1073741824,"disk":1048576,"maxdisk":10737418240,"netin":1000,"netout":2000,"pid":999,"uptime":300}`), nil
		}
		return nil, os.ErrNotExist
	}

	info := c.Detect()
	if !info.Available || info.Version != "8.2.4" {
		t.Fatalf("unexpected detect info: %+v", info)
	}
	pid, err := c.QemuPID(102)
	if err != nil || pid != 54321 {
		t.Fatalf("expected pid 54321, got %d err %v", pid, err)
	}
	entries, err := c.ListConfigs()
	if err != nil || len(entries) != 1 || entries[0].VMID != 101 {
		t.Fatalf("unexpected entries: %+v err %v", entries, err)
	}
	raw, err := c.GuestState(context.Background(), "pve", "lxc", 101)
	if err != nil {
		t.Fatal(err)
	}
	var state map[string]any
	if err := json.Unmarshal(raw, &state); err != nil {
		t.Fatal(err)
	}
	if state["status"] != "Running" || state["cpuRatio"] != 0.25 {
		t.Fatalf("unexpected guest state: %+v", state)
	}
}

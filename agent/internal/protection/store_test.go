package protection

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestFileStoreRoundTripCorruptAndNoSecrets(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "protection")
	st := NewFileStore(dir)

	// 初始不存在返回 (nil, nil)
	if r, err := st.LoadRules(); err != nil || r != nil {
		t.Fatalf("expected nil rules on empty dir, got %v %v", r, err)
	}
	if s, err := st.LoadState(); err != nil || s != nil {
		t.Fatalf("expected nil state on empty dir, got %v %v", s, err)
	}

	rules := &NodeRules{
		PanelID:    "panel-abc",
		NodeID:     7,
		PVENode:    "pve",
		Mode:       ModeAgent,
		Generation: 2,
		Version:    10,
		Interval:   10,
		Instances: []InstanceRule{
			{InstanceID: 1, VMID: 101, Name: "pd-1", Type: "qemu", Cores: 2},
		},
	}
	if err := st.SaveRules(rules); err != nil {
		t.Fatalf("SaveRules failed: %v", err)
	}
	// 重复写入相同内容不改文件 mtime（跳过写盘）
	info1, err := os.Stat(filepath.Join(dir, "rules.json"))
	if err != nil {
		t.Fatalf("stat rules.json failed: %v", err)
	}
	if err := st.SaveRules(rules); err != nil {
		t.Fatalf("SaveRules second call failed: %v", err)
	}
	info2, _ := os.Stat(filepath.Join(dir, "rules.json"))
	if !info1.ModTime().Equal(info2.ModTime()) {
		t.Fatalf("expected unchanged rules to skip disk write")
	}

	state := &PersistentState{
		PanelID:    "panel-abc",
		PanelURL:   "https://panel.example.com",
		NodeID:     7,
		Mode:       ModeAgent,
		Generation: 2,
		Seq:        5,
		Instances: map[int]*InstanceState{
			1: {
				InstanceID: 1, VMID: 101, Name: "pd-1", Type: "qemu",
				CPU: ResourceState{Status: StatusLimited, AppliedLimit: intPtr(20), Until: 1700001800000},
			},
		},
	}
	if err := st.SaveState(state); err != nil {
		t.Fatalf("SaveState failed: %v", err)
	}
	rawState, _ := os.ReadFile(filepath.Join(dir, "state.json"))
	if strings.Contains(strings.ToLower(string(rawState)), "secret") || strings.Contains(strings.ToLower(string(rawState)), "token") {
		t.Fatalf("state.json must not contain secrets or tokens: %s", string(rawState))
	}

	// 新实例重新加载
	st2 := NewFileStore(dir)
	gotRules, err := st2.LoadRules()
	if err != nil || gotRules == nil || gotRules.Version != 10 {
		t.Fatalf("LoadRules mismatch: %+v err=%v", gotRules, err)
	}
	gotState, err := st2.LoadState()
	if err != nil || gotState == nil || gotState.Instances[1].CPU.Until != 1700001800000 {
		t.Fatalf("LoadState mismatch: %+v err=%v", gotState, err)
	}

	// 损坏文件必须返回 ErrCorruptStore
	if err := os.WriteFile(filepath.Join(dir, "state.json"), []byte("{corrupt"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := NewFileStore(dir).LoadState(); !errors.Is(err, ErrCorruptStore) {
		t.Fatalf("expected ErrCorruptStore, got %v", err)
	}
}

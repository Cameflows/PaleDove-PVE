package protection

import (
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sync"
)

// ErrCorruptStore 表示本地持久化文件损坏；遇到该错误时不得盲目解除 PVE 限制或覆盖实例配置。
var ErrCorruptStore = errors.New("protection store file corrupted")

// FileStore 将防护规则与运行状态持久化到宿主机本地目录（默认 /var/lib/paledove/protection）。
// 使用目录权限 0700、文件权限 0600，写入采用同目录临时文件 + fsync + 原子 rename，
// 且内容未变化时不重复落盘。
type FileStore struct {
	dir string

	mu            sync.Mutex
	lastRulesHash [32]byte
	hasRulesHash  bool
	lastStateHash [32]byte
	hasStateHash  bool
}

func NewFileStore(dir string) *FileStore {
	if dir == "" {
		dir = DefaultStoreDir
	}
	return &FileStore{dir: dir}
}

func (s *FileStore) rulesPath() string { return filepath.Join(s.dir, "rules.json") }
func (s *FileStore) statePath() string { return filepath.Join(s.dir, "state.json") }

func (s *FileStore) LoadRules() (*NodeRules, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	data, err := os.ReadFile(s.rulesPath())
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, err
	}
	var rules NodeRules
	if err := json.Unmarshal(data, &rules); err != nil {
		return nil, fmt.Errorf("%w (rules.json): %v", ErrCorruptStore, err)
	}
	if rules.NodeID <= 0 || rules.Generation <= 0 || rules.PanelID == "" || rules.Version <= 0 || !isValidWireMode(rules.Mode) {
		return nil, fmt.Errorf("%w (rules.json): invalid identity or version", ErrCorruptStore)
	}
	s.lastRulesHash = sha256.Sum256(data)
	s.hasRulesHash = true
	return &rules, nil
}

func (s *FileStore) SaveRules(rules *NodeRules) error {
	if rules == nil {
		return nil
	}
	data, err := json.MarshalIndent(rules, "", "  ")
	if err != nil {
		return err
	}
	hash := sha256.Sum256(data)
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.hasRulesHash && s.lastRulesHash == hash {
		return nil
	}
	if err := s.atomicWrite(s.rulesPath(), data); err != nil {
		return err
	}
	s.lastRulesHash = hash
	s.hasRulesHash = true
	return nil
}

func (s *FileStore) LoadState() (*PersistentState, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	data, err := os.ReadFile(s.statePath())
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, err
	}
	var st PersistentState
	if err := json.Unmarshal(data, &st); err != nil {
		return nil, fmt.Errorf("%w (state.json): %v", ErrCorruptStore, err)
	}
	if st.Instances == nil {
		st.Instances = map[int]*InstanceState{}
	}
	for id, inst := range st.Instances {
		if inst == nil || inst.InstanceID != id {
			return nil, fmt.Errorf("%w (state.json): invalid instance %d", ErrCorruptStore, id)
		}
	}
	if st.HandledCommands == nil {
		st.HandledCommands = map[string]CommandResult{}
	}
	s.lastStateHash = sha256.Sum256(data)
	s.hasStateHash = true
	return &st, nil
}

func (s *FileStore) SaveState(state *PersistentState) error {
	if state == nil {
		return nil
	}
	data, err := json.MarshalIndent(state, "", "  ")
	if err != nil {
		return err
	}
	hash := sha256.Sum256(data)
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.hasStateHash && s.lastStateHash == hash {
		return nil
	}
	if err := s.atomicWrite(s.statePath(), data); err != nil {
		return err
	}
	s.lastStateHash = hash
	s.hasStateHash = true
	return nil
}

func (s *FileStore) atomicWrite(target string, data []byte) error {
	if err := os.MkdirAll(s.dir, 0o700); err != nil {
		return err
	}
	if runtime.GOOS != "windows" {
		if err := os.Chmod(s.dir, 0o700); err != nil {
			return err
		}
	}
	tmp, err := os.CreateTemp(s.dir, ".tmp-*")
	if err != nil {
		return err
	}
	tmpName := tmp.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = os.Remove(tmpName)
		}
	}()
	if runtime.GOOS != "windows" {
		if err := tmp.Chmod(0o600); err != nil {
			_ = tmp.Close()
			return err
		}
	}
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	if err := os.Rename(tmpName, target); err != nil {
		return err
	}
	cleanup = false
	if runtime.GOOS != "windows" {
		dirFile, err := os.Open(s.dir)
		if err != nil {
			return err
		}
		defer dirFile.Close()
		return dirFile.Sync()
	}
	return nil
}

package instances

// 实例资源上报：过滤查看列表、读取本机 Proxmox VE 的实例状态、签名上报，并采用面板续期的列表
import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/paledove/agent/internal/config"
	"github.com/paledove/agent/internal/panel"
	"github.com/paledove/agent/internal/pve"
)

func TestInstanceReporterPush(t *testing.T) {
	pveClient := pve.New()
	pveClient.Run = func(_ context.Context, name string, args ...string) ([]byte, error) {
		if name == "pvesh" && strings.Contains(strings.Join(args, " "), "/lxc/101/status/current") {
			return []byte(`{"status":"running","cpu":0.15,"mem":456,"maxmem":1024,"disk":100,"maxdisk":1000,"netin":10,"netout":20,"pid":123,"uptime":60}`), nil
		}
		return nil, errors.New("not found")
	}

	// 模拟的面板：校验签名，记录上报内容，回复续期的列表
	var got struct {
		States []instanceStateReport `json:"states"`
	}
	watch := `{"names":["pd-1-a"],"targets":[{"name":"pd-1-a","vmid":101,"type":"lxc"}],"interval":5}`
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		want := panel.HMACHex("s3cret", panel.SigningPayload(r.Method, r.URL.RequestURI(), r.Header.Get("x-paledove-timestamp"), r.Header.Get("x-paledove-nonce"), panel.SHA256Hex(body)))
		if r.URL.Path != "/api/agent/nodes/instance-states" || r.Header.Get("x-paledove-signature") != want {
			w.WriteHeader(401)
			return
		}
		json.Unmarshal(body, &got)
		resp := `{"ok":true,"watch":` + watch + `}`
		w.Header().Set("x-paledove-signature", panel.HMACHex("s3cret", strings.Join([]string{"RESPONSE", r.Header.Get("x-paledove-nonce"), panel.SHA256Hex([]byte(resp))}, "\n")))
		w.Write([]byte(resp))
	}))
	defer srv.Close()

	c := panel.New(config.Config{PanelURL: srv.URL, NodeID: "7", Secret: "s3cret"})
	r := New()
	r.pve = pveClient

	// 非法名称、无效 VMID 与重复目标被过滤；间隔超出范围时用默认值
	if !r.setWatch(&Watch{
		Targets: []Target{
			{Name: "pd-1-a", VMID: 101, Type: "lxc"},
			{Name: "../etc", VMID: 102, Type: "lxc"},
			{Name: "pd-1-a", VMID: 101, Type: "lxc"},
			{Name: "pd-1-missing", VMID: 103, Type: "qemu"},
		},
		Interval: 999,
	}) {
		t.Fatal("expected watched instances")
	}
	if len(r.targets) != 2 || r.targets[0].Name != "pd-1-a" || r.targets[1].Name != "pd-1-missing" || r.interval != defaultInstanceInterval {
		t.Fatalf("targets %+v interval %v", r.targets, r.interval)
	}

	next, err := r.push(context.Background(), c, r.targets)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.States) != 2 || got.States[0].Name != "pd-1-a" || !strings.Contains(string(got.States[0].State), `"usage":456`) {
		t.Fatalf("states %+v", got.States)
	}
	if got.States[1].Name != "pd-1-missing" || got.States[1].Error == "" || got.States[1].State != nil {
		t.Fatalf("missing instance %+v", got.States[1])
	}
	if next == nil || len(next.Targets) != 1 || next.Interval != 5 {
		t.Fatalf("next %+v", next)
	}

	// 面板不再需要（watch 为 null）：列表清空，循环随后停止
	watch = "null"
	next, err = r.push(context.Background(), c, []Target{{Name: "pd-1-a", VMID: 101, Type: "lxc"}})
	if err != nil || next == nil || len(next.Targets) != 0 || r.setWatch(next) {
		t.Fatalf("expected empty watch, got %+v err %v", next, err)
	}

	// 密钥错误：面板拒绝
	c.SetSecret("wrong")
	if _, err := r.push(context.Background(), c, []Target{{Name: "pd-1-a", VMID: 101, Type: "lxc"}}); err == nil {
		t.Fatal("expected 401")
	}
}

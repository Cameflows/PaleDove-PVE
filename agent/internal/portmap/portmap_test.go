package portmap

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/paledove/agent/internal/config"
	"github.com/paledove/agent/internal/panel"
)

func TestBuildScriptAndValidation(t *testing.T) {
	cfg := &Config{
		Version:   3,
		NatBridge: "vmbr1",
		NatCidr:   "10.88.0.1/16",
		Rules: []Rule{
			{ID: 1, Protocol: "tcp", ListenIPv4: "203.0.113.10", PublicPort: 20022, PrivateIP: "10.88.0.10", PrivatePort: 22},
			{ID: 2, Protocol: "udp", ListenIPv4: "203.0.113.10", PublicPort: 20080, PrivateIP: "10.88.0.10", PrivatePort: 80},
		},
	}
	script, err := BuildScript(cfg)
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{
		"table inet paledove_nat",
		"delete table inet paledove_nat",
		"ip daddr 203.0.113.10 tcp dport 20022 dnat ip to 10.88.0.10:22",
		"ip daddr 203.0.113.10 udp dport 20080 dnat ip to 10.88.0.10:80",
		`ip saddr 10.88.0.0/16 oifname != "vmbr1" masquerade`,
		"ip saddr 10.88.0.0/16 ip daddr 10.88.0.0/16 masquerade",
	} {
		if !strings.Contains(script, want) {
			t.Errorf("missing %q in script:\n%s", want, script)
		}
	}

	if _, err := BuildScript(&Config{NatBridge: "bad;bridge"}); err == nil {
		t.Fatal("expected invalid bridge error")
	}
	if _, err := BuildScript(&Config{Rules: []Rule{{Protocol: "icmp", ListenIPv4: "1.2.3.4", PublicPort: 80, PrivateIP: "10.88.0.2", PrivatePort: 80}}}); err == nil {
		t.Fatal("expected invalid protocol error")
	}
}

func TestManagerSyncAndReport(t *testing.T) {
	var appliedScript string
	var reported map[string]any
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		var resp string
		switch r.URL.Path {
		case "/api/agent/nodes/portmaps":
			resp = `{"version":5,"natBridge":"vmbr1","natCidr":"10.88.0.1/16","rules":[{"id":1,"protocol":"tcp","listenIpv4":"203.0.113.10","publicPort":20022,"privateIp":"10.88.0.10","privatePort":22}]}`
		case "/api/agent/nodes/portmaps-status":
			_ = json.Unmarshal(body, &reported)
			resp = `{"ok":true}`
		default:
			w.WriteHeader(404)
			return
		}
		w.Header().Set("x-paledove-signature", panel.ResponseSignature("s3cret", r.Header.Get("x-paledove-nonce"), []byte(resp)))
		w.Write([]byte(resp))
	}))
	defer srv.Close()

	c := panel.New(config.Config{PanelURL: srv.URL, NodeID: "1", Secret: "s3cret"})
	m := New()
	m.DisableV6Listeners = true
	m.runNFT = func(_ context.Context, script string) error {
		appliedScript = script
		return nil
	}
	if err := m.Sync(context.Background(), c); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(appliedScript, "dnat ip to 10.88.0.10:22") {
		t.Fatalf("unexpected script: %s", appliedScript)
	}
	if reported["ok"] != true || reported["version"] != float64(5) || reported["appliedCount"] != float64(1) {
		t.Fatalf("unexpected status report: %+v", reported)
	}
}

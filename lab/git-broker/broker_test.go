package main

import (
	"bytes"
	"encoding/base64"
	"encoding/binary"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"

	"google.golang.org/protobuf/encoding/protowire"
)

func pkt(s string) string { return fmt.Sprintf("%04x%s", len(s)+4, s) }

func pushBody(cmds ...string) string {
	var b strings.Builder
	for i, c := range cmds {
		if i == 0 {
			c += "\x00report-status side-band-64k"
		}
		b.WriteString(pkt(c + "\n"))
	}
	b.WriteString("0000PACK-DATA")
	return b.String()
}

func TestCheckPush(t *testing.T) {
	b := &Broker{}
	defaults.Store("elevatdtraining/drpepper", cachedDefault{"main", time.Now()})
	old, nu := strings.Repeat("a", 40), strings.Repeat("b", 40)
	cases := []struct {
		name, body, err string
	}{
		{"new branch", pushBody(zeroID + " " + nu + " refs/heads/feature/groups"), ""},
		{"update branch", pushBody(old + " " + nu + " refs/heads/feature/groups"), ""},
		{"default branch", pushBody(old + " " + nu + " refs/heads/main"), "default branch"},
		{"delete", pushBody(old + " " + zeroID + " refs/heads/feature/groups"), "deleting"},
		{"tag", pushBody(zeroID + " " + nu + " refs/tags/v1"), "only branches"},
		{"second command bad", pushBody(zeroID+" "+nu+" refs/heads/a", old+" "+nu+" refs/heads/main"), "default branch"},
	}
	for _, c := range cases {
		r := httptest.NewRequest("POST", "/elevatdTraining/drpepper.git/git-receive-pack", strings.NewReader(c.body))
		out, _, err := b.checkPush(r, &Link{}, "elevatdTraining", "drpepper")
		if c.err == "" {
			if err != nil {
				t.Fatalf("%s: %v", c.name, err)
			}
			sent, _ := io.ReadAll(out)
			if string(sent) != c.body {
				t.Fatalf("%s: body changed in transit", c.name)
			}
		} else if err == nil || !strings.Contains(err.Error(), c.err) {
			t.Fatalf("%s: want %q, got %v", c.name, c.err, err)
		}
	}
}

func TestTokenExpiry(t *testing.T) {
	payload := base64.RawURLEncoding.EncodeToString([]byte(`{"exp":` + fmt.Sprint(time.Now().Add(time.Hour).Unix()) + `}`))
	exp, err := tokenExpiry("x." + payload + ".y")
	if err != nil || time.Until(exp) > 5*time.Minute+time.Second {
		t.Fatalf("cache lifetime not capped: %v %v", exp, err)
	}
	if _, err := tokenExpiry("not-a-jwt"); err == nil {
		t.Fatal("accepted a non-JWT")
	}
}

func TestOwnerLookup(t *testing.T) {
	str := func(b []byte, n protowire.Number, v string) []byte {
		return protowire.AppendString(protowire.AppendTag(b, n, protowire.BytesType), v)
	}
	msg := func(b []byte, n protowire.Number, v []byte) []byte {
		return protowire.AppendBytes(protowire.AppendTag(b, n, protowire.BytesType), v)
	}
	frame := func(m []byte) []byte {
		h := make([]byte, 5)
		binary.BigEndian.PutUint32(h[1:], uint32(len(m)))
		out := append(h, m...)
		trailer := []byte("grpc-status: 0\r\n")
		t := make([]byte, 5)
		t[0] = 0x80
		binary.BigEndian.PutUint32(t[1:], uint32(len(trailer)))
		return append(append(out, t...), trailer...)
	}
	identity := msg(nil, 1, str(str(nil, 1, "kagent"), 2, "coder"))
	identity = str(identity, 2, "s2")
	page1 := msg(nil, 1, str(str(nil, 1, "s1"), 2, "someone-else"))
	page1 = msg(page1, 2, str(nil, 1, "next"))
	enc := base64.RawURLEncoding.EncodeToString
	page2 := msg(nil, 1, str(str(nil, 1, "s2"), 2, enc([]byte("trusted-proxy:https://issuer/v2.0"))+"."+enc([]byte("oid-123"))))

	tokenFile := t.TempDir() + "/token"
	_ = os.WriteFile(tokenFile, []byte("sa-token\n"), 0o600)
	var saw []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		saw = append(saw, r.URL.Path+" "+r.Header.Get("Authorization"))
		body, _ := io.ReadAll(r.Body)
		switch {
		case strings.HasSuffix(r.URL.Path, "ResolveAgentIdentity"):
			_, _ = w.Write(frame(identity))
		case bytes.Contains(body, []byte("next")):
			_, _ = w.Write(frame(page2))
		default:
			_, _ = w.Write(frame(page1))
		}
	}))
	defer srv.Close()
	b := &Broker{kagentURL: srv.URL, http: srv.Client(), saToken: tokenFile, issuer: "https://issuer/v2.0"}
	o, err := b.getSession(httptest.NewRequest("GET", "/", nil), "actor-tok")
	if err != nil || o.Creator != "oid-123" || o.Agent != "kagent/coder" || o.Session != "s2" {
		t.Fatalf("got %+v %v", o, err)
	}
	if !strings.HasSuffix(saw[0], "Bearer actor-tok") || !strings.HasSuffix(saw[1], "Bearer sa-token") {
		t.Fatalf("wrong credentials: %v", saw)
	}
	// The second lookup of the same session uses the cache.
	n := len(saw)
	if _, err := b.creatorOf(httptest.NewRequest("GET", "/", nil), "s2", "kagent", "coder"); err != nil || len(saw) != n {
		t.Fatalf("creator not cached: %v", err)
	}
}

func TestPersonFromCreator(t *testing.T) {
	enc := base64.RawURLEncoding.EncodeToString
	ours := enc([]byte("trusted-proxy:https://issuer/v2.0")) + "." + enc([]byte("oid-1"))
	if oid, err := personFromCreator(ours, "https://issuer/v2.0"); err != nil || oid != "oid-1" {
		t.Fatalf("got %q %v", oid, err)
	}
	for _, bad := range []string{
		enc([]byte("trusted-proxy:https://elsewhere/v2.0")) + "." + enc([]byte("oid-1")),
		"system:serviceaccount:kagent:something",
		"plain-id",
	} {
		if _, err := personFromCreator(bad, "https://issuer/v2.0"); err == nil {
			t.Fatalf("accepted %q", bad)
		}
	}
}

func TestCallbackGuards(t *testing.T) {
	b := &Broker{links: newLinkTable(), orgs: map[string]*Org{"org": {Name: "org"}}, callback: "https://cb/github/callback"}
	b.links.m["id1"] = &pendingLink{person: "p", org: "org", state: "good", verifier: "v", expires: time.Now().Add(time.Minute)}
	b.links.m["old"] = &pendingLink{person: "p", org: "org", state: "stale", verifier: "v", expires: time.Now().Add(-time.Minute)}
	get := func(q string) int {
		w := httptest.NewRecorder()
		b.handleCallback(w, httptest.NewRequest("GET", "/github/callback?"+q, nil))
		return w.Code
	}
	if c := get("state=forged&code=x"); c != 400 {
		t.Fatalf("unknown state: %d", c)
	}
	if c := get("state=stale&code=x"); c != 400 {
		t.Fatalf("expired link: %d", c)
	}
	// The person declines at GitHub: recorded, and the state can't be used again.
	if c := get("state=good&error=access_denied"); c != 200 || b.links.m["id1"].outcome != "denied" {
		t.Fatalf("declined: %d %q", c, b.links.m["id1"].outcome)
	}
	if c := get("state=good&code=x"); c != 400 {
		t.Fatalf("state reused: %d", c)
	}
}

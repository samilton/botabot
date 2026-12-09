package main

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"html"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
)

// GitHub's OAuth endpoints answer form posts with JSON when asked.
func (b *Broker) githubForm(ctx context.Context, endpoint string, form url.Values, out any) error {
	req, _ := http.NewRequestWithContext(ctx, "POST", "https://github.com"+endpoint, strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")
	resp, err := b.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
	if resp.StatusCode != 200 {
		return fmt.Errorf("GitHub %s: HTTP %d", endpoint, resp.StatusCode)
	}
	return json.Unmarshal(body, out)
}

type tokenReply struct {
	AccessToken           string `json:"access_token"`
	ExpiresIn             int64  `json:"expires_in"`
	RefreshToken          string `json:"refresh_token"`
	RefreshTokenExpiresIn int64  `json:"refresh_token_expires_in"`
	Error                 string `json:"error"`
	ErrorDescription      string `json:"error_description"`
	Interval              int    `json:"interval"`
}

func (t *tokenReply) apply(l *Link) {
	now := time.Now()
	l.AccessToken, l.RefreshToken = t.AccessToken, t.RefreshToken
	l.Expires = now.Add(time.Duration(t.ExpiresIn) * time.Second)
	if t.ExpiresIn == 0 { // the App doesn't expire user tokens
		l.Expires = now.Add(100 * 365 * 24 * time.Hour)
	}
	l.RefreshExpires = now.Add(time.Duration(t.RefreshTokenExpiresIn) * time.Second)
}

// token returns the person's current access token for org, refreshing it when it's near expiry.
func (b *Broker) token(ctx context.Context, person string, o *Org) (*Link, error) {
	b.store.mu.Lock()
	defer b.store.mu.Unlock()
	l, err := b.store.Get(ctx, person, o.Name)
	if err != nil {
		return nil, err
	}
	if time.Until(l.Expires) > 5*time.Minute {
		return l, nil
	}
	if l.RefreshToken == "" || time.Now().After(l.RefreshExpires) {
		return nil, errNotLinked
	}
	var t tokenReply
	err = b.githubForm(ctx, "/login/oauth/access_token", url.Values{
		"client_id": {o.ClientID}, "client_secret": {o.ClientSecret},
		"grant_type": {"refresh_token"}, "refresh_token": {l.RefreshToken},
	}, &t)
	if err != nil {
		return nil, err
	}
	if t.Error != "" || t.AccessToken == "" {
		// A refused refresh means the link is gone (revoked, or the App uninstalled).
		_ = b.store.Delete(ctx, person, o.Name)
		return nil, errNotLinked
	}
	t.apply(l)
	if err := b.store.Put(ctx, l); err != nil {
		return nil, err
	}
	b.log.Info("github token refreshed", "person", person, "org", o.Name, "login", l.Login)
	return l, nil
}

// --- Linking: GitHub's device flow, run here so the token never leaves the cluster. ---

type pendingLink struct {
	person, org, deviceCode string
	interval                time.Duration
	expires, next           time.Time
	// Browser flow: GitHub redirects to /github/callback with `state`; the PKCE verifier proves
	// the code is redeemed by whoever started the link. The callback records the outcome here.
	state, verifier string
	outcome         string // "", "linked", "denied", "expired" or "error: …"
	login           string
}

type linkTable struct {
	mu sync.Mutex
	m  map[string]*pendingLink
}

func newLinkTable() *linkTable { return &linkTable{m: map[string]*pendingLink{}} }

func (b *Broker) person(w http.ResponseWriter, r *http.Request) (string, bool) {
	oid, err := b.entra.Person(r)
	if err != nil {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": err.Error()})
		return "", false
	}
	return oid, true
}

func (b *Broker) handleStatus(w http.ResponseWriter, r *http.Request) {
	person, ok := b.person(w, r)
	if !ok {
		return
	}
	type orgStatus struct {
		Org    string `json:"org"`
		Linked bool   `json:"linked"`
		Login  string `json:"login,omitempty"`
		Until  string `json:"until,omitempty"`
	}
	out := []orgStatus{}
	needed := b.needs.forPerson(person)
	for _, o := range b.orgs {
		s := orgStatus{Org: o.Name}
		if l, err := b.store.Get(r.Context(), person, o.Name); err == nil {
			s.Linked, s.Login, s.Until = true, l.Login, l.RefreshExpires.Format(time.RFC3339)
		}
		out = append(out, s)
	}
	writeJSON(w, 200, map[string]any{"orgs": out, "needed": needed})
}

func (b *Broker) handleLinkStart(w http.ResponseWriter, r *http.Request) {
	person, ok := b.person(w, r)
	if !ok {
		return
	}
	o := b.org(r.PathValue("org"))
	if o == nil {
		writeJSON(w, 404, map[string]string{"error": "that organization isn't set up here"})
		return
	}
	var dc struct {
		DeviceCode      string `json:"device_code"`
		UserCode        string `json:"user_code"`
		VerificationURI string `json:"verification_uri"`
		ExpiresIn       int    `json:"expires_in"`
		Interval        int    `json:"interval"`
		Error           string `json:"error"`
	}
	if err := b.githubForm(r.Context(), "/login/device/code", url.Values{"client_id": {o.ClientID}}, &dc); err != nil || dc.Error != "" {
		msg := dc.Error
		if err != nil {
			msg = err.Error()
		}
		if dc.Error == "device_flow_disabled" {
			msg = "the GitHub App doesn't allow device sign-in yet (enable Device Flow in its settings)"
		}
		writeJSON(w, 502, map[string]string{"error": msg})
		return
	}
	id := randomHex(16)
	interval := time.Duration(max(dc.Interval, 5)) * time.Second
	b.links.mu.Lock()
	b.links.m[id] = &pendingLink{person: person, org: o.Name, deviceCode: dc.DeviceCode, interval: interval,
		expires: time.Now().Add(time.Duration(dc.ExpiresIn) * time.Second), next: time.Now().Add(interval)}
	b.links.mu.Unlock()
	b.log.Info("github link started", "person", person, "org", o.Name)
	writeJSON(w, 200, map[string]any{
		"link_id": id, "user_code": dc.UserCode, "verification_uri": dc.VerificationURI,
		"expires_in": dc.ExpiresIn, "interval": int(interval.Seconds()),
	})
}

// handleLinkWeb starts GitHub's browser sign-in: Botabot opens the returned URL; GitHub sends
// the browser back to /github/callback, where the broker redeems the code itself.
func (b *Broker) handleLinkWeb(w http.ResponseWriter, r *http.Request) {
	person, ok := b.person(w, r)
	if !ok {
		return
	}
	o := b.org(r.PathValue("org"))
	if o == nil {
		writeJSON(w, 404, map[string]string{"error": "that organization isn't set up here"})
		return
	}
	if b.callback == "" {
		writeJSON(w, 501, map[string]string{"error": "browser sign-in isn't configured here (no callback URL)"})
		return
	}
	id, state, verifier := randomHex(16), randomHex(24), randomHex(32)
	sum := sha256.Sum256([]byte(verifier))
	q := url.Values{
		"client_id": {o.ClientID}, "redirect_uri": {b.callback}, "state": {state},
		"code_challenge": {base64.RawURLEncoding.EncodeToString(sum[:])}, "code_challenge_method": {"S256"},
	}
	b.links.mu.Lock()
	b.links.m[id] = &pendingLink{person: person, org: o.Name, state: state, verifier: verifier,
		expires: time.Now().Add(10 * time.Minute)}
	b.links.mu.Unlock()
	b.log.Info("github link started", "person", person, "org", o.Name, "flow", "web")
	writeJSON(w, 200, map[string]any{"link_id": id, "authorize_url": "https://github.com/login/oauth/authorize?" + q.Encode(), "interval": 2})
}

// handleCallback is where GitHub sends the browser. It carries no Entra token (a browser
// redirect can't), so it trusts only a single-use, short-lived state tied to the person who
// started the link, and redeems the code with PKCE and the App's client secret.
func (b *Broker) handleCallback(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	state := q.Get("state")
	var id string
	var p *pendingLink
	b.links.mu.Lock()
	for k, v := range b.links.m {
		if v.state != "" && state != "" && subtle.ConstantTimeCompare([]byte(v.state), []byte(state)) == 1 {
			id, p = k, v
			v.state = "" // single use
		}
	}
	b.links.mu.Unlock()
	page := func(status int, title, msg string) {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Cache-Control", "no-store")
		w.Header().Set("Referrer-Policy", "no-referrer")
		w.WriteHeader(status)
		fmt.Fprintf(w, `<!DOCTYPE html><meta charset="utf-8"><title>%s</title>
<body style="font:16px system-ui;margin:4em auto;max-width:32em;color:#222"><h2>%s</h2><p>%s</p></body>`,
			html.EscapeString(title), html.EscapeString(title), html.EscapeString(msg))
	}
	if p == nil || time.Now().After(p.expires) {
		page(400, "Link expired", "This GitHub link is no longer valid. Start again from Botabot.")
		return
	}
	set := func(outcome, login string) {
		b.links.mu.Lock()
		p.outcome, p.login = outcome, login
		b.links.mu.Unlock()
	}
	if e := q.Get("error"); e != "" || q.Get("code") == "" {
		set("denied", "")
		page(200, "GitHub access declined", "Nothing was linked. You can close this tab.")
		return
	}
	o := b.org(p.org)
	var t tokenReply
	err := b.githubForm(r.Context(), "/login/oauth/access_token", url.Values{
		"client_id": {o.ClientID}, "client_secret": {o.ClientSecret}, "code": {q.Get("code")},
		"redirect_uri": {b.callback}, "code_verifier": {p.verifier},
	}, &t)
	if err == nil && (t.Error != "" || t.AccessToken == "") {
		err = fmt.Errorf("%s %s", t.Error, t.ErrorDescription)
	}
	var l *Link
	if err == nil {
		l, err = b.saveLink(r.Context(), p.person, o, &t)
	}
	if err != nil {
		set("error: "+err.Error(), "")
		b.log.Warn("github link failed", "person", p.person, "org", p.org, "error", err)
		page(502, "Linking failed", err.Error())
		return
	}
	set("linked", l.Login)
	_ = id
	page(200, "Linked as @"+l.Login, "Coding agents in Botabot can now use "+o.Name+" on GitHub as you. You can close this tab.")
}

// saveLink stores a fresh token with the GitHub account it belongs to.
func (b *Broker) saveLink(ctx context.Context, person string, o *Org, t *tokenReply) (*Link, error) {
	l := &Link{Person: person, Org: o.Name}
	t.apply(l)
	user, err := b.githubUser(ctx, l.AccessToken)
	if err != nil {
		return nil, err
	}
	l.Login, l.GitHubID, l.Name = user.Login, user.ID, user.Name
	if l.Name == "" {
		l.Name = user.Login
	}
	b.store.mu.Lock()
	err = b.store.Put(ctx, l)
	b.store.mu.Unlock()
	if err != nil {
		return nil, err
	}
	b.log.Info("github linked", "audit", true, "person", person, "org", o.Name, "login", l.Login)
	b.needs.clear(person, o.Name)
	return l, nil
}

func randomHex(n int) string {
	buf := make([]byte, n)
	_, _ = rand.Read(buf)
	return hex.EncodeToString(buf)
}

func (b *Broker) handleLinkPoll(w http.ResponseWriter, r *http.Request) {
	person, ok := b.person(w, r)
	if !ok {
		return
	}
	var req struct {
		LinkID string `json:"link_id"`
	}
	_ = json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&req)
	b.links.mu.Lock()
	p := b.links.m[req.LinkID]
	b.links.mu.Unlock()
	if p == nil || p.person != person || !strings.EqualFold(p.org, r.PathValue("org")) {
		writeJSON(w, 404, map[string]string{"state": "unknown"})
		return
	}
	if time.Now().After(p.expires) {
		b.forget(req.LinkID)
		writeJSON(w, 200, map[string]string{"state": "expired"})
		return
	}
	if p.deviceCode == "" { // browser flow: the callback decides
		b.links.mu.Lock()
		outcome, login := p.outcome, p.login
		b.links.mu.Unlock()
		switch {
		case outcome == "":
			writeJSON(w, 200, map[string]string{"state": "pending"})
		case outcome == "linked":
			b.forget(req.LinkID)
			writeJSON(w, 200, map[string]string{"state": "linked", "login": login})
		case strings.HasPrefix(outcome, "error: "):
			b.forget(req.LinkID)
			writeJSON(w, 200, map[string]string{"state": "error", "error": strings.TrimPrefix(outcome, "error: ")})
		default:
			b.forget(req.LinkID)
			writeJSON(w, 200, map[string]string{"state": outcome})
		}
		return
	}
	if time.Now().Before(p.next) {
		writeJSON(w, 200, map[string]string{"state": "pending"})
		return
	}
	o := b.org(p.org)
	var t tokenReply
	err := b.githubForm(r.Context(), "/login/oauth/access_token", url.Values{
		"client_id": {o.ClientID}, "device_code": {p.deviceCode},
		"grant_type": {"urn:ietf:params:oauth:grant-type:device_code"},
	}, &t)
	switch {
	case err != nil:
		writeJSON(w, 502, map[string]string{"state": "error", "error": err.Error()})
		return
	case t.Error == "authorization_pending":
		p.next = time.Now().Add(p.interval)
		writeJSON(w, 200, map[string]string{"state": "pending"})
		return
	case t.Error == "slow_down":
		p.interval += 5 * time.Second
		p.next = time.Now().Add(p.interval)
		writeJSON(w, 200, map[string]string{"state": "pending"})
		return
	case t.Error == "access_denied":
		b.forget(req.LinkID)
		writeJSON(w, 200, map[string]string{"state": "denied"})
		return
	case t.Error != "" || t.AccessToken == "":
		b.forget(req.LinkID)
		writeJSON(w, 200, map[string]string{"state": "expired", "error": t.Error})
		return
	}
	b.forget(req.LinkID)
	l, err := b.saveLink(r.Context(), person, o, &t)
	if err != nil {
		writeJSON(w, 502, map[string]string{"state": "error", "error": err.Error()})
		return
	}
	writeJSON(w, 200, map[string]string{"state": "linked", "login": l.Login})
}

func (b *Broker) forget(id string) {
	b.links.mu.Lock()
	delete(b.links.m, id)
	b.links.mu.Unlock()
}

func (b *Broker) handleUnlink(w http.ResponseWriter, r *http.Request) {
	person, ok := b.person(w, r)
	if !ok {
		return
	}
	o := b.org(r.PathValue("org"))
	if o == nil {
		writeJSON(w, 404, map[string]string{"error": "that organization isn't set up here"})
		return
	}
	b.store.mu.Lock()
	l, err := b.store.Get(r.Context(), person, o.Name)
	if err == nil {
		// Revoke at GitHub too, so the token is dead, not just forgotten.
		req, _ := http.NewRequestWithContext(r.Context(), "DELETE",
			"https://api.github.com/applications/"+o.ClientID+"/token",
			strings.NewReader(fmt.Sprintf(`{"access_token":%q}`, l.AccessToken)))
		req.SetBasicAuth(o.ClientID, o.ClientSecret)
		req.Header.Set("Accept", "application/vnd.github+json")
		if resp, err := b.http.Do(req); err == nil {
			resp.Body.Close()
		}
		err = b.store.Delete(r.Context(), person, o.Name)
	}
	b.store.mu.Unlock()
	if err != nil && !errors.Is(err, errNotLinked) {
		writeJSON(w, 500, map[string]string{"error": err.Error()})
		return
	}
	b.log.Info("github unlinked", "audit", true, "person", person, "org", o.Name)
	writeJSON(w, 200, map[string]string{"state": "unlinked"})
}

type ghUser struct {
	Login string `json:"login"`
	ID    int64  `json:"id"`
	Name  string `json:"name"`
}

func (b *Broker) githubUser(ctx context.Context, token string) (*ghUser, error) {
	req, _ := http.NewRequestWithContext(ctx, "GET", "https://api.github.com/user", nil)
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Accept", "application/vnd.github+json")
	resp, err := b.http.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return nil, fmt.Errorf("GitHub /user: HTTP %d", resp.StatusCode)
	}
	var u ghUser
	return &u, json.NewDecoder(resp.Body).Decode(&u)
}

// --- Asking to link on first use: an agent's git request was refused because its person hasn't
// linked GitHub; Botabot asks the broker after each turn and offers to link right there. ---

type Need struct {
	Org     string    `json:"org"`
	Session string    `json:"session"`
	Agent   string    `json:"agent"`
	At      time.Time `json:"at"`
}

type needTable struct {
	mu sync.Mutex
	m  map[string]map[string]Need // person -> org -> most recent need
}

func newNeedTable() *needTable { return &needTable{m: map[string]map[string]Need{}} }

func (n *needTable) add(person, org, session, agent string) {
	n.mu.Lock()
	defer n.mu.Unlock()
	if n.m[person] == nil {
		n.m[person] = map[string]Need{}
	}
	n.m[person][strings.ToLower(org)] = Need{Org: org, Session: session, Agent: agent, At: time.Now()}
}

func (n *needTable) forPerson(person string) []Need {
	n.mu.Lock()
	defer n.mu.Unlock()
	out := []Need{}
	for k, v := range n.m[person] {
		if time.Since(v.At) > 24*time.Hour {
			delete(n.m[person], k)
			continue
		}
		out = append(out, v)
	}
	return out
}

func (n *needTable) clear(person, org string) {
	n.mu.Lock()
	defer n.mu.Unlock()
	delete(n.m[person], strings.ToLower(org))
}

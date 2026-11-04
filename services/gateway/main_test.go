package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func socketPath(t *testing.T, name string) string {
	t.Helper()
	root := filepath.Join("..", "..", ".tmp")
	if err := os.MkdirAll(root, 0700); err != nil {
		t.Fatal(err)
	}
	dir, err := os.MkdirTemp(root, "gateway-test-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	path, err := filepath.Abs(filepath.Join(dir, name))
	if err != nil {
		t.Fatal(err)
	}
	return path
}
func backend(t *testing.T, fn func(net.Conn, request)) string {
	t.Helper()
	path := socketPath(t, "runtime.sock")
	listener, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = listener.Close() })
	go func() {
		for {
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			go func() {
				defer conn.Close()
				var req request
				if json.NewDecoder(conn).Decode(&req) == nil {
					fn(conn, req)
				}
			}()
		}
	}()
	return path
}
func TestRoutesAndIdentity(t *testing.T) {
	got := make(chan request, 10)
	path := backend(t, func(conn net.Conn, req request) {
		got <- req
		_, _ = io.WriteString(conn, "{\"type\":\"result\",\"data\":{\"sequence\":1}}\n")
	})
	g := &gateway{socket: path, principal: "trusted", token: "secret"}
	cases := []struct{ method, path, body, op, run string }{
		{"GET", "/v1/runtime", "", "runtime", ""}, {"POST", "/v1/runs", `{"thread_id":"headless:trusted"}`, "start", ""},
		{"GET", "/v1/runs/run-1", "", "snapshot", "run-1"}, {"POST", "/v1/runs/run-1/confirm", `{"approved":true,"snapshot_fingerprint":"fp","sequence":2}`, "confirm", "run-1"},
		{"POST", "/v1/runs/run-1/cancel", `{"reason":"stop"}`, "cancel", "run-1"}, {"POST", "/v1/runs/run-1/ack", "", "ack", "run-1"},
	}
	for _, tc := range cases {
		r := httptest.NewRequest(tc.method, tc.path, strings.NewReader(tc.body))
		r.Header.Set("Authorization", "Bearer secret")
		r.Header.Set("X-Principal", "forged")
		w := httptest.NewRecorder()
		g.ServeHTTP(w, r)
		if w.Code != 200 {
			t.Fatalf("%s: %d %s", tc.op, w.Code, w.Body.String())
		}
		req := <-got
		if req.Version != 1 || req.Principal != "trusted" || req.Op != tc.op || req.RunID != tc.run {
			t.Fatalf("incorrect request: %+v", req)
		}
	}
	w := httptest.NewRecorder()
	g.ServeHTTP(w, httptest.NewRequest("GET", "/v1/runtime", nil))
	if w.Code != 401 {
		t.Fatal(w.Code)
	}
	r := httptest.NewRequest("POST", "/v1/runs/r/confirm", strings.NewReader(`{"approved":null,"snapshot_fingerprint":"x","sequence":1}`))
	r.Header.Set("Authorization", "Bearer secret")
	w = httptest.NewRecorder()
	g.ServeHTTP(w, r)
	if w.Code != 400 {
		t.Fatal(w.Code)
	}
}
func TestEventsFixtureGap(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("..", "..", "tests", "fixtures", "embodied", "events.ndjson"))
	if err != nil {
		t.Fatal(err)
	}
	lines := bytes.Split(bytes.TrimSpace(raw), []byte("\n"))
	if len(lines) != 4 {
		t.Fatal("unexpected fixture")
	}
	path := backend(t, func(conn net.Conn, req request) {
		if req.Op == "snapshot" {
			_, _ = io.WriteString(conn, "{\"type\":\"result\",\"data\":{\"sequence\":3}}\n")
			return
		}
		_, _ = io.WriteString(conn, "{\"type\":\"snapshot\",\"data\":{\"sequence\":0}}\n")
		for _, line := range lines {
			_, _ = fmt.Fprintf(conn, "{\"type\":\"event\",\"data\":%s}\n", line)
		}
	})
	server := httptest.NewServer(&gateway{socket: path, principal: "p", token: "s"})
	defer server.Close()
	req, _ := http.NewRequest("GET", server.URL+"/v1/runs/run-1/events", nil)
	req.Header.Set("Authorization", "Bearer s")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(resp.Body)
	if err != nil {
		t.Fatal(err)
	}
	text := string(body)
	for _, expected := range []string{"event: snapshot\nid: 0", "event: event\nid: 1", "event: event\nid: 2", "event: snapshot\nid: 3", "event: event\nid: 4", "event: event\nid: 5"} {
		if !strings.Contains(text, expected) {
			t.Fatalf("missing %q in %s", expected, text)
		}
	}
}
func TestProviderCancellationAndModelWire(t *testing.T) {
	started := make(chan struct{})
	canceled := make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.Copy(io.Discard, r.Body)
		close(started)
		<-r.Context().Done()
		close(canceled)
	}))
	defer server.Close()
	listener, err := modelListener(socketPath(t, "model.sock"))
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	go func() { _ = serveModel(listener, &httpProvider{endpoint: server.URL}) }()
	conn, err := net.Dial("unix", listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	_, _ = io.WriteString(conn, "{\"version\":1,\"body\":{}}\n")
	select {
	case <-started:
	case <-time.After(5 * time.Second):
		t.Fatal("provider was not called")
	}
	_ = conn.Close()
	select {
	case <-canceled:
	case <-time.After(5 * time.Second):
		t.Fatal("provider was not canceled")
	}
}
func TestContextCancellationClosesBackend(t *testing.T) {
	closed := make(chan struct{})
	path := backend(t, func(conn net.Conn, req request) { _, _ = bufio.NewReader(conn).ReadByte(); close(closed) })
	g := &gateway{socket: path, principal: "p", token: "s"}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() { _, _ = g.call(ctx, request{Op: "runtime"}); close(done) }()
	time.Sleep(50 * time.Millisecond)
	cancel()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("call did not cancel")
	}
	select {
	case <-closed:
	case <-time.After(5 * time.Second):
		t.Fatal("backend remained open")
	}
}

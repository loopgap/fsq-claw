package main

import (
	"bufio"
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"
)

const maxFrame = 1 << 20
const maxRequest = 256 << 10
const requestTimeout = 30 * time.Second
const writeTimeout = 10 * time.Second

type request struct {
	Version   int             `json:"version"`
	Principal string          `json:"principal"`
	Op        string          `json:"op"`
	RunID     string          `json:"run_id,omitempty"`
	Body      json.RawMessage `json:"body"`
}
type response struct {
	Type string          `json:"type"`
	Data json.RawMessage `json:"data"`
}
type gateway struct{ socket, principal, token string }

func (g *gateway) connect(ctx context.Context, req request) (net.Conn, *bufio.Scanner, func(), error) {
	conn, err := (&net.Dialer{}).DialContext(ctx, "unix", g.socket)
	if err != nil {
		return nil, nil, nil, err
	}
	stop := context.AfterFunc(ctx, func() { _ = conn.Close() })
	closeConn := func() { stop(); _ = conn.Close() }
	req.Version, req.Principal = 1, g.principal
	if req.Body == nil {
		req.Body = json.RawMessage("null")
	}
	data, err := json.Marshal(req)
	if err == nil && len(data) >= maxRequest {
		err = errors.New("request frame too large")
	}
	if err == nil {
		err = conn.SetWriteDeadline(time.Now().Add(writeTimeout))
	}
	if err == nil {
		_, err = conn.Write(append(data, '\n'))
	}
	if err != nil {
		closeConn()
		return nil, nil, nil, err
	}
	scanner := bufio.NewScanner(conn)
	scanner.Buffer(make([]byte, 4096), maxFrame)
	return conn, scanner, closeConn, nil
}
func readResponse(s *bufio.Scanner) (response, error) {
	if !s.Scan() {
		if err := s.Err(); err != nil {
			return response{}, err
		}
		return response{}, io.ErrUnexpectedEOF
	}
	var reply response
	if err := json.Unmarshal(s.Bytes(), &reply); err != nil || !json.Valid(reply.Data) {
		return response{}, errors.New("invalid backend response")
	}
	return reply, nil
}
func (g *gateway) call(ctx context.Context, req request) (response, error) {
	ctx, cancel := context.WithTimeout(ctx, requestTimeout)
	defer cancel()
	_, scanner, closeConn, err := g.connect(ctx, req)
	if err != nil {
		return response{}, err
	}
	defer closeConn()
	return readResponse(scanner)
}
func failure(w http.ResponseWriter, status int, code, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{"code": code, "message": message, "retryable": false, "recovery_required": false})
}
func (g *gateway) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	auth := r.Header.Get("Authorization")
	if !strings.HasPrefix(auth, "Bearer ") || subtle.ConstantTimeCompare([]byte(strings.TrimPrefix(auth, "Bearer ")), []byte(g.token)) != 1 {
		failure(w, http.StatusUnauthorized, "unauthorized", "invalid bearer token")
		return
	}
	path := strings.Split(strings.Trim(r.URL.Path, "/"), "/")
	var req request
	switch {
	case r.Method == "GET" && r.URL.Path == "/v1/runtime":
		req.Op = "runtime"
	case r.Method == "POST" && r.URL.Path == "/v1/runs":
		req.Op = "start"
	case len(path) >= 3 && len(path) <= 4 && path[0] == "v1" && path[1] == "runs" && path[2] != "":
		req.RunID = path[2]
		if len(path) == 3 && r.Method == "GET" {
			req.Op = "snapshot"
		} else if len(path) == 4 {
			switch {
			case r.Method == "GET" && path[3] == "events":
				req.Op = "events"
			case r.Method == "POST" && (path[3] == "confirm" || path[3] == "cancel" || path[3] == "ack"):
				req.Op = path[3]
			}
		}
	}
	if req.Op == "" {
		failure(w, http.StatusNotFound, "not_found", "unknown endpoint")
		return
	}
	if req.Op == "start" || req.Op == "confirm" || req.Op == "cancel" {
		raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxRequest))
		if err != nil || !validBody(req.Op, raw) {
			failure(w, http.StatusBadRequest, "invalid_request", "invalid request body")
			return
		}
		req.Body = raw
	}
	if req.Op == "events" {
		g.events(w, r, req)
		return
	}
	reply, err := g.call(r.Context(), req)
	if err != nil {
		failure(w, http.StatusBadGateway, "unavailable", "runtime unavailable")
		return
	}
	if reply.Type != "result" && reply.Type != "error" {
		failure(w, http.StatusBadGateway, "invalid_response", "invalid runtime response")
		return
	}
	w.Header().Set("Content-Type", "application/json")
	if reply.Type == "error" {
		w.WriteHeader(http.StatusBadGateway)
	}
	_, _ = w.Write(reply.Data)
}
func validBody(op string, raw []byte) bool {
	var fields map[string]json.RawMessage
	if json.Unmarshal(raw, &fields) != nil || fields == nil {
		return false
	}
	switch op {
	case "start":
		return true
	case "confirm":
		var approved bool
		var fingerprint string
		var sequence uint64
		return len(fields) == 3 && fields["approved"] != nil && string(fields["approved"]) != "null" && json.Unmarshal(fields["approved"], &approved) == nil && fields["snapshot_fingerprint"] != nil && json.Unmarshal(fields["snapshot_fingerprint"], &fingerprint) == nil && fingerprint != "" && fields["sequence"] != nil && string(fields["sequence"]) != "null" && json.Unmarshal(fields["sequence"], &sequence) == nil
	case "cancel":
		var reason string
		return len(fields) == 1 && fields["reason"] != nil && string(fields["reason"]) != "null" && json.Unmarshal(fields["reason"], &reason) == nil
	}
	return false
}
func sequence(data json.RawMessage) (uint64, bool) {
	var v struct {
		Sequence *uint64 `json:"sequence"`
	}
	if json.Unmarshal(data, &v) != nil || v.Sequence == nil {
		return 0, false
	}
	return *v.Sequence, true
}
func emit(w http.ResponseWriter, typ string, data json.RawMessage, seq uint64) error {
	controller := http.NewResponseController(w)
	if err := controller.SetWriteDeadline(time.Now().Add(writeTimeout)); err != nil {
		return err
	}
	if _, err := fmt.Fprintf(w, "event: %s\nid: %d\ndata: %s\n\n", typ, seq, data); err != nil {
		return err
	}
	return controller.Flush()
}
func (g *gateway) events(w http.ResponseWriter, r *http.Request, req request) {
	conn, scanner, closeConn, err := g.connect(r.Context(), req)
	if err != nil {
		failure(w, http.StatusBadGateway, "unavailable", "runtime unavailable")
		return
	}
	defer closeConn()
	_ = conn.SetReadDeadline(time.Now().Add(requestTimeout))
	first, err := readResponse(scanner)
	_ = conn.SetReadDeadline(time.Time{})
	if err != nil || first.Type != "snapshot" {
		failure(w, http.StatusBadGateway, "invalid_response", "missing initial snapshot")
		return
	}
	last, ok := sequence(first.Data)
	if !ok {
		failure(w, http.StatusBadGateway, "invalid_response", "invalid snapshot sequence")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	if emit(w, "snapshot", first.Data, last) != nil {
		return
	}
	for {
		reply, err := readResponse(scanner)
		if err != nil {
			return
		}
		seq, ok := sequence(reply.Data)
		if !ok {
			return
		}
		if reply.Type == "snapshot" {
			if seq < last {
				return
			}
			last = seq
			if emit(w, "snapshot", reply.Data, seq) != nil {
				return
			}
			continue
		}
		if reply.Type != "event" {
			return
		}
		if seq <= last {
			continue
		}
		if seq-last != 1 {
			snapshot, err := g.call(r.Context(), request{Op: "snapshot", RunID: req.RunID})
			if err != nil || snapshot.Type != "result" {
				return
			}
			recovered, ok := sequence(snapshot.Data)
			if !ok || recovered < last || recovered < seq-1 {
				return
			}
			if emit(w, "snapshot", snapshot.Data, recovered) != nil {
				return
			}
			last = recovered
			if seq <= last {
				continue
			}
		}
		if emit(w, "event", reply.Data, seq) != nil {
			return
		}
		last = seq
	}
}
func main() {
	if err := run(); err != nil {
		log.Fatal(err)
	}
}

func run() error {
	socket, principal, token := os.Getenv("FSQ_GATEWAY_SOCKET"), os.Getenv("FSQ_GATEWAY_PRINCIPAL"), os.Getenv("FSQ_GATEWAY_TOKEN")
	if socket == "" || principal == "" || token == "" {
		return errors.New("FSQ_GATEWAY_SOCKET, FSQ_GATEWAY_PRINCIPAL and FSQ_GATEWAY_TOKEN are required")
	}
	modelSocket, modelURL := os.Getenv("FSQ_GATEWAY_MODEL_SOCKET"), os.Getenv("FSQ_GATEWAY_MODEL_URL")
	if (modelSocket == "") != (modelURL == "") {
		return errors.New("FSQ_GATEWAY_MODEL_SOCKET and FSQ_GATEWAY_MODEL_URL must be configured together")
	}
	if modelSocket != "" {
		listener, err := modelListener(modelSocket)
		if err != nil {
			return err
		}
		defer listener.Close()
		go func() {
			if err := serveModel(listener, &httpProvider{endpoint: modelURL, token: os.Getenv("FSQ_GATEWAY_MODEL_TOKEN")}); err != nil && !errors.Is(err, net.ErrClosed) {
				log.Printf("model socket stopped: %v", err)
			}
		}()
	}
	addr := os.Getenv("FSQ_GATEWAY_LISTEN")
	if addr == "" {
		addr = "127.0.0.1:8080"
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	server := &http.Server{
		Addr: addr, Handler: &gateway{socket: socket, principal: principal, token: token},
		ReadHeaderTimeout: 5 * time.Second, ReadTimeout: requestTimeout, IdleTimeout: 60 * time.Second,
		MaxHeaderBytes: 16 << 10, BaseContext: func(net.Listener) context.Context { return ctx },
	}
	done := make(chan error, 1)
	go func() {
		<-ctx.Done()
		shutdown, cancel := context.WithTimeout(context.Background(), writeTimeout)
		defer cancel()
		done <- server.Shutdown(shutdown)
	}()
	if err := server.ListenAndServe(); !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	return <-done
}

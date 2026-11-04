package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"time"
)

func serveModel(listener net.Listener, provider Provider) error {
	active := make(chan struct{}, 8)
	for {
		conn, err := listener.Accept()
		if err != nil {
			return err
		}
		select {
		case active <- struct{}{}:
			go func() {
				defer func() { <-active }()
				handleModel(conn, provider)
			}()
		default:
			_ = conn.Close()
		}
	}
}
func handleModel(conn net.Conn, provider Provider) {
	defer conn.Close()
	_ = conn.SetReadDeadline(time.Now().Add(requestTimeout))
	scanner := bufio.NewScanner(conn)
	scanner.Buffer(make([]byte, 4096), maxFrame)
	if !scanner.Scan() {
		return
	}
	var req struct {
		Version int             `json:"version"`
		Body    json.RawMessage `json:"body"`
	}
	if json.Unmarshal(scanner.Bytes(), &req) != nil || req.Version != 1 || len(req.Body) == 0 || string(req.Body) == "null" || !json.Valid(req.Body) {
		return
	}
	_ = conn.SetReadDeadline(time.Time{})
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go func() { var extra [1]byte; _, _ = conn.Read(extra[:]); cancel() }()
	data, err := provider.Complete(ctx, req.Body)
	var reply response
	if err != nil || !json.Valid(data) {
		reply = response{Type: "error", Data: json.RawMessage(`{"code":"unavailable","message":"provider unavailable","retryable":true,"recovery_required":false}`)}
	} else {
		reply = response{Type: "result", Data: data}
	}
	_ = conn.SetWriteDeadline(time.Now().Add(writeTimeout))
	_ = json.NewEncoder(conn).Encode(reply)
}
func modelListener(path string) (net.Listener, error) {
	if runtime.GOOS != "windows" {
		parent, err := os.Stat(filepath.Dir(path))
		if err != nil {
			return nil, err
		}
		if !parent.IsDir() || parent.Mode().Perm()&0077 != 0 {
			return nil, errors.New("model socket directory must be private (mode 0700)")
		}
	}
	if _, err := os.Lstat(path); err == nil {
		return nil, errors.New("model socket path already exists")
	} else if !os.IsNotExist(err) {
		return nil, err
	}
	listener, err := net.Listen("unix", path)
	if err != nil {
		return nil, err
	}
	if err = os.Chmod(path, 0600); err != nil {
		_ = listener.Close()
		return nil, err
	}
	return listener, nil
}

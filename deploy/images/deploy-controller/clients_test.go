package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

func digestOf(b []byte) string {
	s := sha256.Sum256(b)
	return "sha256:" + hex.EncodeToString(s[:])
}

// fakeGHCR serves one image index (amd64 image plus an attestation manifest) under tag cNew.
func fakeGHCR(t *testing.T, revision string, tamper bool) (*httptest.Server, string) {
	t.Helper()
	cfg, _ := json.Marshal(map[string]any{"config": map[string]any{"Labels": map[string]string{"org.opencontainers.image.revision": revision}}})
	man, _ := json.Marshal(map[string]any{"mediaType": "application/vnd.oci.image.manifest.v1+json", "config": map[string]string{"digest": digestOf(cfg)}})
	att, _ := json.Marshal(map[string]any{"mediaType": "application/vnd.oci.image.manifest.v1+json", "config": map[string]string{"digest": digestOf([]byte("x"))}})
	idx, _ := json.Marshal(map[string]any{"mediaType": "application/vnd.oci.image.index.v1+json", "manifests": []map[string]any{
		{"digest": digestOf(att), "platform": map[string]string{"os": "unknown", "architecture": "unknown"}},
		{"digest": digestOf(man), "platform": map[string]string{"os": "linux", "architecture": "amd64"}},
	}})
	blobs := map[string][]byte{digestOf(cfg): cfg, digestOf(man): man, digestOf(att): att, digestOf(idx): idx}
	if tamper {
		blobs[digestOf(cfg)] = []byte(`{"config":{"Labels":{"org.opencontainers.image.revision":"` + cNew + `"}}}`)
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.URL.Path == "/token":
			if r.URL.Query().Get("scope") != "repository:nemecec/ruum-server:pull" {
				http.Error(w, "scope", 400)
				return
			}
			_, _ = w.Write([]byte(`{"token":"t0k"}`))
			return
		case r.Header.Get("Authorization") != "Bearer t0k":
			http.Error(w, "auth", 401)
			return
		case r.URL.Path == "/v2/nemecec/ruum-server/manifests/"+cNew && r.Method == http.MethodHead:
			w.Header().Set("Docker-Content-Digest", digestOf(idx))
			return
		}
		for _, kind := range []string{"manifests", "blobs"} {
			if d, ok := strings.CutPrefix(r.URL.Path, "/v2/nemecec/ruum-server/"+kind+"/"); ok {
				if b, ok := blobs[d]; ok {
					_, _ = w.Write(b)
					return
				}
			}
		}
		http.NotFound(w, r)
	}))
	t.Cleanup(srv.Close)
	return srv, digestOf(idx)
}

func TestGHCRTagAndRevision(t *testing.T) {
	srv, d := fakeGHCR(t, cNew, false)
	g := GHCR{Base: srv.URL, HTTP: srv.Client()}
	got, err := g.TagDigest(context.Background(), "nemecec/ruum-server", cNew)
	if err != nil || got != d {
		t.Fatalf("TagDigest = %q, %v; want %q", got, err, d)
	}
	if _, err := g.TagDigest(context.Background(), "nemecec/ruum-server", cOld); err == nil {
		t.Fatal("a missing tag gave a digest")
	}
	rev, err := g.Revision(context.Background(), "ghcr.io/nemecec/ruum-server@"+d)
	if err != nil || rev != cNew {
		t.Fatalf("Revision = %q, %v", rev, err)
	}
}

func TestGHCRRefusesContentThatDoesNotMatchItsDigest(t *testing.T) {
	srv, d := fakeGHCR(t, cSide, true)
	g := GHCR{Base: srv.URL, HTTP: srv.Client()}
	if rev, err := g.Revision(context.Background(), "ghcr.io/nemecec/ruum-server@"+d); err == nil {
		t.Fatalf("a changed config blob was accepted (revision %q)", rev)
	}
}

func TestGitHubCompareAndContents(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("User-Agent") == "" {
			http.Error(w, "ua", 403)
			return
		}
		switch r.URL.Path {
		case "/repos/nemecec/ruum-server/compare/" + cLive + "..." + cNew:
			_, _ = w.Write([]byte(`{"status":"ahead","files":[{"filename":"a.rs"},{"filename":"migrations/0042_x.sql","previous_filename":"migrations/old.sql"}]}`))
		case "/repos/nemecec/ruum-server/compare/" + cSide + "...main":
			_, _ = w.Write([]byte(`{"status":"diverged","files":[]}`))
		case "/repos/nemecec/ruum-server/compare/" + cOld + "...main":
			_, _ = w.Write([]byte(`{"status":"weird"}`))
		case "/repos/nemecec/ruum-server/contents/crates/ruum-server/src/migrate.rs":
			if r.URL.Query().Get("ref") == cNew {
				_, _ = w.Write([]byte(`{"type":"file"}`))
				return
			}
			http.NotFound(w, r)
		default:
			http.Error(w, "boom", 500)
		}
	}))
	defer srv.Close()
	g := GitHub{Base: srv.URL, Repo: "nemecec/ruum-server", HTTP: srv.Client()}
	ctx := context.Background()
	c, err := g.Compare(ctx, cLive, cNew)
	if err != nil || c.Status != "ahead" || len(c.Files) != 3 || c.Truncated {
		t.Fatalf("compare = %+v, %v", c, err)
	}
	if c, err := g.Compare(ctx, cSide, "main"); err != nil || c.Status != "diverged" {
		t.Fatalf("compare side = %+v, %v", c, err)
	}
	if _, err := g.Compare(ctx, cOld, "main"); err == nil {
		t.Fatal("an unknown status was accepted")
	}
	if ok, err := g.HasFile(ctx, cNew, "crates/ruum-server/src/migrate.rs"); !ok || err != nil {
		t.Fatalf("HasFile(new) = %v, %v", ok, err)
	}
	if ok, err := g.HasFile(ctx, cPre, "crates/ruum-server/src/migrate.rs"); ok || err != nil {
		t.Fatalf("HasFile(pre) = %v, %v", ok, err)
	}
	if _, err := g.HasFile(ctx, cNew, "other"); err == nil {
		t.Fatal("a server error was taken as an answer")
	}
}

// writeScript writes an executable shell script.
func writeScript(t *testing.T, body string) string {
	t.Helper()
	p := filepath.Join(t.TempDir(), "script")
	if err := os.WriteFile(p, []byte("#!/bin/sh\n"+body), 0o755); err != nil {
		t.Fatal(err)
	}
	return p
}

func TestCosignArgumentsAndRefusal(t *testing.T) {
	dir := t.TempDir()
	args := filepath.Join(dir, "args")
	ok := writeScript(t, `printf '%s\n' "$@" >`+args+"\nexit 0\n")
	ref := srv(dSrv)
	if err := (Cosign{Path: ok}).Verify(context.Background(), ref); err != nil {
		t.Fatal(err)
	}
	got, _ := os.ReadFile(args)
	want := strings.Join([]string{"verify-attestation", ref, "--type", provenanceType,
		"--certificate-oidc-issuer", provenanceIssuer, "--certificate-identity", provenanceIdentity}, "\n") + "\n"
	if string(got) != want {
		t.Fatalf("cosign args:\n%s\nwant:\n%s", got, want)
	}
	if !strings.HasSuffix(provenanceIdentity, "/.github/workflows/images.yml@refs/heads/main") {
		t.Fatal("the signer is not images.yml on refs/heads/main")
	}
	unsigned := writeScript(t, "echo 'Error: no matching attestations' >&2\nexit 1\n")
	if err := (Cosign{Path: unsigned}).Verify(context.Background(), ref); err == nil || !strings.Contains(err.Error(), "no matching attestations") {
		t.Fatalf("an unsigned image passed: %v", err)
	}
	if err := (Cosign{Path: ok}).Verify(context.Background(), "docker.io/library/busybox@"+dSrv); err == nil {
		t.Fatal("cosign was asked about a foreign image")
	}
}

func TestScriptRunStreamsLinesAndExitStatus(t *testing.T) {
	p := writeScript(t, "echo \"in-cluster=$RUUM_DEPLOY_IN_CLUSTER args=$*\"\necho err >&2\nexit 3\n")
	var lines []string
	err := Script{Path: p, Env: []string{"RUUM_DEPLOY_IN_CLUSTER=1"}}.Run(context.Background(), []string{"a", "b"}, func(l string) { lines = append(lines, l) })
	if err == nil {
		t.Fatal("exit 3 was not an error")
	}
	if strings.Join(lines, "|") != "in-cluster=1 args=a b|err" {
		t.Fatalf("lines %q", lines)
	}
}

// List reads the requests in pages (review of O-34, change 1: large requests never make one
// answer too large).
func TestRequestsListPages(t *testing.T) {
	var queries []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		queries = append(queries, r.URL.RawQuery)
		if r.URL.Query().Get("labelSelector") != requestLabel+"=true" || r.URL.Query().Get("limit") != strconv.Itoa(listPage) {
			http.Error(w, "bad query", http.StatusBadRequest)
			return
		}
		switch r.URL.Query().Get("continue") {
		case "":
			_, _ = w.Write([]byte(`{"metadata":{"continue":"p2"},"items":[{"metadata":{"name":"a"}}]}`))
		case "p2":
			_, _ = w.Write([]byte(`{"metadata":{},"items":[{"metadata":{"name":"b"}},{"metadata":{"name":"c"}}]}`))
		default:
			http.Error(w, "bad continue", http.StatusBadRequest)
		}
	}))
	defer srv.Close()
	items, err := Requests{Kube: &Kube{Base: srv.URL, HTTP: srv.Client()}, Namespace: "ruum-deploy"}.List(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(items) != 3 || items[0].Metadata.Name != "a" || items[2].Metadata.Name != "c" || len(queries) != 2 {
		t.Fatalf("items %v, queries %v", items, queries)
	}
}

// childPID waits for the process ID that a test script writes.
func childPID(t *testing.T, file string) int {
	t.Helper()
	for range 500 {
		b, _ := os.ReadFile(file)
		if pid, err := strconv.Atoi(strings.TrimSpace(string(b))); err == nil && strings.HasSuffix(string(b), "\n") {
			return pid
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("the script did not start its child")
	return 0
}

// ended waits a moment until the process is gone (its new parent may still have to reap it).
func ended(pid int) bool {
	for range 200 {
		if syscall.Kill(pid, 0) != nil {
			return true
		}
		time.Sleep(10 * time.Millisecond)
	}
	return false
}

// A deploy that runs out of time stops with all that it started: first with SIGTERM, so that helm
// can go back, then, after the grace, with SIGKILL.
func TestScriptRunStopsWhatTheScriptStarted(t *testing.T) {
	for name, tc := range map[string]struct {
		child string
		grace time.Duration
		says  string
	}{
		"stops on SIGTERM":    {`trap 'sleep 0.3; echo went back; exit 1' TERM; echo $$ >"$PIDFILE"; while :; do sleep 0.05; done`, 20 * time.Second, "went back"},
		"does not on SIGTERM": {`trap '' TERM; echo $$ >"$PIDFILE"; while :; do sleep 0.05; done`, 200 * time.Millisecond, ""},
	} {
		pidFile := filepath.Join(t.TempDir(), "pid")
		child := writeScript(t, tc.child+"\n")
		p := writeScript(t, child+"\necho not reached\n")
		ctx, cancel := context.WithCancel(context.Background())
		var lines []string
		done := make(chan error, 1)
		go func() {
			done <- Script{Path: p, Env: []string{"PIDFILE=" + pidFile}, StopGrace: tc.grace}.Run(ctx, nil, func(l string) { lines = append(lines, l) })
		}()
		pid := childPID(t, pidFile)
		cancel()
		select {
		case err := <-done:
			if !errors.Is(err, context.Canceled) {
				t.Errorf("%s: error %v", name, err)
			}
		case <-time.After(15 * time.Second):
			t.Fatalf("%s: Run did not return", name)
		}
		if !ended(pid) {
			_ = syscall.Kill(pid, syscall.SIGKILL)
			t.Errorf("%s: the child goes on after Run returned", name)
		}
		if got := strings.Join(lines, "|"); !strings.Contains(got, tc.says) || strings.Contains(got, "not reached") {
			t.Errorf("%s: lines %q", name, got)
		}
	}
}

// What the script leaves in the background ends with it, also when it holds the output open.
func TestScriptRunLeavesNothingInTheBackground(t *testing.T) {
	pidFile := filepath.Join(t.TempDir(), "pid")
	p := writeScript(t, "sleep 60 &\necho $! >\"$PIDFILE\"\necho done\n")
	start := time.Now()
	var lines []string
	err := Script{Path: p, Env: []string{"PIDFILE=" + pidFile}}.Run(context.Background(), nil, func(l string) { lines = append(lines, l) })
	if err != nil || strings.Join(lines, "|") != "done" || time.Since(start) > 8*time.Second {
		t.Fatalf("%v, lines %q after %s", err, lines, time.Since(start))
	}
	if pid := childPID(t, pidFile); !ended(pid) {
		_ = syscall.Kill(pid, syscall.SIGKILL)
		t.Fatal("the background process goes on")
	}
}

func TestScriptRunWithoutAScriptIsAnError(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := (Script{Path: writeScript(t, "echo x\n")}).Run(ctx, nil, func(string) { t.Error("it ran") }); !errors.Is(err, context.Canceled) {
		t.Fatalf("error %v", err)
	}
	t.Setenv("PATH", t.TempDir())
	if err := (Script{Path: "x"}).Run(context.Background(), nil, func(string) {}); err == nil {
		t.Fatal("no error without bash")
	}
}

// A line that is too long is cut at a word, and the lines after it still come.
func TestReadLinesGoesOnAfterALongLine(t *testing.T) {
	long := strings.Repeat("word ", maxLine/5) + "postgres://ruum:hunter2" + strings.Repeat("x", maxLine/2) + "@pg/ruum"
	var lines []string
	readLines(strings.NewReader("first\n"+long+"\n\nfinal error\r\n"+strings.Repeat("y", maxLine+1)+"\nno newline"), func(l string) { lines = append(lines, l) })
	if len(lines) != 6 || lines[0] != "first" || lines[2] != "" || lines[3] != "final error" || lines[4] != "[cut]" || lines[5] != "no newline" {
		t.Fatalf("%d lines", len(lines))
	}
	if !strings.HasSuffix(lines[1], "word [cut]") || strings.Contains(lines[1], "postgres") || len(lines[1]) > maxLine+10 {
		t.Fatalf("the long line ends with %q", lines[1][len(lines[1])-40:])
	}
}

func TestKubeAnswersThatPassAndThatStay(t *testing.T) {
	code := 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { http.Error(w, "x", code) }))
	r := Requests{Kube: &Kube{Base: srv.URL, HTTP: srv.Client()}, Namespace: "ruum-deploy"}
	for c, want := range map[int]bool{401: true, 403: false, 404: false, 409: true, 422: false, 429: true, 500: true, 503: true} {
		code = c
		if _, err := r.Get(context.Background(), "a"); err == nil || passing(err) != want {
			t.Errorf("HTTP %d: passing(%v), want %v", c, err, want)
		}
	}
	srv.Close()
	if _, err := r.Get(context.Background(), "a"); !passing(err) {
		t.Errorf("no answer: %v", err)
	}
}

// A pod runs until its end, or until its time to stop has ended (a dead node never says so).
func TestPodRuns(t *testing.T) {
	at := func(d time.Duration) string { return time.Now().Add(d).UTC().Format(time.RFC3339) }
	body, code := "", 200
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet || r.URL.Path != "/api/v1/namespaces/ruum-deploy/pods/p" {
			http.Error(w, "bad path", http.StatusBadRequest)
			return
		}
		w.WriteHeader(code)
		_, _ = w.Write([]byte(body))
	}))
	defer srv.Close()
	r := Requests{Kube: &Kube{Base: srv.URL, HTTP: srv.Client()}, Namespace: "ruum-deploy"}
	for name, tc := range map[string]struct {
		body string
		want bool
	}{
		"running":               {`{"metadata":{},"status":{"phase":"Running"}}`, true},
		"stopping":              {`{"metadata":{"deletionTimestamp":"` + at(time.Hour) + `"},"status":{"phase":"Running"}}`, true},
		"its time has ended":    {`{"metadata":{"deletionTimestamp":"` + at(-2*time.Minute) + `"},"status":{"phase":"Running"}}`, false},
		"evicted":               {`{"metadata":{},"status":{"phase":"Failed"}}`, false},
		"ended without a fault": {`{"metadata":{},"status":{"phase":"Succeeded"}}`, false},
	} {
		body = tc.body
		if got, err := r.Runs(context.Background(), "p"); err != nil || got != tc.want {
			t.Errorf("%s: %v, %v; want %v", name, got, err, tc.want)
		}
	}
	code, body = 404, ""
	if got, err := r.Runs(context.Background(), "p"); err != nil || got {
		t.Errorf("no such pod: %v, %v", got, err)
	}
	code = 503
	if _, err := r.Runs(context.Background(), "p"); err == nil {
		t.Error("an error of the server was taken as an answer")
	}
}

package main

import (
	"context"
	"os"
	"path/filepath"
	"strconv"
	"syscall"
	"testing"
	"time"
)

// The controller is PID 1 of its pod: what it killed must not stay as a zombie. Here the test
// process takes the orphans, as PID 1 does.
func TestScriptRunLeavesNoZombies(t *testing.T) {
	const prSetChildSubreaper = 36
	if _, _, e := syscall.RawSyscall(syscall.SYS_PRCTL, prSetChildSubreaper, 1, 0); e != 0 {
		t.Skipf("prctl: %v", e)
	}
	defer syscall.RawSyscall(syscall.SYS_PRCTL, prSetChildSubreaper, 0, 0)
	for name, stop := range map[string]bool{"normal end": false, "killed after the grace": true} {
		pidFile := filepath.Join(t.TempDir(), "pid")
		body := "(trap '' TERM; while :; do sleep 0.05; done) &\necho $! >\"$PIDFILE\"\n"
		if stop {
			body += "wait\n"
		}
		ctx, cancel := context.WithCancel(context.Background())
		done := make(chan error, 1)
		go func() {
			done <- Script{Path: writeScript(t, body), Env: []string{"PIDFILE=" + pidFile}, StopGrace: 200 * time.Millisecond}.Run(ctx, nil, func(string) {})
		}()
		pid := childPID(t, pidFile)
		if stop {
			cancel()
		}
		<-done
		cancel()
		if _, err := os.Stat("/proc/" + strconv.Itoa(pid)); err == nil {
			t.Errorf("%s: process %d is still there when Run returns", name, pid)
		}
	}
}

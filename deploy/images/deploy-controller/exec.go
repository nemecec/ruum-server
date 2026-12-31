package main

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"syscall"
	"time"
)

// The signer of the images: images.yml of this repository on refs/heads/main, through GitHub's
// OIDC issuer (Sigstore public good). The same as cosign_verify_provenance in ops/image-check.sh.
const (
	provenanceType     = "https://slsa.dev/provenance/v1"
	provenanceIssuer   = "https://token.actions.githubusercontent.com"
	provenanceIdentity = "https://github.com/nemecec/ruum-server/.github/workflows/images.yml@refs/heads/main"
)

// Cosign verifies the SLSA provenance attestation with the cosign binary of the image.
type Cosign struct{ Path string }

// Verify implements Provenance.
func (c Cosign) Verify(ctx context.Context, ref string) error {
	if !serverRE.MatchString(ref) && !edgeRE.MatchString(ref) {
		return fmt.Errorf("not a Ruum image by digest: %s", ref)
	}
	cmd := exec.CommandContext(ctx, c.Path, "verify-attestation", ref,
		"--type", provenanceType,
		"--certificate-oidc-issuer", provenanceIssuer,
		"--certificate-identity", provenanceIdentity)
	out, err := cmd.CombinedOutput()
	if err != nil {
		return fmt.Errorf("cosign: %v: %s", err, lastLine(string(out)))
	}
	return nil
}

func lastLine(s string) string {
	s = strings.TrimSpace(s)
	if i := strings.LastIndexByte(s, '\n'); i >= 0 {
		s = s[i+1:]
	}
	if len(s) > 300 {
		s = s[:300]
	}
	return s
}

// Script runs ops/deploy-chart.sh (the deploy lock, the live release check, the backup, the
// migration Job and helm upgrade) in this pod, with the controller's ServiceAccount.
type Script struct {
	Path string
	Env  []string
	// StopGrace: how long the script and what it started may take to stop after SIGTERM (helm
	// marks its release failed and goes back) before they are killed.
	StopGrace time.Duration
}

// maxLine is how much of one line of output is kept.
const maxLine = 1 << 20

// Run runs the script with args and calls line for every line of its output. The script and all
// that it starts (kubectl, helm) are one process group. When ctx ends, the whole group gets
// SIGTERM and, after StopGrace, SIGKILL. Nothing of the group runs any more when Run returns, so
// two deploys never change the cluster at the same time.
func (s Script) Run(ctx context.Context, args []string, line func(string)) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	r, w, err := os.Pipe()
	if err != nil {
		return err
	}
	defer r.Close()
	cmd := exec.Command("bash", append([]string{s.Path}, args...)...)
	cmd.Env = append(os.Environ(), s.Env...)
	cmd.Stdout = w
	cmd.Stderr = w
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	err = cmd.Start()
	w.Close()
	if err != nil {
		return err
	}
	read := make(chan struct{})
	go func() {
		defer close(read)
		readLines(r, line)
	}()
	exited := make(chan error, 1)
	go func() { exited <- cmd.Wait() }()

	group := cmd.Process.Pid
	select {
	case err = <-exited:
	case <-ctx.Done():
		s.stop(group, exited)
		err = fmt.Errorf("stopped before its end: %w", ctx.Err())
	}
	// A process that the script left in the background goes too.
	_ = syscall.Kill(-group, syscall.SIGKILL)
	reap(group, 2*time.Second)
	// Only a process that left the group could still hold the output open.
	select {
	case <-read:
	case <-time.After(10 * time.Second):
		r.Close()
		<-read
	}
	return err
}

// stop ends the process group: SIGTERM, then SIGKILL after StopGrace. It returns when the script
// has exited and the group is empty, or was killed.
func (s Script) stop(group int, exited <-chan error) {
	_ = syscall.Kill(-group, syscall.SIGTERM)
	kill := time.After(s.StopGrace)
	tick := time.NewTicker(50 * time.Millisecond)
	defer tick.Stop()
	gone := false
	for {
		select {
		case <-exited:
			gone = true
			exited = nil
		case <-kill:
			_ = syscall.Kill(-group, syscall.SIGKILL)
			if !gone {
				<-exited
			}
			return
		case <-tick.C:
			if gone && groupEmpty(group) {
				return
			}
		}
	}
}

// reap waits at most wait until nothing of a killed group is left, not even as a zombie.
func reap(group int, wait time.Duration) {
	for end := time.Now().Add(wait); !groupEmpty(group) && time.Now().Before(end); {
		time.Sleep(10 * time.Millisecond)
	}
}

// groupEmpty says whether no process of the group is left. The controller is PID 1 of its pod, so
// the children of a script that exited become its own: it reaps them, or they would count as
// running for ever. Call it only after the script itself was waited for.
func groupEmpty(group int) bool {
	for {
		pid, err := syscall.Wait4(-group, nil, syscall.WNOHANG, nil)
		if errors.Is(err, syscall.EINTR) {
			continue
		}
		if pid <= 0 {
			break
		}
	}
	return errors.Is(syscall.Kill(-group, 0), syscall.ESRCH)
}

// readLines calls line for every line of r until its end. A line longer than maxLine is cut, and
// the lines after it still come.
func readLines(r io.Reader, line func(string)) {
	br := bufio.NewReaderSize(r, 64<<10)
	var buf []byte
	cut := false
	for {
		part, more, err := br.ReadLine()
		if err != nil {
			if len(buf) > 0 {
				line(endLine(buf, cut))
			}
			return
		}
		if room := maxLine - len(buf); len(part) > room {
			part, cut = part[:room], true
		}
		buf = append(buf, part...)
		if !more {
			line(endLine(buf, cut))
			buf, cut = buf[:0], false
		}
	}
}

// endLine is the text of a line. A cut line ends at its last whole word: half of a word could be
// a credential that the secret mask no longer knows.
func endLine(b []byte, cut bool) string {
	if !cut {
		return string(b)
	}
	return string(b[:bytes.LastIndexAny(b, " \t")+1]) + "[cut]"
}

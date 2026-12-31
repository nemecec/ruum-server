package main

import (
	"context"
	"errors"
	"io"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

// memStore is a Store in memory with resourceVersion checks, like the API server.
type memStore struct {
	mu    sync.Mutex
	items map[string]ConfigMap
	rv    int
}

func newStore() *memStore { return &memStore{items: map[string]ConfigMap{}} }

func clone(cm ConfigMap) ConfigMap {
	out := cm
	out.Metadata.Annotations = map[string]string{}
	for k, v := range cm.Metadata.Annotations {
		out.Metadata.Annotations[k] = v
	}
	out.Data = map[string]string{}
	for k, v := range cm.Data {
		out.Data[k] = v
	}
	return out
}

func (s *memStore) add(name string, created time.Time, data map[string]string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.rv++
	s.items[name] = ConfigMap{Metadata: ObjectMeta{
		Name: name, ResourceVersion: strconv.Itoa(s.rv), CreationTimestamp: created,
		Labels: map[string]string{requestLabel: "true"},
	}, Data: data}
}

func (s *memStore) List(context.Context) ([]ConfigMap, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	var out []ConfigMap
	for _, cm := range s.items {
		out = append(out, clone(cm))
	}
	return out, nil
}

func (s *memStore) Get(_ context.Context, name string) (ConfigMap, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cm, ok := s.items[name]
	if !ok {
		return ConfigMap{}, ErrNotFound
	}
	return clone(cm), nil
}

func (s *memStore) Update(_ context.Context, cm ConfigMap) (ConfigMap, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cur, ok := s.items[cm.Metadata.Name]
	if !ok {
		return ConfigMap{}, ErrNotFound
	}
	if cur.Metadata.ResourceVersion != cm.Metadata.ResourceVersion {
		return ConfigMap{}, ErrConflict
	}
	s.rv++
	cm = clone(cm)
	cm.Metadata.ResourceVersion = strconv.Itoa(s.rv)
	s.items[cm.Metadata.Name] = cm
	return clone(cm), nil
}

func (s *memStore) Delete(_ context.Context, name string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	delete(s.items, name)
	return nil
}

func (s *memStore) phase(name string) string {
	cm, _ := s.Get(context.Background(), name)
	return cm.Metadata.Annotations[annPhase]
}

// fakeDeployer records the runs and prints lines.
type fakeDeployer struct {
	runs  [][]string
	lines []string
	err   error
}

func (f *fakeDeployer) Run(_ context.Context, args []string, line func(string)) error {
	f.runs = append(f.runs, args)
	for _, l := range f.lines {
		line(l)
	}
	return f.err
}

var t0 = time.Date(2026, 11, 13, 12, 0, 0, 0, time.UTC)

func newController(s *memStore, d *fakeDeployer) *Controller {
	return &Controller{
		Store: s, Checker: world(), Deployer: d, Me: "deploy-controller-abc",
		MaxAge: 5 * time.Minute, Keep: 7 * 24 * time.Hour, Timeout: time.Hour, LogLines: 50, ProgressEvery: time.Millisecond,
		FinishFor: 5 * time.Second, RetryPause: time.Millisecond,
		Now: func() time.Time { return t0 }, Log: io.Discard,
	}
}

func data(r Request) map[string]string {
	d := map[string]string{"commit": r.Commit, "server": r.Server, "edge": r.Edge, "expectDeployed": r.ExpectDeployed}
	if r.Rollback != "" {
		d["rollback"] = r.Rollback
	}
	return d
}

// A failed migration Job: its reason reaches the request (backlog O-50: the deployer reads no
// pod log), as the tail of the Job's log with secret-looking values masked. A successful deploy
// keeps the Job's log out of the request (above).
func TestAFailedMigrationShowsItsReasonInTheRequest(t *testing.T) {
	lines := []string{"==> migration step ruum-migrate-111111111111-202611131200"}
	for i := range 120 {
		lines = append(lines, "migrate| applying step "+strconv.Itoa(i))
	}
	lines = append(lines,
		"migrate| error: migration 0042 failed: column \"plan\" does not exist",
		"migrate| connecting to postgres://ruum:s3cret@pg-rw.data:5432/ruum password=hunter2 token: abcd",
		"migrate| key AAAAAAAAAABBBBBBBBBBCCCCCCCCCCDDDDDDDDDDEEEE",
		"error: the migration step ruum-migrate-111111111111-202611131200 did not succeed (0/1)",
	)
	s, d := newStore(), &fakeDeployer{lines: lines, err: errors.New("exit status 1")}
	s.add("release-m", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, d)
	c.LogLines = 300
	if err := c.Reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	cm, _ := s.Get(context.Background(), "release-m")
	log := cm.Data[keyLog]
	if cm.Metadata.Annotations[annPhase] != PhaseFailed {
		t.Fatalf("phase %v", cm.Metadata.Annotations)
	}
	if !strings.Contains(log, `migration 0042 failed: column "plan" does not exist`) || !strings.Contains(log, "did not succeed") {
		t.Fatalf("the reason is not in the request: %q", log)
	}
	for _, secret := range []string{"s3cret", "hunter2", "abcd", "AAAAAAAAAABBBBBBBBBB"} {
		if strings.Contains(log, secret) {
			t.Fatalf("%q reached the request: %q", secret, log)
		}
	}
	if got := strings.Count(log, "migrate| "); got != MigrateLines {
		t.Fatalf("%d migration lines in the request, want the last %d", got, MigrateLines)
	}
	if strings.Contains(log, "applying step 0\n") {
		t.Fatalf("an old line of the Job's log is in the request")
	}
}

func TestControllerDeploysAnAcceptedRequest(t *testing.T) {
	s, d := newStore(), &fakeDeployer{lines: []string{
		"==> migration step ruum-migrate-111111111111-202611131200",
		"migrate| connecting to postgres://ruum:s3cret@pg-rw.data:5432/ruum",
		"error: postgres://ruum:s3cret@pg-rw.data:5432/ruum refused",
		"==> migrations are up to date; rolling update",
	}}
	s.add("release-a", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, d)
	if err := c.Reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(d.runs) != 1 || d.runs[0][0] != cNew || !slices.Contains(d.runs[0], "--backup") {
		t.Fatalf("runs %v", d.runs)
	}
	cm, _ := s.Get(context.Background(), "release-a")
	if cm.Metadata.Annotations[annPhase] != PhaseSucceeded || cm.Metadata.Annotations[annClaimedBy] != c.Me {
		t.Fatalf("annotations %v", cm.Metadata.Annotations)
	}
	log := cm.Data[keyLog]
	if strings.Contains(log, "migrate|") {
		t.Fatalf("the migration Job log reached the request: %q", log)
	}
	if strings.Contains(log, "s3cret") || !strings.Contains(log, "postgres://[redacted]@pg-rw.data") {
		t.Fatalf("credentials not masked: %q", log)
	}
	if !strings.Contains(log, "rolling update") || !strings.Contains(cm.Data[keyStatus], "deployed "+cNew) {
		t.Fatalf("status %q log %q", cm.Data[keyStatus], log)
	}
	// Nothing more to do.
	if err := c.Reconcile(context.Background()); err != nil || len(d.runs) != 1 {
		t.Fatalf("second reconcile: %v, runs %d", err, len(d.runs))
	}
}

func TestControllerRefusesWithoutRunning(t *testing.T) {
	cases := map[string]Request{
		"unsigned":     func() Request { r := req(cNew, cLive, ""); r.Server = srv(dBad); return r }(),
		"non-main":     req(cSide, cLive, ""),
		"older":        req(cOld, cLive, ""),
		"before-floor": req(cPre, "none", ""),
		"older-back":   req(cOld, cNew, RollbackOlder),
	}
	for name, r := range cases {
		s, d := newStore(), &fakeDeployer{}
		s.add(name, t0.Add(-time.Minute), data(r))
		if err := newController(s, d).Reconcile(context.Background()); err != nil {
			t.Fatal(err)
		}
		if len(d.runs) != 0 {
			t.Fatalf("%s: deployed %v", name, d.runs)
		}
		if p := s.phase(name); p != PhaseRefused {
			t.Fatalf("%s: phase %q, want Refused", name, p)
		}
	}
	// A signed digest that is not signed: the provenance check refuses it.
	s, d := newStore(), &fakeDeployer{}
	c := newController(s, d)
	r := req(cNew, cLive, "")
	delete(c.Checker.Provenance.(fakeProvenance).signed, r.Server)
	s.add("unsigned-tagged", t0.Add(-time.Minute), data(r))
	_ = c.Reconcile(context.Background())
	cm, _ := s.Get(context.Background(), "unsigned-tagged")
	if len(d.runs) != 0 || cm.Metadata.Annotations[annPhase] != PhaseRefused || !strings.Contains(cm.Data[keyStatus], "provenance") {
		t.Fatalf("runs %v, %v, status %q", d.runs, cm.Metadata.Annotations, cm.Data[keyStatus])
	}
}

func TestControllerRefusesAnExpiredRequest(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("old", t0.Add(-6*time.Minute), data(req(cNew, cLive, "")))
	if err := newController(s, d).Reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(d.runs) != 0 || s.phase("old") != PhaseRefused {
		t.Fatalf("runs %v phase %q", d.runs, s.phase("old"))
	}
}

func TestControllerTakesTheOldestFirstAndOneAtATime(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("b", t0.Add(-1*time.Minute), data(req(cNew, cLive, "")))
	s.add("a", t0.Add(-2*time.Minute), data(req(cLive, cOld, "")))
	c := newController(s, d)
	_ = c.Reconcile(context.Background())
	if len(d.runs) != 1 || d.runs[0][0] != cLive || s.phase("b") != "" {
		t.Fatalf("runs %v, b %q", d.runs, s.phase("b"))
	}
	_ = c.Reconcile(context.Background())
	if len(d.runs) != 2 || d.runs[1][0] != cNew {
		t.Fatalf("runs %v", d.runs)
	}
}

func TestControllerMarksAFailedDeploy(t *testing.T) {
	s, d := newStore(), &fakeDeployer{err: errors.New("exit status 1"), lines: []string{"deploy-chart: the migration step did not succeed"}}
	s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	_ = newController(s, d).Reconcile(context.Background())
	cm, _ := s.Get(context.Background(), "x")
	if cm.Metadata.Annotations[annPhase] != PhaseFailed || !strings.Contains(cm.Data[keyLog], "did not succeed") {
		t.Fatalf("%v %q", cm.Metadata.Annotations, cm.Data[keyLog])
	}
}

func TestControllerFailsRequestsOfAGonePod(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	cm, _ := s.Get(context.Background(), "x")
	cm.Metadata.Annotations = map[string]string{annPhase: PhaseRunning, annClaimedBy: "deploy-controller-old"}
	if _, err := s.Update(context.Background(), cm); err != nil {
		t.Fatal(err)
	}
	c := newController(s, d)
	if err := c.RecoverInterrupted(context.Background()); err != nil {
		t.Fatal(err)
	}
	if s.phase("x") != PhaseFailed {
		t.Fatalf("phase %q", s.phase("x"))
	}
	_ = c.Reconcile(context.Background())
	if len(d.runs) != 0 {
		t.Fatalf("an interrupted request ran again: %v", d.runs)
	}
}

func TestControllerSkipsARequestClaimedByAnother(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, d)
	c.Store = racingStore{s}
	if err := c.Reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(d.runs) != 0 {
		t.Fatalf("ran a request that another controller claimed: %v", d.runs)
	}
}

// racingStore: another controller claims every request between our List and Update.
type racingStore struct{ *memStore }

func (r racingStore) Update(ctx context.Context, cm ConfigMap) (ConfigMap, error) {
	cur, _ := r.memStore.Get(ctx, cm.Metadata.Name)
	cur.Metadata.Annotations[annPhase] = PhaseRunning
	cur.Metadata.Annotations[annClaimedBy] = "other"
	if _, err := r.memStore.Update(ctx, cur); err != nil {
		return ConfigMap{}, err
	}
	return r.memStore.Update(ctx, cm)
}

func TestControllerDeletesOldFinishedRequests(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("done", t0.Add(-8*24*time.Hour), data(req(cNew, cLive, "")))
	cm, _ := s.Get(context.Background(), "done")
	cm.Metadata.Annotations = map[string]string{annPhase: PhaseSucceeded}
	_, _ = s.Update(context.Background(), cm)
	_ = newController(s, d).Reconcile(context.Background())
	if _, err := s.Get(context.Background(), "done"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("the old request is still there: %v", err)
	}
}

func TestRedact(t *testing.T) {
	for in, want := range map[string]string{
		"dsn postgres://ruum:pw@pg:5432/ruum ok":  "dsn postgres://[redacted]@pg:5432/ruum ok",
		"https://user@example.com/x":              "https://[redacted]@example.com/x",
		"https://example.com/a@b":                 "https://example.com/a@b",
		"postgres://ruum:p/a@s/s@pg:5432/ruum ok": "postgres://[redacted]@pg:5432/ruum ok",
		"redis://:p/w@cache ok a@b":               "redis://[redacted]@cache ok a@b",
		"https://example.com:8080/a ok":           "https://example.com:8080/a ok",
		"no url here":                             "no url here",
	} {
		if got := redact(in); got != want {
			t.Errorf("redact(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestControllerSkipsARequestItCannotClaim(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("a-immutable", t0.Add(-2*time.Minute), data(req(cLive, cOld, "")))
	s.add("b-good", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, d)
	c.Store = immutableStore{s, "a-immutable"}
	if err := c.Reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(d.runs) != 1 || d.runs[0][0] != cNew {
		t.Fatalf("runs %v: the good request must run past the one that cannot be claimed", d.runs)
	}
}

// immutableStore refuses every update of one request (an immutable ConfigMap).
type immutableStore struct {
	*memStore
	name string
}

func (s immutableStore) Update(ctx context.Context, cm ConfigMap) (ConfigMap, error) {
	if cm.Metadata.Name == s.name {
		return ConfigMap{}, errors.New("HTTP 422: field is immutable")
	}
	return s.memStore.Update(ctx, cm)
}

// slowDeployer prints a line, then waits until the request shows it.
type slowDeployer struct {
	store *memStore
	name  string
	seen  bool
}

func (d *slowDeployer) Run(_ context.Context, _ []string, line func(string)) error {
	line("==> migration step ruum-migrate-x")
	for range 500 {
		cm, _ := d.store.Get(context.Background(), d.name)
		if strings.Contains(cm.Data[keyLog], "migration step") {
			d.seen = true
			return nil
		}
		time.Sleep(2 * time.Millisecond)
	}
	return nil
}

func TestControllerWritesProgressWhileADeployRuns(t *testing.T) {
	s := newStore()
	s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	d := &slowDeployer{store: s, name: "x"}
	c := newController(s, &fakeDeployer{})
	c.Deployer = d
	_ = c.Reconcile(context.Background())
	if !d.seen {
		t.Fatal("the request did not show the output while the deploy ran")
	}
}

// A request that the deployer created with a preset phase (or a claim in the name of this very
// pod) is never run, and it goes after Keep like every other request (review of O-34, change 1).
func TestControllerNeverRunsAPresetPhaseAndDeletesItAfterKeep(t *testing.T) {
	presets := map[string]map[string]string{
		"running-me":  {annPhase: PhaseRunning, annClaimedBy: "deploy-controller-abc"},
		"bogus":       {annPhase: "Bogus"},
		"claimed-me":  {annClaimedBy: "deploy-controller-abc", annPhase: PhaseRunning, annStarted: "2026-11-13T11:59:00Z"},
		"succeeded-x": {annPhase: PhaseSucceeded},
	}
	s, d := newStore(), &fakeDeployer{}
	for name, ann := range presets {
		s.add(name, t0.Add(-time.Minute), data(req(cNew, cLive, "")))
		cm, _ := s.Get(context.Background(), name)
		cm.Metadata.Annotations = ann
		if _, err := s.Update(context.Background(), cm); err != nil {
			t.Fatal(err)
		}
	}
	c := newController(s, d)
	if err := c.RecoverInterrupted(context.Background()); err != nil {
		t.Fatal(err)
	}
	for range 3 {
		if err := c.Reconcile(context.Background()); err != nil {
			t.Fatal(err)
		}
	}
	if len(d.runs) != 0 {
		t.Fatalf("a request with a preset phase ran: %v", d.runs)
	}
	if len(s.items) != len(presets) {
		t.Fatalf("a young request was deleted: %d left", len(s.items))
	}
	// A week and a bit later every one of them is gone.
	c.Now = func() time.Time { return t0.Add(c.Keep + time.Hour) }
	if err := c.Reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(s.items) != 0 || len(d.runs) != 0 {
		t.Fatalf("left %v, runs %v", s.items, d.runs)
	}
}

// A request that cannot be claimed (immutable) is deleted after Keep too (Kimi's note on O-34).
func TestControllerDeletesAnUnclaimableRequestAfterKeep(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("immutable", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, d)
	c.Store = immutableStore{s, "immutable"}
	_ = c.Reconcile(context.Background())
	if len(d.runs) != 0 || len(s.items) != 1 {
		t.Fatalf("runs %v, items %d", d.runs, len(s.items))
	}
	c.Now = func() time.Time { return t0.Add(c.Keep + time.Hour) }
	_ = c.Reconcile(context.Background())
	if len(s.items) != 0 {
		t.Fatal("the request that cannot be claimed is still there after Keep")
	}
}

func TestControllerKeepsOnlyTheNewestFinishedRequests(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	for i := range 5 {
		name := "done-" + strconv.Itoa(i)
		s.add(name, t0.Add(-time.Duration(10-i)*time.Hour), data(req(cNew, cLive, "")))
		cm, _ := s.Get(context.Background(), name)
		cm.Metadata.Annotations = map[string]string{annPhase: PhaseFailed}
		_, _ = s.Update(context.Background(), cm)
	}
	s.add("fresh", t0.Add(-time.Minute), nil) // no phase: not counted, refused for its fields
	c := newController(s, d)
	c.KeepCount = 2
	_ = c.Reconcile(context.Background())
	for _, gone := range []string{"done-0", "done-1", "done-2"} {
		if _, err := s.Get(context.Background(), gone); !errors.Is(err, ErrNotFound) {
			t.Fatalf("%s is still there", gone)
		}
	}
	for _, kept := range []string{"done-3", "done-4", "fresh"} {
		if _, err := s.Get(context.Background(), kept); err != nil {
			t.Fatalf("%s was deleted", kept)
		}
	}
}

func TestControllerNamesItsCommitInTheRequestLog(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, d)
	c.Commit = cLive
	_ = c.Reconcile(context.Background())
	cm, _ := s.Get(context.Background(), "x")
	if !strings.Contains(cm.Data[keyLog], "deploy controller of commit "+cLive) {
		t.Fatalf("log %q", cm.Data[keyLog])
	}
}

// cancellingDeployer stops the pod (cancels the controller's context) in the middle of a deploy.
type cancellingDeployer struct {
	cancel    context.CancelFunc
	cancelled bool
}

func (d *cancellingDeployer) Run(ctx context.Context, _ []string, line func(string)) error {
	d.cancel()
	time.Sleep(5 * time.Millisecond)
	d.cancelled = ctx.Err() != nil
	line("==> rolling update done")
	return ctx.Err()
}

// A stop of the pod (SIGTERM) lets the running deploy finish and writes its outcome, and takes no
// new request (review of O-34, change 3).
func TestControllerFinishesARunningDeployOnStop(t *testing.T) {
	s := newStore()
	s.add("a", t0.Add(-2*time.Minute), data(req(cNew, cLive, "")))
	s.add("b", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	ctx, cancel := context.WithCancel(context.Background())
	d := &cancellingDeployer{cancel: cancel}
	c := newController(s, &fakeDeployer{})
	c.Deployer = d
	if err := c.Reconcile(ctx); err != nil {
		t.Fatal(err)
	}
	if d.cancelled {
		t.Fatal("the stop cancelled the running deploy")
	}
	if p := s.phase("a"); p != PhaseSucceeded {
		t.Fatalf("phase of the running request %q, want Succeeded", p)
	}
	if err := c.Reconcile(ctx); err != nil {
		t.Fatal(err)
	}
	if p := s.phase("b"); p != "" {
		t.Fatalf("a new request was taken after the stop: %q", p)
	}
}

// The full secret mask (Kimi run 11, findings 1 and 2): bare key and *_key / *Key / api-key
// keys, whole values (quoted with spaces and escapes, or unquoted to the next space), the rest
// of the line when the value cannot be parsed for sure, bearer credentials, JWTs, long tokens.
func TestRedactSecrets(t *testing.T) {
	jwt := "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl"
	for in, want := range map[string]string{
		"key=abcd":                                   "key=[redacted]",
		`password="two words" next`:                  `password="[redacted]" next`,
		`token: 'a b' next`:                          `token: '[redacted]' next`,
		"API_KEY=sk_live_x1 more":                    "API_KEY=[redacted] more",
		"apiKey: zzz":                                "apiKey: [redacted]",
		"x-api-key: zzz":                             "x-api-key: [redacted]",
		"privateKey=zzz":                             "privateKey=[redacted]",
		"AWS_SECRET_ACCESS_KEY=zzz":                  "AWS_SECRET_ACCESS_KEY=[redacted]",
		"Authorization: Bearer abc.def":              "Authorization: [redacted]",
		"authorization: Basic dXNlcjpwYXNz":          "authorization: [redacted]",
		"sent Bearer abc123 upstream":                "sent Bearer [redacted] upstream",
		"jwt " + jwt + " end":                        "jwt [redacted] end",
		`{"password":"x y","user":"u"}`:              `{"password":"[redacted]","user":"u"}`,
		`password="a \" b" tail`:                     `password="[redacted]" tail`,
		`password="never closed tail`:                `password=[redacted]`,
		`{\"token\":\"a b\"} tail`:                   `{\"token\":[redacted]`,
		`secret: {"a": "b c"}`:                       `secret: [redacted]`,
		"monkey=banana keyboard=us":                  "monkey=banana keyboard=us",
		"xpassword=visible":                          "xpassword=visible",
		"PGPASSWORD=hunter2 psql":                    "PGPASSWORD=[redacted] psql",
		"KEY1=hunter2 next":                          "KEY1=[redacted] next",
		"token2: hunter2":                            "token2: [redacted]",
		"clientsecret=hunter2":                       "clientsecret=[redacted]",
		"sslpassword=hunter2 sslmode=require":        "sslpassword=[redacted] sslmode=require",
		"sslkey=hunter2 sslcert=hunter3":             "sslkey=[redacted] sslcert=[redacted]",
		"sent Basic dXNlcjpwYXNz upstream":           "sent Basic [redacted] upstream",
		"curl: basic dXNlcjpwYQ== refused":           "curl: basic [redacted] refused",
		"the basic check of sha256 failed":           "the basic check of sha256 failed",
		"postgres://ruum:p@ssword@pg:5432/ruum":      "postgres://[redacted]@pg:5432/ruum",
		"url https://h/?api_key=abc&x=1 ok":          "url https://h/?api_key=[redacted] ok",
		"postgres://ruum:pw@pg:5432/ruum":            "postgres://[redacted]@pg:5432/ruum",
		"image x@sha256:" + strings.Repeat("ab", 32): "image x@sha256:" + strings.Repeat("ab", 32),
		"k " + strings.Repeat("Q", 44):               "k [redacted]",
	} {
		if got := redactSecrets(in); got != want {
			t.Errorf("redactSecrets(%q) = %q, want %q", in, got, want)
		}
	}
	for in, want := range map[string]string{
		"Cookie: a=b; session=hunter2":                                           "Cookie: [redacted]",
		"set-cookie: sid=x; Path=/":                                              "set-cookie: [redacted]",
		`Authorization: Digest username="u", response="0123456789abcdef"`:        "Authorization: [redacted]",
		`Auth: Digest username="u", response="0123456789abcdef0123456789abcdef"`: "Auth: [redacted]",
		`Proxy-Authorization: Digest username="u", response="0123456789abcdef"`:  "Proxy-Authorization: [redacted]",
	} {
		if got := redactSecrets(in); got != want {
			t.Errorf("redactSecrets(%q) = %q, want %q", in, got, want)
		}
	}
	commit := strings.Repeat("1a", 20)
	if got := redactSecrets("t "+commit+"A", commit); got != "t [redacted]" {
		t.Errorf("a token that contains the commit was kept: %q", got)
	}
	if got := redactSecrets("deployed "+commit, commit); got != "deployed "+commit {
		t.Errorf("the request's commit was masked: %q", got)
	}
}

// A failed helm upgrade: helm's error and the warning events reach the request through the
// full secret mask, not only the URL mask (Kimi run 11, finding 1).
func TestAFailedHelmUpgradeMasksSecretsInTheRequest(t *testing.T) {
	long := "AAAAAAAAAABBBBBBBBBBCCCCCCCCCCDDDDDDDDDDEEEE"
	d := &fakeDeployer{lines: []string{
		"Error: UPGRADE FAILED: render: token=tok-visible-1 password=pw-visible-2",
		"==> warning events in ruum (the last 30):",
		`5s Warning Failed pod/ruum-1 Error: env API_KEY="key visible 3" key ` + long,
		"5s Warning Failed pod/ruum-2 Authorization: Bearer bearer-visible-4",
	}, err: errors.New("exit status 1 password=pw-visible-5")}
	s := newStore()
	s.add("release-h", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, d)
	if err := c.Reconcile(context.Background()); err != nil {
		t.Fatal(err)
	}
	cm, _ := s.Get(context.Background(), "release-h")
	if cm.Metadata.Annotations[annPhase] != PhaseFailed {
		t.Fatalf("phase %v", cm.Metadata.Annotations)
	}
	all := cm.Data[keyLog] + "\n" + cm.Data[keyStatus]
	if !strings.Contains(all, "UPGRADE FAILED") || !strings.Contains(all, "warning events") {
		t.Fatalf("the reason is not in the request: %q", all)
	}
	for _, secret := range []string{"tok-visible", "pw-visible", "key visible", "visible 3", "AAAAAAAAAABBBBBBBBBB", "bearer-visible"} {
		if strings.Contains(all, secret) {
			t.Fatalf("%q reached the request: %q", secret, all)
		}
	}
}

// The kubelet restarts a container in its pod: the name of the pod stays, the deploy is gone.
func TestControllerFailsRequestsOfItsOwnEarlierProcess(t *testing.T) {
	s, d := newStore(), &fakeDeployer{}
	c := newController(s, d)
	s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	cm, _ := s.Get(context.Background(), "x")
	cm.Metadata.Annotations = map[string]string{annPhase: PhaseRunning, annClaimedBy: c.Me}
	if _, err := s.Update(context.Background(), cm); err != nil {
		t.Fatal(err)
	}
	if err := c.RecoverInterrupted(context.Background()); err != nil {
		t.Fatal(err)
	}
	if p := s.phase("x"); p != PhaseFailed {
		t.Fatalf("phase %q, want Failed", p)
	}
}

// flakyStore fails the writes of an outcome (a finished annotation) of one request: the first
// `times` ones, with err. Its reads fail before the first write as often.
type flakyStore struct {
	*memStore
	name  string
	err   error
	times int
	reads int
	tries int
}

func (s *flakyStore) Get(ctx context.Context, name string) (ConfigMap, error) {
	if name == s.name && s.reads > 0 {
		s.reads--
		return ConfigMap{}, s.err
	}
	return s.memStore.Get(ctx, name)
}

func (s *flakyStore) Update(ctx context.Context, cm ConfigMap) (ConfigMap, error) {
	if cm.Metadata.Name == s.name && cm.Metadata.Annotations[annFinished] != "" {
		s.tries++
		if s.tries <= s.times {
			return ConfigMap{}, s.err
		}
	}
	return s.memStore.Update(ctx, cm)
}

// The outcome of a deploy is written again while the API server does not answer; a write that it
// refuses is not repeated, and an end of the time ends the tries.
func TestControllerWritesTheOutcomeAgain(t *testing.T) {
	for name, tc := range map[string]struct {
		err   error
		times int
		phase string
		tries int
	}{
		"no answer":     {errors.New("dial tcp: i/o timeout"), 6, PhaseSucceeded, 7},
		"server error":  {&StatusError{Code: 503, Text: "HTTP 503"}, 2, PhaseSucceeded, 3},
		"conflict":      {ErrConflict, 6, PhaseSucceeded, 7},
		"refused write": {&StatusError{Code: 422, Text: "HTTP 422"}, 99, PhaseRunning, 1},
	} {
		s := newStore()
		s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
		f := &flakyStore{memStore: s, name: "x", err: tc.err, times: tc.times}
		c := newController(s, &fakeDeployer{})
		c.Store = f
		if err := c.Reconcile(context.Background()); err != nil {
			t.Fatal(err)
		}
		if p := s.phase("x"); p != tc.phase || f.tries != tc.tries {
			t.Errorf("%s: phase %q after %d tries, want %q after %d", name, p, f.tries, tc.phase, tc.tries)
		}
	}
	s := newStore()
	s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
	c := newController(s, &fakeDeployer{})
	c.FinishFor = 50 * time.Millisecond
	c.Store = &flakyStore{memStore: s, name: "x", err: errors.New("no route to host"), times: 1 << 30}
	start := time.Now()
	_ = c.Reconcile(context.Background())
	if took := time.Since(start); took > 3*time.Second {
		t.Fatalf("the tries went on for %s", took)
	}
	// The reads fail too.
	f := &flakyStore{memStore: s, name: "x", err: errors.New("i/o timeout"), reads: 3}
	c.Store, c.FinishFor = f, 5*time.Second
	c.finishByName(context.Background(), "x", PhaseFailed, "", nil)
	if p := s.phase("x"); p != PhaseFailed {
		t.Fatalf("phase %q after reads that failed", p)
	}
}

// At the start, an API server that does not answer means: again. A request that it refuses to
// change (immutable) is skipped, and the others are settled.
func TestRecoverInterruptedTriesAgainAndSkipsWhatCannotChange(t *testing.T) {
	s := newStore()
	for _, name := range []string{"a", "b"} {
		s.add(name, t0.Add(-time.Minute), data(req(cNew, cLive, "")))
		cm, _ := s.Get(context.Background(), name)
		cm.Metadata.Annotations = map[string]string{annPhase: PhaseRunning, annClaimedBy: "old"}
		if _, err := s.Update(context.Background(), cm); err != nil {
			t.Fatal(err)
		}
	}
	c := newController(s, &fakeDeployer{})
	f := &flakyStore{memStore: s, name: "a", err: &StatusError{Code: 500, Text: "HTTP 500"}, times: 1}
	c.Store = f
	if err := c.RecoverInterrupted(context.Background()); err == nil {
		t.Fatal("a write that failed was taken as done")
	}
	if s.phase("a") != PhaseRunning || s.phase("b") != PhaseFailed {
		t.Fatalf("phases %q, %q", s.phase("a"), s.phase("b"))
	}
	f.err, f.times = &StatusError{Code: 422, Text: "HTTP 422: immutable"}, 99
	if err := c.RecoverInterrupted(context.Background()); err != nil {
		t.Fatalf("a request that cannot change blocks the start: %v", err)
	}
	f.times = 0
	if err := c.RecoverInterrupted(context.Background()); err != nil || s.phase("a") != PhaseFailed {
		t.Fatalf("%v, phase %q", err, s.phase("a"))
	}
}

// fakePods answers for each pod: it runs, it is gone, or the error.
type fakePods map[string]any

func (p fakePods) Runs(_ context.Context, name string) (bool, error) {
	switch v := p[name].(type) {
	case error:
		return false, v
	case bool:
		return v, nil
	}
	return false, nil
}

// While the pod of an earlier process still works on its request (a node drain), the request stays
// and the caller waits; it is Failed only when that pod is gone.
func TestRecoverInterruptedWaitsForAPodThatStillRuns(t *testing.T) {
	for name, tc := range map[string]struct {
		pod   any
		by    string
		phase string
	}{
		"runs":             {true, "deploy-controller-old", PhaseRunning},
		"no answer":        {errors.New("i/o timeout"), "deploy-controller-old", PhaseRunning},
		"gone":             {false, "deploy-controller-old", PhaseFailed},
		"read refused":     {&StatusError{Code: 403, Text: "HTTP 403"}, "deploy-controller-old", PhaseFailed},
		"the same pod":     {true, "deploy-controller-me", PhaseFailed},
		"no name of a pod": {true, "../configmaps/x", PhaseFailed},
	} {
		s := newStore()
		s.add("x", t0.Add(-time.Minute), data(req(cNew, cLive, "")))
		cm, _ := s.Get(context.Background(), "x")
		cm.Metadata.Annotations = map[string]string{annPhase: PhaseRunning, annClaimedBy: tc.by}
		if _, err := s.Update(context.Background(), cm); err != nil {
			t.Fatal(err)
		}
		c := newController(s, &fakeDeployer{})
		c.Me, c.Pods = "deploy-controller-me", fakePods{tc.by: tc.pod}
		err := c.RecoverInterrupted(context.Background())
		if p := s.phase("x"); p != tc.phase || (err != nil) != (tc.phase == PhaseRunning) {
			t.Errorf("%s: phase %q, error %v; want %q", name, p, err, tc.phase)
		}
	}
}

package secretstorage

import (
	"context"
	"errors"
	"io/fs"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/caddyserver/caddy/v2/caddyconfig/caddyfile"
	coordinationv1 "k8s.io/api/coordination/v1"
	corev1 "k8s.io/api/core/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/kubernetes/fake"
	coordinationclient "k8s.io/client-go/kubernetes/typed/coordination/v1"
	"k8s.io/client-go/rest"
	k8stesting "k8s.io/client-go/testing"
)

func newStorage(t *testing.T) *Storage {
	t.Helper()
	leaseDuration, renewEvery, lockPoll = 2*time.Second, 200*time.Millisecond, 50*time.Millisecond
	renewTimeout, apiTimeout = 300*time.Millisecond, 2*time.Second
	s := &Storage{Namespace: "edge", client: fake.NewClientset(), holder: "edge-test"}
	if err := s.setup(); err != nil {
		t.Fatal(err)
	}
	return s
}

func TestStoreLoadExists(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	key := "certificates/acme.zerossl.com-v2-dv90/staging.ruum.space/staging.ruum.space.crt"
	if s.Exists(ctx, key) {
		t.Fatal("exists before Store")
	}
	if _, err := s.Load(ctx, key); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("Load of a missing key: %v, want fs.ErrNotExist", err)
	}
	if err := s.Store(ctx, key, []byte("one")); err != nil {
		t.Fatal(err)
	}
	if err := s.Store(ctx, key, []byte("two")); err != nil {
		t.Fatal("overwrite:", err)
	}
	got, err := s.Load(ctx, key)
	if err != nil || string(got) != "two" {
		t.Fatalf("Load = %q, %v", got, err)
	}
	if !s.Exists(ctx, "/"+key+"/") {
		t.Fatal("a key with slashes around it is the same key")
	}
	secret, err := s.client.CoreV1().Secrets("edge").Get(ctx, secretName(key), metav1.GetOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if secret.Labels[managedLabel] != managedValue || secret.Annotations[keyAnnotation] != key {
		t.Fatalf("labels %v annotations %v", secret.Labels, secret.Annotations)
	}
}

func TestLongKeysFitTheNameRules(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	host := strings.Repeat("a", 63) + ".content.staging.ruumapps.net"
	key := "certificates/acme.zerossl.com-v2-dv90/" + host + "/" + host + ".key"
	if err := s.Store(ctx, key, []byte("k")); err != nil {
		t.Fatal(err)
	}
	if name := secretName(key); len(name) > 63 || !dnsLabel.MatchString(name) {
		t.Fatalf("secret name %q", name)
	}
	if got, err := s.Load(ctx, key); err != nil || string(got) != "k" {
		t.Fatalf("Load = %q, %v", got, err)
	}
}

func TestListStatDelete(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	for _, k := range []string{
		"certificates/ca/a.example/a.example.crt",
		"certificates/ca/a.example/a.example.key",
		"certificates/ca/b.example/b.example.crt",
		"acme/ca/users/ops/ops.json",
	} {
		if err := s.Store(ctx, k, []byte(k)); err != nil {
			t.Fatal(err)
		}
	}
	got, err := s.List(ctx, "certificates", false)
	if err != nil || !reflect.DeepEqual(got, []string{"certificates/ca"}) {
		t.Fatalf("List non-recursive = %v, %v", got, err)
	}
	got, err = s.List(ctx, "certificates/ca", false)
	if err != nil || !reflect.DeepEqual(got, []string{"certificates/ca/a.example", "certificates/ca/b.example"}) {
		t.Fatalf("List children = %v, %v", got, err)
	}
	got, err = s.List(ctx, "certificates", true)
	if err != nil || len(got) != 3 {
		t.Fatalf("List recursive = %v, %v", got, err)
	}
	got, err = s.List(ctx, "", false)
	if err != nil || !reflect.DeepEqual(got, []string{"acme", "certificates"}) {
		t.Fatalf("List of the root = %v, %v", got, err)
	}
	if _, err := s.List(ctx, "nothing", true); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("List of nothing: %v", err)
	}
	// "certificates/c" is not a parent of "certificates/ca/...".
	if _, err := s.List(ctx, "certificates/c", true); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("List of a name prefix: %v", err)
	}

	info, err := s.Stat(ctx, "certificates/ca/a.example/a.example.crt")
	if err != nil || !info.IsTerminal || info.Size == 0 || info.Modified.IsZero() {
		t.Fatalf("Stat of a value = %+v, %v", info, err)
	}
	info, err = s.Stat(ctx, "certificates/ca")
	if err != nil || info.IsTerminal {
		t.Fatalf("Stat of a directory = %+v, %v", info, err)
	}
	if _, err := s.Stat(ctx, "nothing"); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("Stat of nothing: %v", err)
	}

	if err := s.Delete(ctx, "certificates/ca/a.example"); err != nil {
		t.Fatal(err)
	}
	if s.Exists(ctx, "certificates/ca/a.example/a.example.key") {
		t.Fatal("Delete of a directory left a key below it")
	}
	if !s.Exists(ctx, "certificates/ca/b.example/b.example.crt") {
		t.Fatal("Delete removed a sibling")
	}
	if err := s.Delete(ctx, "certificates/ca/a.example"); err != nil {
		t.Fatal("Delete of a missing key:", err)
	}
}

func TestDeleteRefusesTheRoot(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	keys := []string{"certificates/ca/a.example/a.example.crt", "acme/ca/users/ops/ops.json"}
	for _, k := range keys {
		if err := s.Store(ctx, k, []byte(k)); err != nil {
			t.Fatal(err)
		}
	}
	for _, root := range []string{"", "/", "//"} {
		if err := s.Delete(ctx, root); !errors.Is(err, errDeleteRoot) {
			t.Fatalf("Delete(%q) = %v, want errDeleteRoot", root, err)
		}
	}
	for _, k := range keys {
		if !s.Exists(ctx, k) {
			t.Fatalf("Delete of the root removed %q", k)
		}
	}
}

func TestLockIsExclusive(t *testing.T) {
	ctx := context.Background()
	a := newStorage(t)
	b := &Storage{Namespace: "edge", client: a.client, holder: "edge-other"}
	if err := b.setup(); err != nil {
		t.Fatal(err)
	}
	if err := a.Lock(ctx, "issue_cert_staging.ruum.space"); err != nil {
		t.Fatal(err)
	}
	short, cancel := context.WithTimeout(ctx, 3*leaseDuration)
	defer cancel()
	// The renewal keeps a's lease fresh past its duration: b waits until its context ends.
	if err := b.Lock(short, "issue_cert_staging.ruum.space"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("second Lock: %v, want DeadlineExceeded", err)
	}
	// Another name is free.
	if err := b.Lock(ctx, "issue_cert_dav.staging.ruum.space"); err != nil {
		t.Fatal(err)
	}
	if err := a.Unlock(ctx, "issue_cert_staging.ruum.space"); err != nil {
		t.Fatal(err)
	}
	done, cancel2 := context.WithTimeout(ctx, 2*time.Second)
	defer cancel2()
	if err := b.Lock(done, "issue_cert_staging.ruum.space"); err != nil {
		t.Fatal("Lock after Unlock:", err)
	}
	if err := b.Unlock(ctx, "issue_cert_staging.ruum.space"); err != nil {
		t.Fatal(err)
	}
	if err := b.Unlock(ctx, "issue_cert_staging.ruum.space"); err == nil {
		t.Fatal("a second Unlock succeeded")
	}
}

func TestExpiredLeaseIsTakenOver(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	old := metav1.NewMicroTime(time.Now().Add(-10 * time.Minute))
	holder := "a-dead-pod/0"
	seconds := int32(60)
	_, err := s.client.CoordinationV1().Leases("edge").Create(ctx, &coordinationv1.Lease{
		ObjectMeta: metav1.ObjectMeta{Name: leaseName("stale"), Namespace: "edge"},
		Spec: coordinationv1.LeaseSpec{
			HolderIdentity: &holder, LeaseDurationSeconds: &seconds, AcquireTime: &old, RenewTime: &old,
		},
	}, metav1.CreateOptions{})
	if err != nil {
		t.Fatal(err)
	}
	quick, cancel := context.WithTimeout(ctx, time.Second)
	defer cancel()
	if err := s.Lock(quick, "stale"); err != nil {
		t.Fatal("an expired lease was not taken over:", err)
	}
	if err := s.Unlock(ctx, "stale"); err != nil {
		t.Fatal(err)
	}
}

func TestUnlockLeavesAnotherHoldersLease(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	if err := s.Lock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	// Another pod took the lease over (as after an expiry).
	leases := s.client.CoordinationV1().Leases("edge")
	lease, err := leases.Get(ctx, leaseName("x"), metav1.GetOptions{})
	if err != nil {
		t.Fatal(err)
	}
	other := "edge-other/1"
	lease.Spec.HolderIdentity = &other
	if _, err := leases.Update(ctx, lease, metav1.UpdateOptions{}); err != nil {
		t.Fatal(err)
	}
	if err := s.Unlock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	if _, err := leases.Get(ctx, leaseName("x"), metav1.GetOptions{}); err != nil {
		t.Fatal("Unlock deleted another holder's lease:", err)
	}
}

func TestCaddyfile(t *testing.T) {
	var s Storage
	d := caddyfile.NewTestDispenser("kubernetes_secret {\n\tnamespace edge\n}")
	if err := s.UnmarshalCaddyfile(d); err != nil || s.Namespace != "edge" {
		t.Fatalf("namespace %q, %v", s.Namespace, err)
	}
	for _, bad := range []string{
		"kubernetes_secret extra",
		"kubernetes_secret {\n\tnamespace\n}",
		"kubernetes_secret {\n\tnamespace a b\n}",
		"kubernetes_secret {\n\tbucket x\n}",
	} {
		var s Storage
		if err := s.UnmarshalCaddyfile(caddyfile.NewTestDispenser(bad)); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
	bad := &Storage{Namespace: "Edge_1", client: fake.NewClientset(), holder: "x"}
	if err := bad.setup(); err == nil {
		t.Error("accepted a namespace that is not a DNS label")
	}
}

// expire makes a Lease look as if nobody renewed it for a long time.
func expire(t *testing.T, s *Storage, lock string) {
	t.Helper()
	leases := s.client.CoordinationV1().Leases("edge")
	lease, err := leases.Get(context.Background(), leaseName(lock), metav1.GetOptions{})
	if err != nil {
		t.Fatal(err)
	}
	old := metav1.NewMicroTime(time.Now().Add(-10 * time.Minute))
	lease.Spec.RenewTime = &old
	if _, err := leases.Update(context.Background(), lease, metav1.UpdateOptions{}); err != nil {
		t.Fatal(err)
	}
}

// Two callers of one pod never hold a lock at the same time, also when the Lease of the first
// expired while it worked, and the Unlock of the first never releases the second.
func TestALockHasOneHolderInThePodUntilItsUnlock(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	renewEvery = time.Hour // as when the API server does not answer the renewals
	if err := s.Lock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	expire(t, s, "x")
	second := make(chan error, 1)
	go func() { second <- s.Lock(ctx, "x") }()
	short, cancel := context.WithTimeout(ctx, 300*time.Millisecond)
	defer cancel()
	if err := s.Lock(short, "x"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("a third Lock: %v, want DeadlineExceeded", err)
	}
	select {
	case err := <-second:
		t.Fatalf("a second caller got the lock while the first works (%v)", err)
	default:
	}
	if err := s.Unlock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-second:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("the second caller did not get the lock after the Unlock")
	}
	if _, err := s.client.CoordinationV1().Leases("edge").Get(ctx, leaseName("x"), metav1.GetOptions{}); err != nil {
		t.Fatal("the second caller has no lease:", err)
	}
	if err := s.Unlock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	if len(s.locks) != 0 {
		t.Fatalf("names left: %v", s.locks)
	}
}

// A Lock that fails, or whose context ends, leaves the name free for the next caller, and there is
// nothing to unlock while a caller still waits.
func TestALockThatFailedLeavesTheNameFree(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	client := s.client.(*fake.Clientset)
	fail := atomic.Bool{}
	fail.Store(true)
	client.PrependReactor("create", "leases", func(k8stesting.Action) (bool, runtime.Object, error) {
		return fail.Load(), nil, errors.New("no answer")
	})
	if err := s.Lock(ctx, "x"); err == nil {
		t.Fatal("no error")
	}
	fail.Store(false)
	other := &Storage{Namespace: "edge", client: s.client, holder: "edge-other"}
	if err := other.setup(); err != nil {
		t.Fatal(err)
	}
	if err := other.Lock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	short, cancel := context.WithTimeout(ctx, 300*time.Millisecond)
	defer cancel()
	waits := make(chan error, 1)
	go func() { waits <- s.Lock(short, "x") }()
	time.Sleep(100 * time.Millisecond)
	if err := s.Unlock(ctx, "x"); err == nil {
		t.Fatal("unlocked a lock that this pod waits for")
	}
	if err := <-waits; !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("Lock: %v, want DeadlineExceeded", err)
	}
	if err := other.Unlock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	if err := s.Lock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	if err := s.Unlock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
}

// hangingLeases is a client whose first Get of a Lease hangs until its context ends.
type hangingLeases struct {
	kubernetes.Interface
	gets *atomic.Int32
}

func (h hangingLeases) CoordinationV1() coordinationclient.CoordinationV1Interface {
	return hangingV1{h.Interface.CoordinationV1(), h.gets}
}

type hangingV1 struct {
	coordinationclient.CoordinationV1Interface
	gets *atomic.Int32
}

func (h hangingV1) Leases(ns string) coordinationclient.LeaseInterface {
	return hangingLease{h.CoordinationV1Interface.Leases(ns), h.gets}
}

type hangingLease struct {
	coordinationclient.LeaseInterface
	gets *atomic.Int32
}

func (h hangingLease) Get(ctx context.Context, name string, o metav1.GetOptions) (*coordinationv1.Lease, error) {
	if h.gets.Add(1) == 1 {
		<-ctx.Done()
	}
	if ctx.Err() != nil { // as a real client answers; the fake one ignores the context
		return nil, ctx.Err()
	}
	return h.LeaseInterface.Get(ctx, name, o)
}

// A renewal that hangs ends in time for the next one: the Lease stays held.
func TestARenewalThatHangsDoesNotLoseTheLock(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	real := s.client
	gets := &atomic.Int32{}
	s.client = hangingLeases{real, gets}
	if err := s.Lock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	other := &Storage{Namespace: "edge", client: real, holder: "edge-other"}
	if err := other.setup(); err != nil {
		t.Fatal(err)
	}
	short, cancel := context.WithTimeout(ctx, 2*leaseDuration)
	defer cancel()
	if err := other.Lock(short, "x"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("another pod got the lock: %v", err)
	}
	if gets.Load() < 2 {
		t.Fatalf("%d renewals", gets.Load())
	}
	if err := s.Unlock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
}

// Every call to the API server ends, also when the server never answers.
func TestTheClientHasATimeout(t *testing.T) {
	stop := make(chan struct{})
	srv := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { <-stop }))
	defer srv.Close()
	defer close(stop)
	s := newStorage(t)
	apiTimeout = 200 * time.Millisecond
	client, err := newClient(&rest.Config{Host: srv.URL})
	if err != nil {
		t.Fatal(err)
	}
	s.client = client
	done := make(chan error, 1)
	go func() { _, err := s.Load(context.Background(), "k"); done <- err }()
	select {
	case err := <-done:
		if err == nil || errors.Is(err, fs.ErrNotExist) {
			t.Fatalf("Load = %v, want a timeout", err)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("the call did not end")
	}
}

// Another pod deletes the Secret after the Create found it: Store creates it again. A Secret that
// lost its label is listed again after a Store.
func TestStoreNextToADelete(t *testing.T) {
	ctx := context.Background()
	s := newStorage(t)
	client := s.client.(*fake.Clientset)
	if err := s.Store(ctx, "a/b", []byte("one")); err != nil {
		t.Fatal(err)
	}
	secrets := client.CoreV1().Secrets("edge")
	deleted := false
	client.PrependReactor("get", "secrets", func(k8stesting.Action) (bool, runtime.Object, error) {
		if !deleted {
			deleted = true
			if err := client.Tracker().Delete(corev1.SchemeGroupVersion.WithResource("secrets"), "edge", secretName("a/b")); err != nil {
				t.Error(err)
			}
		}
		return false, nil, nil
	})
	if err := s.Store(ctx, "a/b", []byte("two")); err != nil {
		t.Fatal(err)
	}
	if got, err := s.Load(ctx, "a/b"); err != nil || string(got) != "two" {
		t.Fatalf("Load = %q, %v", got, err)
	}
	secret, err := secrets.Get(ctx, secretName("a/b"), metav1.GetOptions{})
	if err != nil {
		t.Fatal(err)
	}
	secret.Labels = nil
	if _, err := secrets.Update(ctx, secret, metav1.UpdateOptions{}); err != nil {
		t.Fatal(err)
	}
	if err := s.Store(ctx, "a/b", []byte("three")); err != nil {
		t.Fatal(err)
	}
	if keys, err := s.List(ctx, "a", true); err != nil || len(keys) != 1 {
		t.Fatalf("List = %v, %v", keys, err)
	}
}

// The Lease goes also when it changed right before the delete, and when the caller's context has
// ended.
func TestUnlockAfterAChangeAndAfterTheContextEnded(t *testing.T) {
	s := newStorage(t)
	client := s.client.(*fake.Clientset)
	gets := &atomic.Int32{}
	gets.Store(1) // no Get hangs
	s.client = hangingLeases{client, gets}
	ctx, cancel := context.WithCancel(context.Background())
	if err := s.Lock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	conflicts := 0
	client.PrependReactor("delete", "leases", func(k8stesting.Action) (bool, runtime.Object, error) {
		if conflicts == 0 {
			conflicts++
			return true, nil, apierrors.NewConflict(schema.GroupResource{Resource: "leases"}, "x", errors.New("changed"))
		}
		return false, nil, nil
	})
	cancel()
	if err := s.Unlock(ctx, "x"); err != nil {
		t.Fatal(err)
	}
	if _, err := client.CoordinationV1().Leases("edge").Get(context.Background(), leaseName("x"), metav1.GetOptions{}); !apierrors.IsNotFound(err) {
		t.Fatalf("the lease is still there (%v)", err)
	}
}

// The API server can make or take over the Lease and its answer gets lost: Lock fails, and the
// Lease does not hold up the other pods until it expires. Another holder's Lease stays.
func TestALockWhoseAnswerWasLostLeavesNoLease(t *testing.T) {
	ctx := context.Background()
	resource := coordinationv1.SchemeGroupVersion.WithResource("leases")
	for _, verb := range []string{"create", "update"} {
		s := newStorage(t)
		client := s.client.(*fake.Clientset)
		if verb == "update" { // an expired Lease is taken over
			if err := s.Lock(ctx, "x"); err != nil {
				t.Fatal(err)
			}
			expire(t, s, "x")
			other := &Storage{Namespace: "edge", client: s.client, holder: "edge-other"}
			if err := other.setup(); err != nil {
				t.Fatal(err)
			}
			s = other
		}
		client.PrependReactor(verb, "leases", func(a k8stesting.Action) (bool, runtime.Object, error) {
			object := a.(k8stesting.CreateAction).GetObject()
			var err error
			if verb == "create" {
				err = client.Tracker().Create(resource, object, "edge")
			} else {
				err = client.Tracker().Update(resource, object, "edge")
			}
			if err != nil {
				return true, nil, err
			}
			return true, nil, errors.New("no answer")
		})
		if err := s.Lock(ctx, "x"); err == nil {
			t.Fatalf("%s: no error", verb)
		}
		if _, err := client.CoordinationV1().Leases("edge").Get(ctx, leaseName("x"), metav1.GetOptions{}); !apierrors.IsNotFound(err) {
			t.Errorf("%s: the lease is still there (%v)", verb, err)
		}
	}
}

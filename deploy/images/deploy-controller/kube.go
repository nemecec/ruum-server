package main

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"
)

// ConfigMap is the part of a ConfigMap that the controller reads and writes.
type ConfigMap struct {
	APIVersion string            `json:"apiVersion"`
	Kind       string            `json:"kind"`
	Metadata   ObjectMeta        `json:"metadata"`
	Data       map[string]string `json:"data,omitempty"`
}

// ObjectMeta is the metadata of a ConfigMap.
type ObjectMeta struct {
	Name              string            `json:"name"`
	Namespace         string            `json:"namespace,omitempty"`
	UID               string            `json:"uid,omitempty"`
	ResourceVersion   string            `json:"resourceVersion,omitempty"`
	CreationTimestamp time.Time         `json:"creationTimestamp,omitzero"`
	Labels            map[string]string `json:"labels,omitempty"`
	Annotations       map[string]string `json:"annotations,omitempty"`
}

// ErrConflict is a write with an old resourceVersion (someone else changed the object).
var ErrConflict = errors.New("conflict: the object has changed")

// ErrNotFound is a missing object.
var ErrNotFound = errors.New("not found")

// StatusError is an answer of the API server that is no success.
type StatusError struct {
	Code int
	Text string
}

func (e *StatusError) Error() string { return e.Text }

// passing says whether the same call can succeed later: no answer, too many requests, an error of
// the server, or a token that it did not know (the token is read again for each call). A write that the API server refuses (forbidden, invalid) stays refused.
func passing(err error) bool {
	if err == nil || errors.Is(err, ErrNotFound) {
		return false
	}
	var status *StatusError
	if errors.As(err, &status) {
		return status.Code == http.StatusUnauthorized || status.Code == http.StatusTooManyRequests || status.Code >= 500
	}
	return true
}

// Store keeps the release requests (ConfigMaps of one namespace).
type Store interface {
	List(ctx context.Context) ([]ConfigMap, error)
	Get(ctx context.Context, name string) (ConfigMap, error)
	Update(ctx context.Context, cm ConfigMap) (ConfigMap, error)
	Delete(ctx context.Context, name string) error
}

const saDir = "/var/run/secrets/kubernetes.io/serviceaccount"

// Kube is a small client of the Kubernetes API with the pod's ServiceAccount (standard library
// only). The token is read for every call, because projected tokens rotate.
type Kube struct {
	Base      string
	TokenFile string
	HTTP      *http.Client
}

// InCluster builds the client from the pod's environment.
func InCluster() (*Kube, error) {
	host, port := os.Getenv("KUBERNETES_SERVICE_HOST"), os.Getenv("KUBERNETES_SERVICE_PORT")
	if host == "" || port == "" {
		return nil, errors.New("not in a Kubernetes pod (KUBERNETES_SERVICE_HOST is not set)")
	}
	ca, err := os.ReadFile(saDir + "/ca.crt")
	if err != nil {
		return nil, err
	}
	pool := x509.NewCertPool()
	if !pool.AppendCertsFromPEM(ca) {
		return nil, errors.New("no CA certificate in the ServiceAccount mount")
	}
	tr := &http.Transport{TLSClientConfig: &tls.Config{RootCAs: pool, MinVersion: tls.VersionTLS12}}
	return &Kube{
		Base:      "https://" + net.JoinHostPort(host, port),
		TokenFile: saDir + "/token",
		HTTP:      &http.Client{Transport: tr, Timeout: 30 * time.Second},
	}, nil
}

func (k *Kube) do(ctx context.Context, method, path string, body any, out any) error {
	var rd io.Reader
	if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			return err
		}
		rd = bytes.NewReader(b)
	}
	req, err := http.NewRequestWithContext(ctx, method, k.Base+path, rd)
	if err != nil {
		return err
	}
	if k.TokenFile != "" {
		tok, err := os.ReadFile(k.TokenFile)
		if err != nil {
			return err
		}
		req.Header.Set("Authorization", "Bearer "+strings.TrimSpace(string(tok)))
	}
	req.Header.Set("Accept", "application/json")
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := k.HTTP.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(io.LimitReader(resp.Body, 32<<20))
	if err != nil {
		return err
	}
	switch {
	case resp.StatusCode == http.StatusConflict:
		return ErrConflict
	case resp.StatusCode == http.StatusNotFound:
		return ErrNotFound
	case resp.StatusCode/100 != 2:
		return &StatusError{Code: resp.StatusCode, Text: fmt.Sprintf("%s %s: HTTP %d: %s", method, path, resp.StatusCode, lastLine(string(data)))}
	}
	if out != nil {
		return json.Unmarshal(data, out)
	}
	return nil
}

// Requests is the Store of release requests in one namespace.
type Requests struct {
	Kube      *Kube
	Namespace string
}

func (r Requests) path(name string) string {
	p := "/api/v1/namespaces/" + url.PathEscape(r.Namespace) + "/configmaps"
	if name != "" {
		p += "/" + url.PathEscape(name)
	}
	return p
}

// List implements Store: the ConfigMaps with the label ruum.space/release-request=true, in
// pages of listPage, so that large requests (up to 1 MiB each) never make one answer larger than
// the 32 MiB that do reads.
func (r Requests) List(ctx context.Context) ([]ConfigMap, error) {
	var all []ConfigMap
	cont := ""
	for range 1000 {
		var out struct {
			Metadata struct {
				Continue string `json:"continue"`
			} `json:"metadata"`
			Items []ConfigMap `json:"items"`
		}
		q := url.Values{}
		q.Set("labelSelector", requestLabel+"=true")
		q.Set("limit", strconv.Itoa(listPage))
		if cont != "" {
			q.Set("continue", cont)
		}
		if err := r.Kube.do(ctx, http.MethodGet, r.path("")+"?"+q.Encode(), nil, &out); err != nil {
			return nil, err
		}
		all = append(all, out.Items...)
		if out.Metadata.Continue == "" {
			return all, nil
		}
		cont = out.Metadata.Continue
	}
	return nil, errors.New("list of release requests: too many pages")
}

// listPage is the page size of List (at most 1 MiB per ConfigMap).
const listPage = 10

// Get implements Store.
func (r Requests) Get(ctx context.Context, name string) (ConfigMap, error) {
	var cm ConfigMap
	err := r.Kube.do(ctx, http.MethodGet, r.path(name), nil, &cm)
	return cm, err
}

// Update implements Store: a PUT with the resourceVersion that was read (compare and swap).
func (r Requests) Update(ctx context.Context, cm ConfigMap) (ConfigMap, error) {
	cm.APIVersion, cm.Kind = "v1", "ConfigMap"
	var out ConfigMap
	err := r.Kube.do(ctx, http.MethodPut, r.path(cm.Metadata.Name), cm, &out)
	return out, err
}

// Pod is the part of a pod that says whether it still runs.
type Pod struct {
	Metadata struct {
		// DeletionTimestamp is when its time to stop ends, once it is being deleted.
		DeletionTimestamp *time.Time `json:"deletionTimestamp"`
	} `json:"metadata"`
	Status struct {
		Phase string `json:"phase"`
	} `json:"status"`
}

// runs says whether a container of the pod can still run at now. The object of a pod can stay
// after its end: an evicted pod is Failed, and one of a dead node stays in deletion, so a minute after
// its time to stop it counts as gone.
func (p Pod) runs(now time.Time) bool {
	if p.Status.Phase == "Succeeded" || p.Status.Phase == "Failed" {
		return false
	}
	end := p.Metadata.DeletionTimestamp
	return end == nil || now.Before(end.Add(time.Minute))
}

// Runs implements Pods.
func (r Requests) Runs(ctx context.Context, name string) (bool, error) {
	var pod Pod
	err := r.Kube.do(ctx, http.MethodGet, "/api/v1/namespaces/"+url.PathEscape(r.Namespace)+"/pods/"+url.PathEscape(name), nil, &pod)
	if errors.Is(err, ErrNotFound) {
		return false, nil
	}
	return err == nil && pod.runs(time.Now()), err
}

// Delete implements Store.
func (r Requests) Delete(ctx context.Context, name string) error {
	return r.Kube.do(ctx, http.MethodDelete, r.path(name), nil, nil)
}

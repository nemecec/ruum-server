#!/usr/bin/env bash
# Tests of ops/image-gc-check.sh (card OPS-12, backlog O-85), offline: a fake kubectl, talosctl and
# curl; needs jq. It passes only when every image of every node can come back: a public image that its
# registry no longer has, an app image that only the nodes have and the platform keeps, a base image that
# is gone, and an image from no registry each FAIL; what could not be read or asked is never a pass.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/image-gc-check.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   image-gc: %s\n' "$*"; }
bad() { printf 'FAIL image-gc: %s\n' "$*"; failed=1; }
d() { printf 'sha256:%064d' "$1"; }
APP=ruum/01a1ce73-276a-77f7-a184-9ef89962a6b0/01a23346-fda7-7686-9bdb-cce9e11fd88d
REG=registry.ruum.internal:5000
mkdir -p "$TMP/bin"
cat >"$TMP/bin/talosctl" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  *"-n 10.0.0.1 image list --namespace cri") cat "$S/list-n1" ;;
  *"-n 10.0.0.2 image list --namespace cri") cat "$S/list-n2" ;;
  "-n 10.0.0.1 read /var/mnt/local-path/reg/"*/index.json)
    [[ ! -f "$S/read-fail" ]] || { echo "error reading: rpc error: connection reset by peer" >&2; exit 1; }
    f="$S/$(sed 's#.*/reg/##; s#/#_#g' <<<"$4")"
    [[ -f "$f" ]] && cat "$f" || { echo "error reading: rpc error: code = NotFound desc = stat $4: no such file or directory" >&2; exit 1; } ;;
  *) echo "fake talosctl: $*" >&2; exit 9 ;;
esac
EOF
cat >"$TMP/bin/kubectl" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "get nodes -o json") echo '{"items":[{"metadata":{"name":"n1"},"status":{"addresses":[{"type":"InternalIP","address":"10.0.0.1"}]}},{"metadata":{"name":"n2"},"status":{"addresses":[{"type":"InternalIP","address":"10.0.0.2"}]}}]}' ;;
  "-n ruum-registry get deployment ruum-registry"*) printf '%s' "${READY-1}" ;;
  "get pv -o json") echo '{"items":[{"status":{"phase":"Bound"},"spec":{"claimRef":{"namespace":"ruum-registry","name":"ruum-registry-data"},"hostPath":{"path":"/var/mnt/local-path/reg"},"nodeAffinity":{"required":{"nodeSelectorTerms":[{"matchExpressions":[{"values":["n1"]}]}]}}}}]}' ;;
  *"get pods -l cnpg.io/instanceRole=primary"*) printf pg-1 ;;
  *"exec pg-1"*psql*) printf '%s\n' "$*" >"$S/sql"; [[ -z "${DB_FAIL:-}" ]] || { echo "ERROR: x" >&2; exit 1; }; printf '%b' "${ROWS-read\n}" ;;
  *) echo "fake kubectl: $*" >&2; exit 9 ;;
esac
EOF
# curl: HEAD without a token (401 with the place of the token), the token, then the list on stdin.
cat >"$TMP/bin/curl" <<'EOF'
#!/usr/bin/env bash
a="$*"
[[ -z "${NET_FAIL:-}" ]] || { echo "curl: (28) timed out" >&2; exit 28; }
if [[ "$a" == *"-K -"* ]]; then
  cfg="$(cat)"
  grep -q '^header = "Authorization: Bearer tok"$' <<<"$cfg" || { echo 401; exit; }
  sed -n 's/^url = "\(.*\)"$/\1/p' <<<"$cfg" | while read -r u; do if grep -qF "${u##*/}" "$S/lost"; then echo "${LOST_CODE:-404}"; else echo 200; fi; done
elif [[ "$a" == *"https://auth.test/token"* ]]; then
  while [[ $# -gt 0 ]]; do [[ "$1" == -o ]] && echo '{"token":"tok"}' >"$2"; shift; done
  printf '%s' "${TOKEN_CODE:-200}"
else printf 'HTTP/2 401 \r\nwww-authenticate: Bearer realm="https://auth.test/token",service="reg"\r\n\r\n'; fi
EOF
printf '#!/usr/bin/env bash\nexit 0\n' >"$TMP/bin/sleep"
chmod +x "$TMP/bin/"*
export S="$TMP/state"
row() { printf '10.0.0.1   %s   %s   1.0 MB   %s   2026-11-11T00:00:00Z\n' "$1" "$2" "${3:-io.cri-containerd.image=managed}"; }
reset() {
  rm -rf "$S"; mkdir -p "$S"; : >"$S/lost"
  { echo 'NODE   IMAGE   DIGEST   SIZE   LABELS   CREATED'
    row "docker.io/library/nats:2" "$(d 1)"; row "docker.io/library/nats@$(d 1)" "$(d 1)"; row "$(d 91)" "$(d 1)"
    row "ghcr.io/x/y@$(d 2)" "$(d 2)"; row "ghcr.io/x/y@$(d 3)" "$(d 3)"
    row "$REG/$APP@$(d 4)" "$(d 4)"; row "$REG/ruum-base/node22@$(d 5)" "$(d 5)"
    row "registry.k8s.io/pause@$(d 6)" "$(d 6)" "io.cri-containerd.image=managed,io.cri-containerd.pinned=pinned"; } >"$S/list-n1"
  { echo 'NODE   IMAGE   DIGEST   SIZE   LABELS   CREATED'; row "ghcr.io/x/y@$(d 7)" "$(d 7)"; } >"$S/list-n2"
  echo "{\"manifests\":[{\"digest\":\"$(d 4)\"}]}" >"$S/${APP//\//_}_index.json"
  echo "{\"manifests\":[{\"digest\":\"$(d 5)\"}]}" >"$S/ruum-base_node22_index.json"
}
run() { RC=0; OUT="$(env PATH="$TMP/bin:$PATH" KUBECONFIG=/none TALOSCONFIG=/none KUBE_READ_PAUSE=0 "$@" bash "$CHECK" 2>&1)" || RC=$?; }
is() { # is CODE TEXT DESCRIPTION
  [[ $RC == "$1" && "$OUT" == *"$2"* ]] && { [[ $1 == 0 ]] || [[ "$OUT" != *"every image can be pulled again"* ]]; } && ok "$3" || bad "$3 (exit $RC, want $1): $OUT"
}

reset; run
is 0 "image-gc-check: every image can be pulled again" "every image can come back: passes"
is 0 "PASS ghcr.io/x/y: all 3 can be pulled" "the images of all nodes are asked for"
[[ "$OUT" != *pause* && ! -f "$S/sql" ]] && ok "a pinned image is left out, and the database is not asked for nothing" || bad "pinned or the database: $OUT"
reset; d 7 >"$S/lost"; run; is 1 "FAIL ghcr.io/x/y@$(d 7) can no longer be pulled (HTTP 404)" "a public image that is gone from its registry fails"
reset; d 7 >"$S/lost"; run LOST_CODE=503; is 2 "NOT READ ghcr.io/x/y@$(d 7): HTTP 503" "a registry that answers 503 is no result"
reset; run NET_FAIL=1; is 2 "INCOMPLETE" "a registry that cannot be reached is no result"
reset; run TOKEN_CODE=403; is 1 "cannot be pulled without a login (HTTP 403)" "a private image fails"
reset; run TOKEN_CODE=500; is 2 "gives no token (HTTP 500)" "a token service with an error is no result"
reset; { cat "$S/list-n2"; row "$(d 92)" "$(d 8)"; } >"$S/l"; mv "$S/l" "$S/list-n2"; run; is 1 "FAIL n2: the image $(d 8) has no registry" "an image from no registry fails"
reset; echo 'something else' >"$S/list-n2"; run; is 2 "NOT READ n2: the list of images has another form" "a list of another form is no result"
reset; rm "$S/list-n2"; run; is 2 "NOT READ n2: its images" "a node whose list cannot be read is no result"
reset; rm "$S/ruum-base_node22_index.json"; run; is 1 "ruum-base/node22@$(d 5) is not in the cluster registry" "a base image that only the nodes have fails"
reset; run READY=; is 1 "FAIL the cluster registry does not run" "a cluster registry that is down fails"
reset; touch "$S/read-fail"; run; is 2 "of the cluster registry: error reading" "a registry volume that cannot be read is no result"
gone() { reset; echo '{"manifests":[]}' >"$S/${APP//\//_}_index.json"; }
gone; run; is 0 "PASS 1 app images are only on the nodes, and nothing can start them" "an app image that nothing can start any more may go"
grep -qF "in ('$(d 4)')" "$S/sql" && grep -qF 'default_transaction_read_only=on' "$S/sql" && ok "the database is asked for this image, read only" || bad "the query: $(cat "$S/sql")"
gone; run ROWS="read\nkept $(d 4) ready until 2026-12-24 16:14\n"; is 1 "FAIL the app image $(d 4) is not in the cluster registry, and the platform keeps it (ready until 2026-12-24 16:14 UTC)" "an app image that only the nodes have and the platform keeps fails"
gone; run DB_FAIL=1; is 2 "NOT READ which images the platform still keeps" "a database that cannot be asked is no result"
gone; run ROWS=; is 2 "NOT READ which images the platform still keeps" "an empty answer of the database is no result"
[[ $failed == 0 ]] && echo "image-gc: all passed"
exit "$failed"

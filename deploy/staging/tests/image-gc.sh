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
mkdir -p "$TMP/bin" "$TMP/broken"
export REAL="$PATH"
cat >"$TMP/bin/talosctl" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  *"-n 10.0.0.1 image list --namespace cri") cat "$S/list-n1" ;;
  *"-n 10.0.0.2 image list --namespace cri") cat "$S/list-n2" ;;
  "-n 10.0.0.1 read /var/mnt/local-path/reg/"*/index.json)
    [[ ! -f "$S/read-fail" ]] || { echo "error reading: rpc error: connection reset by peer" >&2; exit 1; }
    f="$S/$(sed 's#.*/reg/##; s#/#_#g' <<<"$4")"
    [[ -f "$f" ]] && cat "$f" || { echo "error reading: rpc error: code = NotFound desc = stat $4: no such file or directory" >&2; exit 1; } ;;
  "-n 10.0.0.1 ls -l /var/mnt/local-path/reg/"*/blobs/sha256)
    [[ ! -f "$S/ls-fail" ]] || { echo "error: connection reset by peer" >&2; exit 1; }
    echo 'NODE   MODE   UID   GID   SIZE(B)   LASTMOD   LABEL   NAME'; echo '10.0.0.1   drwx------   1   1   4096   Dec 17 03:36:51   l   .'
    while read -r n size; do echo "10.0.0.1   -rw-------   1   1   $size   Dec 17 03:36:51   l   $n"; done <"$S/blobs" ;;
  "-n 10.0.0.1 read /var/mnt/local-path/reg/"*/blobs/sha256/*) sed "s/^{/{\"is\":\"sha256:${4##*/}\",/" "$S/cluster-manifest" ;;
  *) echo "fake talosctl: $*" >&2; exit 9 ;;
esac
EOF
cat >"$TMP/bin/kubectl" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "get nodes -o json") echo '{"items":[{"metadata":{"name":"n1"},"status":{"addresses":[{"type":"InternalIP","address":"10.0.0.1"}],"nodeInfo":{"architecture":"amd64"}}},{"metadata":{"name":"n2"},"status":{"addresses":[{"type":"InternalIP","address":"10.0.0.2"}],"nodeInfo":{"architecture":"'"${ARCH2:-amd64}"'"}}}]}' ;;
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
  cfg="$(cat)" fmt="$(sed -E 's/.* -w ([^ ]*( %\{url\})?).*/\1/; s/\\n$//' <<<"$a")"
  # say STATUS EXITCODE/SIZE URL: the line in the format that -w asks for, as curl does.
  say() { local l="$fmt"; l="${l//%\{http_code\}/$1}" l="${l//%\{exitcode\}/${2%/*}}" l="${l//%\{size_download\}/${2#*/}}"; echo "${l//%\{url\}/$3}"; }
  grep -q '^header = "Authorization: Bearer tok"$' <<<"$cfg" || { echo 401; exit; }
  # Each url with its output, in order. Digest 2 is a list whose child for the nodes is digest 22; every
  # other manifest has config 30 and layer 31. A blob counts by its first byte (206).
  paste -d' ' <(sed -n 's/^url = "\(.*\)"$/\1/p' <<<"$cfg") <(sed -n 's/^output = "\(.*\)"$/\1/p' <<<"$cfg") | while read -r u o; do
    n="${u##*/}"; code=200
    grep -qF "$n" "$S/lost" && code="${LOST_CODE:-404}"
    if [[ "$u" == */blobs/* ]]; then
      [[ "$a" == *"-r 0-0"* ]] || code=999
      [[ $code != 200 ]] || code=206
      say "$code" "${CUT:-0/1}" "$u"; continue
    fi
    if [[ $code != 200 ]]; then echo '{"errors":[]}' >"$o"
    elif [[ "$n" == "$(printf 'sha256:%064d' 2)" ]]; then sed "s/^{/{\"is\":\"$n\",/" "$S/list-manifest" >"$o"
    else sed "s/^{/{\"is\":\"$n\",/" "$S/manifest" >"$o"; fi
    say "$code" "${MCUT:-0}/1" "$u"
  done
elif [[ "$a" == *"https://auth.test/token"* ]]; then
  while [[ $# -gt 0 ]]; do [[ "$1" == -o ]] && echo '{"token":"tok"}' >"$2"; shift; done
  printf '%s' "${TOKEN_CODE:-200}"
else printf 'HTTP/2 401 \r\nwww-authenticate: Bearer realm="https://auth.test/token",service="reg"\r\n\r\n'; fi
EOF
printf '#!/usr/bin/env bash\nexit 0\n' >"$TMP/bin/sleep"
# sha256sum: the fakes write the digest that was asked for into each manifest.
cat >"$TMP/bin/sha256sum" <<'EOF'
#!/usr/bin/env bash
[[ "$*" == "-c --status" ]] || exit 9
read -r want file; grep -qF "\"is\":\"sha256:$want\"" "$file"
EOF
# The fakes themselves use the real tools, also when the check gets a broken one.
for f in talosctl kubectl curl sha256sum; do { echo '#!/usr/bin/env bash'; echo 'PATH="$REAL"'; sed 1d "$TMP/bin/$f"; } >"$TMP/bin/x"; mv "$TMP/bin/x" "$TMP/bin/$f"; done
# broken_tool NAME: a tool that fails as with an I/O error at its call number $BREAK_AT, or at every call (all).
broken_tool() {
  rm -f "$TMP/broken/"*
  cat >"$TMP/broken/$1" <<'EOF'
#!/usr/bin/env bash
PATH="$REAL" t="${0##*/}"
echo x >>"$S/calls-$t"; n="$(grep -c x "$S/calls-$t")"
[[ "$BREAK_AT" != all && "$BREAK_AT" != "$n" ]] || { echo "$t: Input/output error" >&2; exit 2; }
exec "$t" "$@"
EOF
  chmod +x "$TMP/broken/$1"
}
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
  echo "{\"config\":{\"digest\":\"$(d 30)\",\"size\":7},\"layers\":[{\"digest\":\"$(d 31)\",\"size\":9}]}" | tee "$S/manifest" >"$S/cluster-manifest"
  echo "{\"manifests\":[{\"digest\":\"$(d 21)\",\"platform\":{\"os\":\"linux\",\"architecture\":\"arm64\"}},{\"digest\":\"$(d 22)\",\"platform\":{\"os\":\"linux\",\"architecture\":\"amd64\"}}]}" >"$S/list-manifest"
  for n in "$(d 30) 7" "$(d 31) 9"; do echo "${n#sha256:}"; done >"$S/blobs"
  echo "{\"manifests\":[{\"digest\":\"$(d 4)\"}]}" >"$S/${APP//\//_}_index.json"
  echo "{\"manifests\":[{\"digest\":\"$(d 5)\"}]}" >"$S/ruum-base_node22_index.json"
}
run() { RC=0; OUT="$(env PATH="$TMP/bin:$PATH" KUBECONFIG=/none TALOSCONFIG=/none KUBE_READ_PAUSE=0 "$@" bash "$CHECK" 2>&1)" || RC=$?; }
is() { # is CODE TEXT DESCRIPTION
  [[ $RC == "$1" && "$OUT" == *"$2"* ]] && { [[ $1 == 0 ]] || [[ "$OUT" != *"every image can be pulled again"* ]]; } && ok "$3" || bad "$3 (exit $RC, want $1): $OUT"
}

reset; run
is 0 "image-gc-check: every image can be pulled again" "every image can come back: passes"
is 0 "PASS ghcr.io/x/y: all 3 can be pulled, with every layer" "the images of all nodes are asked for"
[[ "$OUT" != *pause* && ! -f "$S/sql" ]] && ok "a pinned image is left out, and the database is not asked for nothing" || bad "pinned or the database: $OUT"
reset; d 7 >"$S/lost"; run; is 1 "FAIL ghcr.io/x/y@$(d 7) can no longer be pulled (HTTP 404)" "a public image that is gone from its registry fails"
reset; d 7 >"$S/lost"; run LOST_CODE=503; is 2 "NOT READ ghcr.io/x/y@$(d 7): HTTP 503" "a registry that answers 503 is no result"
reset; d 31 >"$S/lost"; run; is 1 "FAIL ghcr.io/x/y@$(d 7) can no longer be pulled: the part $(d 31) is gone (HTTP 404)" "a public image whose manifest is there but a layer is gone fails"
reset; d 31 >"$S/lost"; run LOST_CODE=503; is 2 "NOT READ ghcr.io/x/y@$(d 7): its part $(d 31): HTTP 503" "a layer that cannot be asked for is no result"
reset; d 22 >"$S/lost"; run; is 1 "FAIL ghcr.io/x/y@$(d 22) can no longer be pulled (HTTP 404)" "a list whose manifest for the nodes is gone fails"
[[ "$OUT" != *"$(d 21)"* && "$OUT" != *"$REG/ruum-base/node22@$(d 5) cannot"* ]] && ok "the manifest for another processor does not count" || bad "another processor: $OUT"
reset; d 21 >"$S/lost"; run; is 0 "every image can be pulled again" "a list that lost only another processor's manifest passes"
reset; echo '{"manifests":[]}' >"$S/list-manifest"; run; is 2 "NOT READ ghcr.io/x/y@$(d 2): its manifest has another form" "a list without the nodes' processor is no result"
reset; echo '{"x":1}' >"$S/manifest"; run; is 2 "its manifest has another form" "a manifest of another form is no result"
reset; echo 'a login page' >"$S/manifest"; run; is 2 "the answer is not the whole manifest" "an answer that is not the manifest of that digest is no result"
reset; run MCUT=18; is 2 "the answer is not the whole manifest" "a manifest whose transfer broke is no result"
reset; run CUT=18/0; is 2 "its part $(d 31): HTTP 206" "a layer whose transfer broke is no result, whatever its status"
reset; run CUT=0/0; is 2 "its part $(d 31): HTTP 206" "a layer without a byte is no result"
reset; run ARCH2=arm64; is 2 "NOT READ the processor of the nodes" "nodes with two kinds of processor are no result"
reset; run NET_FAIL=1; is 2 "INCOMPLETE" "a registry that cannot be reached is no result"
reset; run TOKEN_CODE=403; is 1 "cannot be pulled without a login (HTTP 403)" "a private image fails"
reset; run TOKEN_CODE=500; is 2 "gives no token (HTTP 500)" "a token service with an error is no result"
reset; { cat "$S/list-n2"; row "$(d 92)" "$(d 8)"; } >"$S/l"; mv "$S/l" "$S/list-n2"; run; is 1 "FAIL n2: the image $(d 8) has no registry" "an image from no registry fails"
reset; echo 'something else' >"$S/list-n2"; run; is 2 "NOT READ n2: the list of images has another form" "a list of another form is no result"
reset; rm "$S/list-n2"; run; is 2 "NOT READ n2: its images" "a node whose list cannot be read is no result"
reset; rm "$S/ruum-base_node22_index.json"; run; is 1 "ruum-base/node22@$(d 5) is not in the cluster registry" "a base image that only the nodes have fails"
reset; run; is 0 "for the pull test of the hand steps: $REG/$APP@$(d 4)" "names an app image for the pull test"
reset; echo "$(d 30) 7" | sed 's/^sha256://' >"$S/blobs"; run; is 1 "$REG/$APP@$(d 4) cannot be pulled: the cluster registry lost its part $(d 31)" "an image of the cluster registry whose layer is gone fails"
reset; sed -i.b 's/ 9$/ 8/' "$S/blobs"; run; is 1 "the cluster registry lost its part $(d 31)" "a layer of another size (cut off) fails"
reset; echo 'damaged' >"$S/cluster-manifest"; run; is 1 "holds a damaged manifest" "a damaged manifest in the cluster registry fails"
reset; touch "$S/ls-fail"; run; is 2 "its parts in the cluster registry" "a registry whose layers cannot be listed is no result"
reset; run READY=; is 1 "FAIL the cluster registry does not run" "a cluster registry that is down fails"
reset; touch "$S/read-fail"; run; is 2 "of the cluster registry: error reading" "a registry volume that cannot be read is no result"
gone() { reset; echo '{"manifests":[]}' >"$S/${APP//\//_}_index.json"; }
gone; run; is 0 "PASS 1 app images are only on the nodes, and nothing can start them" "an app image that nothing can start any more may go"
grep -qF "in ('$(d 4)')" "$S/sql" && grep -qF 'default_transaction_read_only=on' "$S/sql" && grep -qF -- "->> 'artifacts_reclaimed_at') is null and (image_swept_at is null or" "$S/sql" && grep -qF 'from sandbox_slots s' "$S/sql" && grep -qF 's.lease_until > now()' "$S/sql" && ok "the database is asked for this image, read only, with every rule of the sweep" || bad "the query: $(cat "$S/sql")"
gone; run ROWS="read\nkept $(d 4) ready until 2026-12-24 16:14\n"; is 1 "FAIL the app image $(d 4) is not in the cluster registry, and the platform keeps it (ready until 2026-12-24 16:14 UTC)" "an app image that only the nodes have and the platform keeps fails"
gone; run DB_FAIL=1; is 2 "NOT READ which images the platform still keeps" "a database that cannot be asked is no result"
gone; run ROWS=; is 2 "NOT READ which images the platform still keeps" "an empty answer of the database is no result"
# Review of OPS-12 (Kimi, finding 1): a tool that fails in the middle leaves images without an answer. That is
# never "every image can be pulled again", also with images that only the nodes have. BREAK_CALLS="$(seq 1 45)"
# breaks every single call (minutes; done by hand for the review; there one failed jq of an index.json passes,
# rightly: that read is made again).
for tool in sort grep sed awk jq; do
  broken_tool "$tool"
  for at in ${BREAK_CALLS:-all 1 2 3}; do
    for case in reset gone; do
      $case; run PATH="$TMP/broken:$TMP/bin:$REAL" BREAK_AT="$at"
      calls="$(cat "$S/calls-$tool" 2>/dev/null | wc -l | tr -d ' ')"
      if [[ $at != all && "$calls" -lt "$at" ]]; then continue; fi
      [[ $RC != 0 && "$OUT" != *"every image can be pulled again"* ]] && ok "a broken $tool (call: $at, $case) is no pass" || bad "a broken $tool (call: $at, $case) passes: $OUT"
    done
  done
done
gone; run ROWS="read\nsomething else\n"; is 2 "its answer has another form" "an answer of the database of another form is no result"
[[ $failed == 0 ]] && echo "image-gc: all passed"
exit "$failed"

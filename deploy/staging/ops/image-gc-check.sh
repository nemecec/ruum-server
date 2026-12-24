#!/usr/bin/env bash
# What the kubelet's clean-up of images may remove, before it is made to start earlier (card OPS-12,
# backlog O-85). Reads only. By hand, before the hand steps of README "Room on the nodes' disks":
#
#   deploy/staging/tool.sh bash deploy/staging/ops/image-gc-check.sh
#
# The clean-up removes any image that no container on the node uses, except a pinned one (pause). An
# image in use today can be unused tomorrow, so EVERY image of every node that is not pinned must still
# be where it came from, by its digest:
# - an image of a public registry: that registry gives, without a login, its manifest, the manifest
#   for the nodes' processor when the first one is a list, and the first byte of its config and of every
#   layer;
# - an image of the cluster registry: the registry runs, and its volume holds the manifest (named in the
#   index.json of the repository), its config and every layer with the size that the manifest names. One
#   that is not there passes only when nothing can start it any more: the platform's database names no
#   release, no open preview and no running sandbox with it, and the platform itself has let its image go
#   (its sweep; a rebuild that replaced a lost image leaves no row). Base images have no such rule.
# What it does not prove: that a node can log in at the cluster registry. The hand steps pull one image for
# that; the check names one.
# Talos's own images (etcd, the kubelet) are in the containerd namespace "system"; the kubelet sees
# only the namespace "cri", so they are not listed here.
#
# Prints PASS and FAIL lines. Exit 0 when every image can come back, 1 on a FAIL (do not do the hand
# steps), 2 when something could not be read or asked (run it again: never a pass).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export KUBECONFIG="${KUBECONFIG:-$WORK/kubeconfig}" TALOSCONFIG="${TALOSCONFIG:-$WORK/talosconfig}"
# shellcheck source=kube-read.sh
. "$HERE/kube-read.sh"
TMP="$(mktemp -d)"
trap 'kread_cleanup; rm -rf "$TMP"' EXIT
CLUSTER_REGISTRY=registry.ruum.internal:5000
ACCEPT='application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json'
REF_RE='^([a-z0-9.-]+(:[0-9]+)?)/([a-z0-9._/-]+)@(sha256:[0-9a-f]{64})$'
failed=0 unread=0
pass() { printf 'PASS %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
notread() { printf 'NOT READ %s\n' "$*"; unread=1; }
finish() {
  if [[ $failed != 0 ]]; then echo "image-gc-check: FAILED (an image could be lost: do not change the clean-up)"; exit 1
  elif [[ $unread != 0 ]]; then echo "image-gc-check: INCOMPLETE (something could not be read, not a check result: run it again)"; exit 2
  fi
  echo "image-gc-check: every image can be pulled again"
  exit 0
}

# 1. The images of every node.
if ! nodes="$(kread --nonempty kubectl get nodes -o json | tee "$TMP/nodes.json" |
  jq -er '.items[] | "\(.metadata.name) \([.status.addresses[] | select(.type == "InternalIP") | .address][0])"')"; then
  notread "the nodes: $(kread_err)"; finish
fi
ARCH="$(jq -r '[.items[].status.nodeInfo.architecture // "none"] | unique | join(" ")' "$TMP/nodes.json")"
[[ "$ARCH" =~ ^[a-z0-9]+$ && "$ARCH" != none ]] || { notread "the processor of the nodes ('${ARCH//[^a-z0-9 ]/?}')"; finish; }
: >"$TMP/refs"
while read -r name ip; do
  if ! [[ "$ip" =~ ^[0-9]+(\.[0-9]+){3}$ ]]; then notread "$name: it has no private address"; continue; fi
  if ! kread --nonempty talosctl -n "$ip" image list --namespace cri >"$TMP/list" </dev/null; then notread "$name: its images: $(kread_err)"; continue; fi
  # Columns NODE IMAGE DIGEST SIZE LABELS; an image has one row per name. A digest without any name
  # of the form repository@digest came from no registry.
  awk 'NR == 1 { if ($2 != "IMAGE" || $3 != "DIGEST") exit 3; next }
    NF { if ($3 !~ /^sha256:/) exit 3; seen[$3] = 1
      if (/io\.cri-containerd\.pinned=pinned/) pin[$3] = 1
      if ($2 ~ /@sha256:/) { n = $2; sub(/.*@/, "", n); if (n == $3) ref[$2] = $3 } }
    END { for (r in ref) { has[ref[r]] = 1; if (!(ref[r] in pin)) print "ref " r }
      for (d in seen) { if (d in pin) p++; else { c++; if (!(d in has)) print "none " d } }
      print "count " c + 0 " " p + 0 }' "$TMP/list" >"$TMP/node"
  rc=$? count="$(sed -n 's/^count //p' "$TMP/node")"
  if [[ $rc != 0 ]] || ! [[ "$count" =~ ^[1-9][0-9]*\ [0-9]+$ ]]; then notread "$name: the list of images has another form"; continue; fi
  while read -r d; do bad "$name: the image $d has no registry that it came from"; done < <(sed -n 's/^none //p' "$TMP/node")
  sed -n 's/^ref //p' "$TMP/node" >>"$TMP/refs"
  echo "     $name: ${count% *} images that the clean-up may remove when unused, ${count#* } pinned"
done <<<"$nodes"
sort -u "$TMP/refs" -o "$TMP/refs"
while read -r ref; do [[ "$ref" =~ $REF_RE ]] || notread "an image name of another form: ${ref//[^a-zA-Z0-9.:@\/_-]/?}"; done <"$TMP/refs"
grep -E "$REF_RE" "$TMP/refs" >"$TMP/all"

# 2. The public registries. ask REPOSITORY: one HEAD per digest of that repository; the token goes to
# curl in a config on stdin, never in argv.
ask() {
  local repo="$1" host path api head realm service token="" d c code good=0 digests children
  host="${repo%%/*}" path="${repo#*/}" api="${repo%%/*}"
  [[ "$host" != docker.io ]] || api=registry-1.docker.io
  mapfile -t digests < <(awk -v r="$repo@" 'index($0, r) == 1 { print substr($0, length(r) + 1) }' "$TMP/all")
  if ! head="$(curl -sSI --max-time 30 --retry 2 "https://$api/v2/$path/manifests/${digests[0]}" 2>"$TMP/err" | tr -d '\r')"; then
    notread "$repo: $(tail -n 1 "$TMP/err")"; return
  fi
  if [[ "$(head -n 1 <<<"$head")" =~ \ 401 ]]; then
    head="$(grep -i '^www-authenticate: *bearer ' <<<"$head" | head -n 1)"
    [[ "$head" =~ realm=\"(https://[^\"]+)\" ]] || { notread "$repo: the registry asks for a login of another form"; return; }
    realm="${BASH_REMATCH[1]}" service=""
    [[ "$head" =~ service=\"([^\"]+)\" ]] && service="${BASH_REMATCH[1]}"
    code="$(curl -sS --max-time 30 --retry 2 -o "$TMP/token" -w '%{http_code}' -G "$realm" --data-urlencode "service=$service" --data-urlencode "scope=repository:$path:pull" 2>"$TMP/err")"
    case "$code" in
      200) token="$(jq -er '.token // .access_token | select(type == "string" and length > 0)' "$TMP/token" 2>/dev/null)" || { notread "$repo: the registry gives no token"; return; } ;;
      401 | 403 | 404) bad "$repo: it cannot be pulled without a login (HTTP $code); images on the nodes: ${#digests[@]}"; return ;;
      *) notread "$repo: the registry gives no token (HTTP ${code:-000})"; return ;;
    esac
  fi
  rm -rf "$TMP/m"; mkdir "$TMP/m"
  # The manifests; of a list also the one for the nodes.
  manifests "${digests[@]}"
  : >"$TMP/chain"
  for d in "${digests[@]}"; do
    parts "$TMP/m/${d#sha256:}" >"$TMP/parts" 2>/dev/null || { [[ ! -f "$TMP/m/${d#sha256:}" ]] || notread "$repo@$d: its manifest has another form"; continue; }
    sed "s/^/$d /" "$TMP/parts" >>"$TMP/chain"
  done
  mapfile -t children < <(awk '$2 == "child" { print $3 }' "$TMP/chain" | sort -u)
  if [[ ${#children[@]} != 0 ]]; then
    manifests "${children[@]}"
    while read -r d _ c; do
      parts "$TMP/m/${c#sha256:}" >"$TMP/parts" 2>/dev/null && ! grep -q '^child ' "$TMP/parts" ||
        { [[ ! -f "$TMP/m/${c#sha256:}" ]] || notread "$repo@$d: its manifest for the nodes has another form"; continue; }
      sed "s/^/$d /" "$TMP/parts" >>"$TMP/chain"
    done < <(awk '$2 == "child"' "$TMP/chain")
  fi
  # The first byte of each config and layer, received without an error: neither a redirect nor a status
  # alone proves anything.
  awk '$2 == "blob" { print $3 }' "$TMP/chain" | sort -u >"$TMP/blobs"
  while read -r d; do printf 'url = "https://%s/v2/%s/blobs/%s"\noutput = "/dev/null"\n' "$api" "$path" "$d"; done <"$TMP/blobs" >"$TMP/urls"
  : >"$TMP/codes"
  [[ ! -s "$TMP/urls" ]] || { bearer; cat "$TMP/urls"; } |
    curl -sSL --max-time 300 --retry 2 -K - -r 0-0 --parallel --parallel-max 8 -w '%{http_code}/%{exitcode}/%{size_download} %{url}\n' >"$TMP/codes" 2>"$TMP/err"
  for d in "${digests[@]}"; do
    [[ -f "$TMP/lost/${d#sha256:}" ]] && continue
    code="$(awk -v d="$d" '
      FNR == NR { n = $2; sub(/.*\//, "", n); code[n] = $1; next }
      $1 != d { next }
      $2 == "child" { child = $3 }
      $2 == "blob" { blobs++; split(code[$3], c, "/"); if (c[1] ~ /^(401|403|404|410)$/) gone = c[1] " " $3
        else if ((c[1] != 200 && c[1] != 206) || c[2] != "0" || !(c[3] > 0)) odd = (c[1] == "" ? "000" : c[1]) " " $3 }
      END { if (gone) print "gone " gone; else if (odd) print "odd " odd; else if (!blobs) print "none"; else print "good" }' "$TMP/codes" "$TMP/chain")"
    c="$(awk -v d="$d" '$1 == d && $2 == "child" { print $3; exit }' "$TMP/chain")"
    if [[ "$code" == good ]]; then good=$((good + 1))
    elif [[ "$code" == gone\ * ]]; then bad "$repo@$d can no longer be pulled: the part ${code##* } is gone (HTTP $(cut -d' ' -f2 <<<"$code"))"
    elif [[ "$code" == odd\ * ]]; then notread "$repo@$d: its part ${code##* }: HTTP $(cut -d' ' -f2 <<<"$code")"
    elif [[ -n "$c" && -f "$TMP/lost/${c#sha256:}" ]]; then : # manifests has said it
    else notread "$repo@$d: no config and layers to ask for"; fi
  done
  [[ $good != "${#digests[@]}" ]] || pass "$repo: all $good can be pulled, with every layer"
}
# manifests DIGEST...: puts the manifests that the registry gives into $TMP/m, and names the others (of the
# repository of `ask`), each once, in $TMP/lost.
manifests() {
  local d code n=0
  for d in "$@"; do printf 'url = "https://%s/v2/%s/manifests/%s"\noutput = "%s"\n' "$api" "$path" "$d" "$TMP/m/${d#sha256:}"; done >"$TMP/urls"
  { bearer; cat "$TMP/urls"; } |
    curl -sSL --max-time 300 --retry 2 -K - -H "Accept: $ACCEPT" -w '%{http_code}/%{exitcode}\n' >"$TMP/codes" 2>"$TMP/err"
  for d in "$@"; do
    n=$((n + 1)); code="$(sed -n "${n}p" "$TMP/codes")"
    # The answer is the manifest only when it has its digest.
    [[ "$code" != 200/0 ]] || ! is_digest "$d" "$TMP/m/${d#sha256:}" || continue
    code="${code%/*}"
    rm -f "$TMP/m/${d#sha256:}"; : >"$TMP/lost/${d#sha256:}"
    case "$code" in
      401 | 403 | 404 | 410) bad "$repo@$d can no longer be pulled (HTTP $code)" ;;
      200) notread "$repo@$d: the answer is not the whole manifest" ;;
      *) notread "$repo@$d: HTTP ${code:-000}" ;;
    esac
  done
}
# is_digest DIGEST FILE: the file is what the digest names.
is_digest() { printf '%s  %s\n' "${1#sha256:}" "$2" | sha256sum -c --status 2>/dev/null; }
bearer() { [[ -z "$token" ]] || printf 'header = "Authorization: Bearer %s"\n' "$token"; }
# parts FILE: of a manifest "blob <digest> <size>" for its config and each layer; of a list
# "child <digest>" for the nodes' processor. Fails on another form.
parts() {
  jq -er --arg arch "$ARCH" 'def d: select(type == "string" and test("^sha256:[0-9a-f]{64}$"));
    if (.manifests | type) == "array" then [.manifests[] | select(.platform.os == "linux" and .platform.architecture == $arch) | .digest | d] | select(length > 0) | "child \(.[0])"
    else [.config, .layers[]] | (map(.digest | d) | length) as $n | select($n == length and $n > 1) | .[] | "blob \(.digest) \(.size)" end' "$1"
}
mkdir "$TMP/lost"
while read -r repo; do ask "$repo"; done < <(grep -v "^$CLUSTER_REGISTRY/" "$TMP/all" | sed 's/@.*//' | sort -u)

# 3. The cluster registry.
grep "^$CLUSTER_REGISTRY/" "$TMP/all" >"$TMP/own" || finish
ready="$(kread kubectl -n ruum-registry get deployment ruum-registry -o 'jsonpath={.status.readyReplicas}')" || { notread "the cluster registry: $(kread_err)"; finish; }
[[ "${ready//[[:space:]]/}" == 1 ]] && pass "the cluster registry runs" || bad "the cluster registry does not run: no app image can be pulled now"
where="$(kread --nonempty kubectl get pv -o json |
  jq -er '[.items[] | select(.spec.claimRef.namespace == "ruum-registry" and .spec.claimRef.name == "ruum-registry-data" and .status.phase == "Bound")]
    | select(length == 1)[0].spec | "\(.nodeAffinity.required.nodeSelectorTerms[0].matchExpressions[0].values[0]) \(.hostPath.path // .local.path)"')" ||
  { notread "the volume of the cluster registry"; finish; }
node_ip="$(awk -v n="${where%% *}" '$1 == n { print $2 }' <<<"$nodes")"; volume="${where#* }"
[[ -n "$node_ip" && "$volume" == /var/mnt/* ]] || { notread "the volume of the cluster registry is at another place"; finish; }
there=0 gone=() try_ref=""
# blob PATH: the file into $TMP/manifest, byte for byte (kread ends its output with a new line, and the
# digest is of the bytes).
blob() {
  local try
  for try in 1 2 3; do
    ! talosctl -n "$node_ip" read "$1" >"$TMP/manifest" </dev/null 2>"$TMP/err" || [[ ! -s "$TMP/manifest" ]] || return 0
    [[ $try == 3 ]] || sleep "$KUBE_READ_PAUSE"
  done
  return 1
}
while read -r repo; do
  mapfile -t digests < <(awk -v r="$CLUSTER_REGISTRY/$repo@" 'index($0, r) == 1 { print substr($0, length(r) + 1) }' "$TMP/own")
  held="" state=""
  for try in 1 2 3; do
    if out="$(talosctl -n "$node_ip" read "$volume/$repo/index.json" </dev/null 2>"$TMP/err")"; then
      held="$(jq -er '.manifests | map(.digest) | join(" ")' <<<"$out" 2>/dev/null)" && state="read" || echo "its index.json has another form" >"$TMP/err"
    elif grep -qF "/$repo/index.json: no such file or directory" "$TMP/err"; then state=none # the registry has no such repository
    fi
    [[ -z "$state" && $try != 3 ]] || break
    sleep "$KUBE_READ_PAUSE"
  done
  [[ -n "$state" ]] || { notread "the repository $repo of the cluster registry: $(tail -n 1 "$TMP/err")"; continue; }
  files="" ; echo "its files could not be listed" >"$TMP/err"
  [[ -z "$held" ]] || files="$(kread --nonempty talosctl -n "$node_ip" ls -l "$volume/$repo/blobs/sha256" </dev/null | awk 'NR > 1 { print $NF, $5 }')"
  for d in "${digests[@]}"; do
    if [[ " $held " == *" $d "* ]]; then
      if [[ -z "$files" ]] || ! blob "$volume/$repo/blobs/sha256/${d#sha256:}"; then
        notread "$repo@$d: its parts in the cluster registry: $(tail -n 1 "$TMP/err")"
      elif ! is_digest "$d" "$TMP/manifest"; then bad "$CLUSTER_REGISTRY/$repo@$d cannot be pulled: the cluster registry holds a damaged manifest"
      elif ! parts "$TMP/manifest" >"$TMP/parts" 2>/dev/null || grep -q '^child ' "$TMP/parts"; then notread "$repo@$d: its manifest has another form"
      elif lost="$(awk 'FNR == NR { size[$1] = $2; next } { n = $2; sub(/^sha256:/, "", n); if (!(n in size) || size[n] != $3) { print $2; exit } }' <(echo "$files") "$TMP/parts")" && [[ -n "$lost" ]]; then
        bad "$CLUSTER_REGISTRY/$repo@$d cannot be pulled: the cluster registry lost its part $lost"
      else there=$((there + 1)); [[ "$repo" != ruum/* ]] || try_ref="$CLUSTER_REGISTRY/$repo@$d"; fi
    elif [[ "$repo" == ruum/* ]]; then gone+=("$d")
    else bad "$CLUSTER_REGISTRY/$repo@$d is not in the cluster registry: only the nodes still have it"; fi
  done
done < <(sed "s#^$CLUSTER_REGISTRY/##; s/@.*//" "$TMP/own" | sort -u)
pass "the cluster registry holds $there of the $(wc -l <"$TMP/own" | tr -d ' ') images of its own on the nodes"
[[ -z "$try_ref" ]] || echo "     for the pull test of the hand steps: $try_ref"
[[ ${#gone[@]} -gt 0 ]] || finish
# The digests have a fixed form (REF_RE), so they are safe in the query. Only digests and states. What
# the platform keeps: the rule of the sweep (image_deployments in crates/ruum-core, apps/store/postgres.rs):
# every release of an app, also one for a rollback, a preview that has not ended, and one with a sandbox
# that runs or starts. And every row whose image the platform has not swept itself: that holds its grace
# time after the end too, whatever its length is.
list="$(printf "'%s'," "${gone[@]}")"
primary="$(kread --nonempty kubectl -n data get pods -l cnpg.io/instanceRole=primary -o 'jsonpath={.items[0].metadata.name}')" || { notread "the platform's database: $(kread_err)"; finish; }
if ! rows="$(kread --nonempty kubectl -n data exec "${primary//[[:space:]]/}" -c postgres -- env PGOPTIONS='-c default_transaction_read_only=on' \
  psql -U postgres -d ruum -tAX -v ON_ERROR_STOP=1 -c "select 'read' union all select 'kept ' || image_digest || ' ' || state || coalesce(' until ' || to_char(expires_at at time zone 'utc', 'YYYY-MM-DD HH24:MI'), '') from app_deployments where image_digest in (${list%,}) and (image_swept_at is null or (environment = 'live' and version_id is not null) or state in ('pending', 'running', 'ready') or exists (select 1 from sandbox_slots s where s.tenant_id = app_deployments.tenant_id and s.deployment_id = app_deployments.id and (s.active_until > now() or (s.pending_id is not null and s.lease_until > now()))))")" ||
  ! grep -qx read <<<"$rows"; then
  notread "which images the platform still keeps: $(kread_err)"; finish
fi
kept="$(sed -n 's/^kept //p' <<<"$rows")"
[[ -z "$kept" ]] && pass "${#gone[@]} app images are only on the nodes, and nothing can start them: the platform let them go, or a rebuild replaced them"
while read -r d state; do [[ -z "$d" ]] || bad "the app image $d is not in the cluster registry, and the platform keeps it ($state UTC)"; done <<<"$kept"
finish

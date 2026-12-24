#!/usr/bin/env bash
# What the kubelet's clean-up of images may remove, before it is made to start earlier (card OPS-12,
# backlog O-85). Reads only. By hand, before the hand steps of README "Room on the nodes' disks":
#
#   deploy/staging/tool.sh bash deploy/staging/ops/image-gc-check.sh
#
# The clean-up removes any image that no container on the node uses, except a pinned one (pause). An
# image in use today can be unused tomorrow, so EVERY image of every node that is not pinned must still
# be where it came from, by its digest:
# - an image of a public registry: that registry answers 200 for its manifest, without a login;
# - an image of the cluster registry: the registry runs, and its volume holds the manifest (the
#   index.json of the repository). One that is not there passes only when the platform's database
#   names no release and no open preview with it: nothing can start it any more (its preview ended, or
#   a rebuild replaced a lost image). Base images have no such rule: they must be there.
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
if ! nodes="$(kread --nonempty kubectl get nodes -o json |
  jq -er '.items[] | "\(.metadata.name) \([.status.addresses[] | select(.type == "InternalIP") | .address][0])"')"; then
  notread "the nodes: $(kread_err)"; finish
fi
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
  local repo="$1" host path api head realm service token="" d code good=0 n=0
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
  for d in "${digests[@]}"; do
    printf 'url = "https://%s/v2/%s/manifests/%s"\noutput = "/dev/null"\n' "$api" "$path" "$d"
  done >"$TMP/urls"
  { [[ -z "$token" ]] || printf 'header = "Authorization: Bearer %s"\n' "$token"; cat "$TMP/urls"; } |
    curl -sSIL --max-time 300 --retry 2 -K - -H "Accept: $ACCEPT" -w '%{http_code}\n' >"$TMP/codes" 2>"$TMP/err"
  for d in "${digests[@]}"; do
    n=$((n + 1)); code="$(sed -n "${n}p" "$TMP/codes")"
    case "$code" in
      200) good=$((good + 1)) ;;
      401 | 403 | 404 | 410) bad "$repo@$d can no longer be pulled (HTTP $code)" ;;
      *) notread "$repo@$d: HTTP ${code:-000}" ;;
    esac
  done
  [[ $good != "${#digests[@]}" ]] || pass "$repo: all $good can be pulled"
}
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
there=0 gone=()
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
  for d in "${digests[@]}"; do
    if [[ " $held " == *" $d "* ]]; then there=$((there + 1))
    elif [[ "$repo" == ruum/* ]]; then gone+=("$d")
    else bad "$CLUSTER_REGISTRY/$repo@$d is not in the cluster registry: only the nodes still have it"; fi
  done
done < <(sed "s#^$CLUSTER_REGISTRY/##; s/@.*//" "$TMP/own" | sort -u)
pass "the cluster registry holds $there of the $(wc -l <"$TMP/own" | tr -d ' ') images of its own on the nodes"
[[ ${#gone[@]} -gt 0 ]] || finish
# The digests have a fixed form (REF_RE), so they are safe in the query. Only digests and states. What
# the platform keeps: the rule of the sweep (image_deployments in crates/ruum-core, apps/store/postgres.rs):
# every release of an app, also one for a rollback, and a preview that has not ended.
list="$(printf "'%s'," "${gone[@]}")"
primary="$(kread --nonempty kubectl -n data get pods -l cnpg.io/instanceRole=primary -o 'jsonpath={.items[0].metadata.name}')" || { notread "the platform's database: $(kread_err)"; finish; }
if ! rows="$(kread --nonempty kubectl -n data exec "${primary//[[:space:]]/}" -c postgres -- env PGOPTIONS='-c default_transaction_read_only=on' \
  psql -U postgres -d ruum -tAX -v ON_ERROR_STOP=1 -c "select 'read' union all select 'kept ' || image_digest || ' ' || state || coalesce(' until ' || to_char(expires_at at time zone 'utc', 'YYYY-MM-DD HH24:MI'), '') from app_deployments where image_digest in (${list%,}) and ((environment = 'live' and version_id is not null) or state in ('pending', 'running', 'ready'))")" ||
  ! grep -qx read <<<"$rows"; then
  notread "which images the platform still keeps: $(kread_err)"; finish
fi
kept="$(sed -n 's/^kept //p' <<<"$rows")"
[[ -z "$kept" ]] && pass "${#gone[@]} app images are only on the nodes, and nothing can start them: their previews ended, or a rebuild replaced them"
while read -r d state; do [[ -z "$d" ]] || bad "the app image $d is not in the cluster registry, and the platform keeps it ($state UTC)"; done <<<"$kept"
finish

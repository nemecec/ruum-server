#!/usr/bin/env bash
# The data cluster and the disks of the nodes (card DATA-STG; the check of /var that backlog O-85 asks
# for). Reads only. ops/status-steps.sh runs it in status.sh --checks; by hand, with the admin kubeconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/data-cluster-check.sh
#
# 1. Every node: the free room of /var (images, logs, etcd). The kubelet starts to evict pods at 15 %.
#    FAIL within DISK_MARGIN_MB (default 200) of that, NOTE under 1000 MB above it.
#    And the two thresholds of its clean-up of unused images: as in talos/patches/cluster.yaml, else a
#    NOTE (the hand step of card OPS-12 is not done on that node); FAIL when they cannot be read.
# 2. With DATA_CLUSTER=on: the cluster is Ready, its WAL is archived, the newest base backup is younger
#    than 26 hours, its disk is less than 80 % full, the pooler runs, ruum-server has the settings, and a
#    Postgres process has its memory limit. A NOTE while no restore test of the
#    backup generation of now has passed in 35 days, a FAIL
#    when one left its copy of the customers' data behind (the cluster data-restore, older than 3 hours).
#    A NOTE for its Lease when that is older than 3 hours: the next restore test does not start (T-575).
# Prints PASS, NOTE, FAIL or SKIP lines; exit 1 on a FAIL. No name of a customer's database.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export KUBECONFIG="${KUBECONFIG:-$WORK/kubeconfig}"
# shellcheck source=kube-read.sh
. "$HERE/kube-read.sh"
trap kread_cleanup EXIT
MARGIN="${DISK_MARGIN_MB:-200}"
[[ "$MARGIN" =~ ^[0-9]{1,5}$ ]] || { echo "DISK_MARGIN_MB must be a number" >&2; exit 64; }
on="${DATA_CLUSTER:-$(sed -n 's/^DATA_CLUSTER=//p' "$HERE/../versions.env")}"
# gc_set NAME: the committed threshold of the image clean-up (empty when the patch has none).
gc_set() { sed -nE "s/^  $1: ([0-9]{1,3})\$/\1/p" "$HERE/../talos/patches/cluster.yaml"; }
gc_want="$(gc_set imageGCHighThresholdPercent) $(gc_set imageGCLowThresholdPercent)"
[[ "$gc_want" =~ ^[0-9]+\ [0-9]+$ ]] || { echo "talos/patches/cluster.yaml has no thresholds of the image clean-up" >&2; exit 64; }
fail=0
pass() { printf 'PASS %s\n' "$*"; }
note() { printf 'NOTE %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; fail=1; }
finish() { exit "$fail"; }

if ! nodes="$(kread --nonempty kubectl get nodes -o 'jsonpath={range .items[*]}{.metadata.name}{"\n"}{end}')"; then
  bad "disks: cannot list the nodes: $(kread_err)"
else
  for n in $nodes; do
    line="$(kread --nonempty kubectl get --raw "/api/v1/nodes/$n/proxy/stats/summary" |
      jq -r '.node.fs | "\(.availableBytes / 1000000 | floor) \(.capacityBytes * 0.15 / 1000000 | floor)"' 2>/dev/null)" || line=""
    read -r free evict <<<"$line"
    if ! [[ "$free" =~ ^[0-9]+$ && "$evict" =~ ^[0-9]+$ ]]; then bad "disk of $n: cannot read the kubelet's numbers: $(kread_err)"
    elif ((free < evict + MARGIN)); then bad "disk of $n: /var has $free MB free; the kubelet evicts pods at $evict MB (backlog O-85)"
    elif ((free < evict + 1000)); then note "disk of $n: /var has $free MB free, $((free - evict)) MB above the kubelet's limit (backlog O-85)"
    else pass "disk of $n: /var has $free MB free"; fi
    gc="$(kread --nonempty kubectl get --raw "/api/v1/nodes/$n/proxy/configz" |
      jq -r '.kubeletconfig | "\(.imageGCHighThresholdPercent) \(.imageGCLowThresholdPercent)"' 2>/dev/null)" || gc=""
    if ! [[ "$gc" =~ ^[0-9]+\ [0-9]+$ ]]; then bad "disk of $n: cannot read when the kubelet removes unused images: $(kread_err)"
    elif [[ "$gc" != "$gc_want" ]]; then note "disk of $n: the kubelet removes unused images above ${gc% *} % of /var, down to ${gc#* } %; wanted: above ${gc_want% *} %, down to ${gc_want#* } % (README \"Room on the nodes' disks\": the hand step is not done)"
    else pass "disk of $n: the kubelet removes unused images above ${gc% *} % of /var, down to ${gc#* } %"; fi
  done
fi

case "$on" in
  on) ;;
  off) echo "SKIP the data cluster: DATA_CLUSTER is off (versions.env)"; finish ;;
  *) bad "DATA_CLUSTER in versions.env is not on or off"; finish ;;
esac
if ! c="$(kread --nonempty kubectl -n ruum-data get cluster data -o json)"; then bad "data cluster: cannot read it: $(kread_err)"; finish; fi
cond() { jq -r --arg t "$1" '[.status.conditions[]? | select(.type == $t) | .status][0] // "unknown"' <<<"$c"; }
[[ "$(cond Ready)" == True ]] && pass "data cluster: Ready" || bad "data cluster: not Ready ($(jq -r '.status.phase // "no phase"' <<<"$c"))"
[[ "$(cond ContinuousArchiving)" == True ]] && pass "data cluster: the WAL is archived" || bad "data cluster: the WAL is not archived: new data has no backup, and the disk fills"
if ! b="$(kread kubectl -n ruum-data get backups -o json)"; then bad "data cluster: cannot read the backups: $(kread_err)"; else
  age="$(jq -r '[.items[]? | select(.spec.cluster.name == "data" and .status.phase == "completed") | .status.stoppedAt | select(. != null) | sub("\\.[0-9]+"; "") | fromdateiso8601] | max // 0 | ((now - .) / 3600 | floor)' <<<"$b" 2>/dev/null)" || age=""
  [[ "$age" =~ ^[0-9]+$ ]] && ((age < 26)) && pass "data cluster: the newest base backup is $age hours old" || bad "data cluster: no base backup of the last 26 hours"
fi
pod="$(jq -r '.status.currentPrimary // ""' <<<"$c")"
if ! [[ "$pod" =~ ^data-[0-9]+$ ]]; then bad "data cluster: no primary"; else
  # The program is a constant; nothing of a customer is read.
  got="$(kread --nonempty kubectl -n ruum-data exec "$pod" -c postgres -- bash -c 'df -P /var/lib/postgresql/data | awk "NR == 2 { print \$5 + 0, \$1 }"; awk "/^Max data size/ { print \$4 }" "/proc/$(head -1 /var/lib/postgresql/data/pgdata/postmaster.pid)/limits"')" || got=""
  read -r used dev <<<"$(head -n 1 <<<"$got")"; limit="$(sed -n 2p <<<"$got")"
  if ! [[ "$used" =~ ^[0-9]+$ ]]; then bad "data cluster: cannot read its disk: $(kread_err)"
  elif ((used >= 80)); then bad "data cluster: its disk is $used % full: Postgres stops when it is full (README \"The data cluster\")"
  else pass "data cluster: its disk ($dev) is $used % full"; fi
  [[ "$limit" =~ ^[0-9]+$ ]] && pass "data cluster: a Postgres process has at most $((limit / 1048576)) MiB of its own memory" ||
    bad "data cluster: a Postgres process has no memory limit (backlog T-401)"
fi
ready="$(kread kubectl -n ruum-data get deployment data-pooler -o 'jsonpath={.status.readyReplicas}')" || ready=""
[[ "${ready//[[:space:]]/}" == 1 ]] && pass "data cluster: the pooler runs" || bad "data cluster: the pooler does not run"
# Names of keys only: the values stay in the cluster.
keys="$(kread --nonempty kubectl -n ruum get secret ruum-data-cluster -o 'go-template={{range $k, $v := .data}}{{$k}} {{end}}')" || keys=""
[[ " $keys " == *" RUUM_DBHOST_URL "* && " $keys " == *" RUUM_KUBE_POOLER "* ]] && pass "data cluster: ruum-server has its settings" ||
  bad "data cluster: the Secret ruum/ruum-data-cluster is missing or not whole: run the platform step"
gen="$(jq -r '.spec.plugins[0].parameters.serverName // ""' <<<"$c")"
result="$(kread kubectl -n ruum-data get configmap restore-test --ignore-not-found -o 'jsonpath={.data.passed}{" "}{.data.generation}')" || result=""
read -r tested tested_gen <<<"$result"
if ! [[ "$tested" =~ ^[0-9]{4}(-[0-9]{2}){2}T([0-9]{2}:){2}[0-9]{2}Z$ ]] || ! jq -en --arg t "$tested" 'now - ($t | fromdateiso8601) | . >= 0 and . < 35 * 86400' >/dev/null; then
  note "data cluster: no restore test passed in the last 35 days (ops/restore-test-data.sh)"
elif [[ -z "$gen" || "$tested_gen" != "$gen" ]]; then
  note "data cluster: the restore test of $tested was for another generation of the backups (${tested_gen:-none}, now ${gen:-unknown}): run ops/restore-test-data.sh"
else pass "data cluster: the restore test passed on $tested"; fi
if ! copy="$(kread kubectl -n ruum-data get cluster data-restore --ignore-not-found -o 'jsonpath={.metadata.creationTimestamp}')"; then
  bad "data cluster: cannot look for a left data-restore: $(kread_err)"
elif copy="${copy//[[:space:]]/}"; [[ -n "$copy" ]]; then
  if jq -en --arg t "$copy" 'now - ($t | fromdateiso8601) < 3 * 3600' >/dev/null 2>&1; then note "data cluster: a restore test runs since $copy"
  else bad "data cluster: a restore test left its copy of the customers' data (since $copy): kubectl -n ruum-data delete cluster data-restore"; fi
fi
if ! lease="$(kread kubectl -n ruum-data get lease data-restore-test --ignore-not-found -o 'jsonpath={.spec.acquireTime}')"; then
  bad "data cluster: cannot look for a left Lease of a restore test: $(kread_err)"
elif lease="${lease//[[:space:]]/}"; [[ -n "$lease" ]] &&
  ! jq -en --arg t "$lease" 'now - ($t | sub("\\.[0-9]+"; "") | fromdateiso8601) | . >= 0 and . < 3 * 3600' >/dev/null 2>&1; then
  note "data cluster: a restore test that was killed left its Lease (since $lease), so the next one does not start. When none runs: kubectl -n ruum-data delete lease data-restore-test"
fi
finish

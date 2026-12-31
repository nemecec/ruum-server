#!/usr/bin/env bash
# Tests of card CTRLSAFE, offline; tests/run.sh calls it. With a folder of rendered charts
# (platform.yaml, digest.yaml, changed.yaml, ruum.yaml: tests/run.sh writes them) also the rendered rules.
#   - only the load balancer's address reaches the edge, and only it may say who the client is;
#   - ops/edge-source-check.sh, with a fake kubectl and talosctl;
#   - the name of the SpiceDB migration Job; where the registry goes;
#   - the deploy controller has the time to stop that its own limits need, and the platform step and
#     deploy.sh wait as long;
#   - a deploy that is stopped keeps its lock until helm ended, and nothing of it leaves its process group.
# Needs jq.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
rendered="${1:-}"

# --- one address, the same in tofu and both charts ---
lb="$(sed -nE 's/^ *lb_ip *= *"([0-9.]+)"$/\1/p' "$STG/tofu/cluster/main.tf")"
[[ -n "$lb" ]] && grep -qxF "loadBalancerIP: $lb" "$STG/charts/platform/values.yaml" &&
  grep -qxF "proxyProtocolFrom: $lb/32" "$STG/charts/ruum/values.yaml" &&
  ok "both charts name the load balancer's address of tofu ($lb), alone" || bad "the load balancer's address differs between tofu ('$lb') and the charts, or a range is trusted"

# --- the deploy controller: the stop takes at least the sum of its limits ---
main="$STG/../images/deploy-controller/main.go"
minutes() { sed -nE "s/^[[:space:]]*$1: +([0-9]+) \* time\.Minute,\$/\1/p" "$main"; }
t="$(minutes Timeout)" g="$(minutes StopGrace)" f="$(minutes FinishFor)"
grace="$(sed -nE 's/^ *terminationGracePeriodSeconds: ([0-9]+)$/\1/p' "$STG/charts/platform/templates/deploy-controller.yaml")"
[[ -n "$t" && -n "$g" && -n "$f" && -n "$grace" ]] && ((grace >= (5 + t + g + f + 3) * 60)) &&
  ok "the pod of the deploy controller may take $grace s to stop: 5 + $t + $g + $f minutes and 3 to spare" || bad "the deploy controller's pod is killed before its limits end (grace '$grace', minutes 5 + '$t' + '$g' + '$f')"

age="$(minutes MaxAge)"
window="$(sed -nE 's/^.*fromdateiso8601\) > \$now - ([0-9]+)\)$/\1/p' "$STG/k8s/apply.sh")"
waits="$(sed -nE 's/^DONE_SECONDS="\$\{RUUM_RELEASE_DONE_SECONDS:-([0-9]+)\}"$/\1/p' "$STG/ops/release-request.sh")"
for w in "the platform step:$window" "release-request.sh:$waits"; do
  [[ -n "$age" && -n "$grace" && -n "${w##*:}" ]] && ((${w##*:} >= age * 60 + grace)) &&
    ok "${w%%:*} waits for a Running request as long as a deploy can last (${w##*:} s)" || bad "${w%%:*} waits '${w##*:}' s, less than $age minutes and $grace s"
done

# --- a deploy that is stopped (SIGTERM to its process group) ---
dc="$STG/ops/deploy-chart.sh"
{
  echo 'ruum_lock_release() { echo "lock released" >>"$ORDER"; }; holder=x locked=1 tmp="$(mktemp -d)"'
  awk '/^cleanup\(\) \{/ { on = 1 } on && !/^(cleanup|  |}|#|trap )/ { exit } on' "$dc"
  echo '"$HELM"; echo "next step" >>"$ORDER"'
} >"$TMP/stopped.sh"
cat >"$TMP/slow-helm" <<'FK'
#!/usr/bin/env bash
trap 'sleep 1; echo "helm ended" >>"$ORDER"; exit 1' TERM
: >"$ORDER.up"
while :; do sleep 0.05; done
FK
chmod +x "$TMP/slow-helm"
set -m # a process group for the background job
ORDER="$TMP/order" HELM="$TMP/slow-helm" bash "$TMP/stopped.sh" &
job=$!
set +m
for _ in $(seq 1 200); do [[ -e "$TMP/order.up" ]] && break; sleep 0.05; done
kill -TERM -- "-$job"; rc=0; wait "$job" || rc=$?
sleep 1.5 # a helm that the script did not wait for writes its line now
[[ "$rc" == 143 && "$(cat "$TMP/order" 2>/dev/null)" == $'helm ended\nlock released' ]] &&
  ok "a stopped deploy releases its lock after helm ended" || bad "a stopped deploy (exit $rc): $(tr '\n' ',' <"$TMP/order")"

# The controller stops the process group of deploy-chart.sh: a command that makes its own group would go on.
# leaves FILE...: the lines with such a command.
leaves() { grep -nE '(^|[;&|(!{`]|\b(then|do|else|if|while|until|exec|command|env))[[:space:]]*(setsid|nohup|disown|timeout([[:space:]]+[^-[:space:]]|[[:space:]]+-[^-]|[[:space:]]+--[^f]))|(^|[^[:alnum:]_-])set[[:space:]]+(-[[:alpha:]]*m|-o[[:space:]]+monitor)' "$@" | grep -vE '^([^:]*:)?[0-9]+:[[:space:]]*#'; }
mapfile -t parts < <(sed -nE 's/^\. "\$HERE\/([a-z-]+\.sh)"$/\1/p' "$dc")
[[ ${#parts[@]} -ge 3 ]] && ! left="$(cd "$STG/ops" && leaves deploy-chart.sh "${parts[@]}")" &&
  ok "nothing in deploy-chart.sh and its ${#parts[@]} parts leaves the process group" || bad "a command that a stop does not reach: ${left:-(the parts of deploy-chart.sh were not found)}"
missed=""
for l in 'timeout 5 helm x' 'x | timeout -k 1 5 y' 'if ! timeout --kill-after=1 5 y; then' 'setsid x &' '(nohup x &)' 'set -m' 'set -eum' 'set -o monitor'; do leaves <<<"$l" >/dev/null || missed+="[$l] "; done
for l in 'timeout --foreground 5 helm x' 'helm upgrade --wait --timeout 10m' '# setsid x' 'set -euo pipefail'; do leaves <<<"$l" >/dev/null && missed+="[not $l] "; done
[[ -z "$missed" ]] && ok "that check knows the commands" || bad "that check is wrong for: $missed"

# --- the rendered rules ---
doc() { # file kind name: that document
  awk -v kind="$2" -v name="$3" 'function out() { if (d ~ "(^|\n)kind: " kind "\n" && d ~ "\n  name: " name "\n") printf "%s", d; d = "" }
    /^---/ { out(); next } { d = d $0 "\n" } END { out() }' "$1"
}
if [[ -n "$rendered" ]]; then
  edge="$(doc "$rendered/platform.yaml" NetworkPolicy edge-from-load-balancer)"
  [[ "$(grep -cE 'cidr:|Selector:|- from:|ipBlock' <<<"$edge")" == 3 && "$(grep -oE 'cidr: [0-9./]+' <<<"$edge")" == "cidr: $lb/32" ]] &&
    ok "only the load balancer reaches the edge" || bad "the network policy of the edge: $edge"
  [[ "$(sed -nE 's/^[[:space:]]+(allow [0-9].*)$/\1/p' "$rendered/ruum.yaml" | sort -u)" == "allow $lb/32" ]] &&
    ok "Caddy takes the client's address only from the load balancer" || bad "Caddy's proxy protocol list is wider than the load balancer"

  job() { grep -oE '^  name: spicedb-migrate-.*$' "$rendered/$1.yaml" | sed 's/^  name: //'; }
  a="$(job platform)" b="$(job digest)" c="$(job changed)" again="$(job again)"
  [[ "$a" =~ ^spicedb-migrate-[0-9a-f]{12}$ && "$b" =~ ^spicedb-migrate-[0-9a-f]{12}$ && "$a" == "$again" ]] &&
    ok "the SpiceDB migration Job has a short name, also with an image by digest" || bad "the name of the SpiceDB migration Job: '$a', '$b', '$again'"
  [[ "$a" != "$b" && "$a" != "$c" && "$b" != "$c" ]] &&
    ok "another image or another field makes another Job" || bad "a changed SpiceDB migration Job keeps its name ($a, $b, $c): helm cannot change a Job"
  j="$(doc "$rendered/platform.yaml" Job "$a")"
  ! grep -q 'helm.sh/hook' <<<"$j" && grep -q 'memory: 256Mi' <<<"$j" && grep -qF 'args: [migrate, head]' <<<"$j" && grep -q 'runAsNonRoot: true' <<<"$j" &&
    ok "the Job is no hook (a new cluster has no Postgres before the chart) and has limits" || bad "the SpiceDB migration Job: $j"

  # shellcheck disable=SC2016
  own="$(awk 'BEGIN { RS = "---" } /kind: Role\n/ && /\n  name: deploy-controller\n/ && /\n  namespace: ruum-deploy\n/' "$rendered/platform.yaml" | grep -vE '^ *#')"
  grep -A1 -F 'resources: [pods]' <<<"$own" | grep -qxF '    verbs: [get]' && [[ "$(grep -c 'pods' <<<"$own")" == 1 ]] &&
    ok "the deploy controller may read the pods of its own namespace, no more" || bad "the controller's Role in ruum-deploy: $own"

  r="$(doc "$rendered/platform.yaml" Deployment ruum-registry)"
  grep -A9 'podAntiAffinity:' <<<"$r" | tr -s ' ' | tr -d '\n' | grep -qF 'preferredDuringSchedulingIgnoredDuringExecution: - weight: 100 podAffinityTerm: topologyKey: kubernetes.io/hostname namespaces: [data] labelSelector: matchLabels: { cnpg.io/cluster: pg }' &&
    ! grep -q 'requiredDuringScheduling' <<<"$r" &&
    ok "the registry prefers a node without the platform's Postgres, and still starts next to it" || bad "the placement of the registry: $r"
else
  echo "== platform-safe: the rendered rules are skipped (no rendered charts)"
fi

# --- ops/edge-source-check.sh ---
mkdir -p "$TMP/bin" "$TMP/node"
cat >"$TMP/bin/kubectl" <<'FK'
#!/usr/bin/env bash
[[ -z "${FAKE_NO_API:-}" ]] || exit 1
echo '{"items":[{"metadata":{"name":"n1"},"status":{"addresses":[{"type":"InternalIP","address":"10.20.1.11"}]}},{"metadata":{"name":"n2"},"status":{"addresses":[{"type":"InternalIP","address":"10.20.1.12"}]}}]}'
FK
cat >"$TMP/bin/talosctl" <<'FK'
#!/usr/bin/env bash
[[ "$1 $3 $4" == "-n read /proc/net/nf_conntrack" ]] || exit 9
cat "$FAKE_NODES/$2"
FK
chmod +x "$TMP/bin/kubectl" "$TMP/bin/talosctl"
line() { # node source port state [UNREPLIED]
  echo "ipv4     2 tcp      6 73 $4 src=$2 dst=$1 sport=30710 dport=$3 ${5:+[$5] }src=10.244.1.132 dst=$2 sport=8443 dport=30710 [ASSURED] mark=0 zone=0 use=2"
}
good() { # both nodes as they are on staging
  local n
  for n in 10.20.1.11 10.20.1.12; do
    { line "$n" "$lb" 30443 TIME_WAIT; line "$n" "$lb" 30443 ESTABLISHED; line "$n" "$lb" 30081 CLOSE
      # Not the edge: another port of the node, and the kubelet's probe of the pod.
      line "$n" 10.20.1.13 6443 ESTABLISHED; line 10.244.1.132 10.244.1.1 8443 TIME_WAIT
      echo "ipv4     2 udp      17 20 src=10.20.1.13 dst=$n sport=1 dport=30443 src=$n dst=10.20.1.13 sport=30443 dport=1 mark=0"; } >"$TMP/node/$n"
  done
}
check() { rc=0; out="$(PATH="$TMP/bin:$PATH" FAKE_NODES="$TMP/node" EDGE_SOURCE_TRIES=2 EDGE_SOURCE_PAUSE=0 bash "$STG/ops/edge-source-check.sh" "$@" 2>&1)" || rc=$?; }
want() { [[ "$rc" == "$1" && "$out" == *"$2"* ]] && ok "edge-source-check: $3" || bad "edge-source-check: $3 (exit $rc): $out"; }
good; check; want 0 "PASS n2: every connection" "connections from the load balancer alone pass"
line 10.20.1.12 10.20.1.13 30443 ESTABLISHED >>"$TMP/node/10.20.1.12"
check; want 1 "FAIL n2: connections to the edge from 10.20.1.13" "another address fails and is named"
[[ "$out" == *"PASS n1"* ]] && ok "edge-source-check: the other node still passes" || bad "edge-source-check: $out"
good; line 10.20.1.11 203.0.113.7 30081 SYN_SENT UNREPLIED >>"$TMP/node/10.20.1.11"
check; want 1 "from 203.0.113.7" "another address fails also without an answer"
good; { line 10.20.1.11 "$lb" 30443 ESTABLISHED; line 10.20.1.11 "$lb" 30081 TIME_WAIT; } >"$TMP/node/10.20.1.11"
check; want 1 "FAIL n1: no answered connection from $lb in the last minutes (HTTPS" "an old open connection is no proof"
good; { line 10.20.1.11 "$lb" 30443 TIME_WAIT; line 10.20.1.11 "$lb" 30081 CLOSE UNREPLIED; } >"$TMP/node/10.20.1.11"
check; want 1 "(HTTP, NodePort 30081)" "a connection without an answer is no proof"
good; check --address 10.20.1.6; want 1 "not only from 10.20.1.6" "a wrong address is found before it is set"
good; : >"$TMP/node/10.20.1.12"; check; want 2 "cannot read the connections of node n2" "a node that cannot be read is no pass"
good; FAKE_NO_API=1 check; want 2 "cannot list the nodes" "no list of nodes is no pass"
check --address 10.20.1.0/24; want 2 "no IPv4 address" "a range is refused"

if [[ $failed == 0 ]]; then echo "platform-safe: all passed"; else echo "platform-safe: FAILED"; fi
exit "$failed"

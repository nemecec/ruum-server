#!/usr/bin/env bash
# Tests of ops/egress-off.sh (card EGRESS-1, integration of run 44), offline: a fake kubectl that
# keeps the number of proxies and the settings of ruum-server in files. Exit 1 on any failure.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OFF="$HERE/../ops/egress-off.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   egress-off: %s\n' "$*"; }
bad() { printf 'FAIL egress-off: %s\n' "$*"; failed=1; }
mkdir -p "$TMP/bin"
cat >"$TMP/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"
[[ "$1 $2" == "-n ruum" ]] || exit 9
shift 2
a="$*"
[[ "$a" == get* ]] || printf '%s\n' "$a" >>"$F/calls"
[[ -z "${FAKE_FAIL:-}" || "$a" != "$FAKE_FAIL"* ]] || { echo "no" >&2; exit 1; }
case "$a" in
  "get deployment ruum-egress -o jsonpath={.spec.replicas}") cat "$F/replicas" ;;
  "scale deployment/ruum-egress --replicas="*) echo "${a##*=}" >"$F/replicas" ;;
  "wait --for=delete pod -l app=ruum-egress --timeout=120s") [[ "$(cat "$F/replicas")" == 0 ]] ;;
  "set env deployment/ruum-server -c server "*)
    [[ "$(cat "$F/replicas")" == 0 ]] || { echo "the proxy still runs" >&2; exit 1; }
    [[ -n "${FAKE_KEEP:-}" ]] && exit 0
    shift 5
    for v in "$@"; do sed -i.old "/^${v%-}\$/d" "$F/env"; done ;;
  "rollout status deployment/ruum-"*) ;;
  "get deployment ruum-server -o jsonpath={.spec.template.spec.containers[*].env[*].name}") tr '\n' ' ' <"$F/env" ;;
  *) echo "fake kubectl: unexpected $a" >&2; exit 9 ;;
esac
FAKE
chmod +x "$TMP/bin/kubectl"
setup() { S="$TMP/$1"; mkdir -p "$S"; echo "${2:-1}" >"$S/replicas"; : >"$S/calls"; printf 'RUUM_BIND\nRUUM_KUBE_EGRESS_PROXY\nRUUM_KUBE_EGRESS_CONTROL\nRUUM_KUBE_EGRESS_CONTROL_TOKEN_FILE\nRUUM_KUBE_EGRESS_CONTROL_CA_FILE\nRUUM_KUBE_EGRESS_CONTROL_CLIENT_FILE\n' >"$S/env"; }
run() { RC=0; OUT="$(env PATH="$TMP/bin:$PATH" FAKE_STATE="$S" "$@" bash "$OFF" 2>&1)" || RC=$?; }

echo "== egress-off.sh"
setup good 2
run
[[ $RC == 0 && "$(tr '\n' ' ' <"$S/env")" == "RUUM_BIND RUUM_KUBE_EGRESS_PROXY " && "$(cat "$S/replicas")" == 2 ]] &&
  ok "the settings of the control port go, and the proxies come back" || bad "good: exit $RC, env $(tr '\n' ' ' <"$S/env"), $(cat "$S/replicas") proxies: $OUT"
[[ "$(cut -d' ' -f1 "$S/calls" | tr '\n' ' ')" == "scale wait set rollout scale rollout " ]] &&
  ok "the proxy ends first, then ruum-server changes, then the proxy starts" || bad "the order: $(tr '\n' '|' <"$S/calls")"
run
[[ $RC == 0 && "$(cat "$S/replicas")" == 2 ]] && ok "a second run does no harm" || bad "a second run: $RC $OUT"
setup stopped 0
run
[[ $RC == 0 && "$(cat "$S/replicas")" == 1 ]] && ok "a run after one that stopped brings one proxy back" || bad "after a stopped run: $RC $OUT"
setup noscale
run FAKE_FAIL="scale"
[[ $RC == 1 && "$OUT" == *"still ON"* ]] && ! grep -q '^set' "$S/calls" && ok "a proxy that cannot be stopped fails and says that the internet is on" || bad "noscale: $RC $OUT"
setup noset
run FAKE_FAIL="set env"
[[ $RC == 1 && "$(cat "$S/replicas")" == 0 && "$OUT" == *"the internet is off, but no app starts"* ]] &&
  ok "a server that cannot be changed keeps the proxy away and fails" || bad "noset: $RC $OUT"
setup keeps
run FAKE_KEEP=1
[[ $RC == 1 && "$(cat "$S/replicas")" == 0 ]] && ok "settings that stay keep the proxy away and fail" || bad "keeps: $RC $OUT"
[[ $failed == 0 ]] && echo "egress-off: all passed"
exit "$failed"

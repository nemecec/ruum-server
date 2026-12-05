#!/usr/bin/env bash
# Tests of ops/one-pod-check.sh (card I6-15), offline with a fake kubectl: one pod per
# deployment passes; two instances of one deployment, or two pods of one instance, fail; ending
# pods and other phases do not count; a failed or broken read fails closed (exit 2). Needs jq.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/one-pod-check.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
mkdir -p "$TMP/bin"
T=11111111-1111-7111-8111-111111111111
A=22222222-2222-7222-8222-222222222222
D1=33333333-3333-7333-8333-333333333333
D2=44444444-4444-7444-8444-444444444444
pod() { # deployment env instance phase [deleting]
  local del=""
  [[ -n "${5:-}" ]] && del=',"deletionTimestamp":"2026-12-05T10:00:00Z"'
  printf '{"metadata":{"name":"ruum-i-%s-1","labels":{"ruum.managed":"ruum-runtime","ruum.tenant":"%s","ruum.app":"%s","ruum.deployment":"%s","ruum.env":"%s","ruum.instance":"%s"}%s},"status":{"phase":"%s"}}' \
    "${3//-/}" "$T" "$A" "$1" "$2" "$3" "$del" "$4"
}
fake() { # body [exit code]
  printf '%s' "$1" >"$TMP/pods.json"
  cat >"$TMP/bin/kubectl" <<FAKE
#!/usr/bin/env bash
echo "\$*" >>"$TMP/calls"
cat "$TMP/pods.json"
exit ${2:-0}
FAKE
  chmod +x "$TMP/bin/kubectl"
}
run() { rc=0; out="$(PATH="$TMP/bin:$PATH" bash "$CHECK" "$@" 2>&1)" || rc=$?; }
I1=55555555-5555-7555-8555-555555555555
I2=66666666-6666-7666-8666-666666666666
I3=77777777-7777-7777-8777-777777777777

fake "{\"items\":[$(pod $D1 live $I1 Running),$(pod $D2 live $I2 Pending),$(pod $D1 preview $I3 Running)]}"
run
[[ $rc == 0 && "$out" == *"one pod per deployment in ruum-apps (3 running)"* ]] && ok "one-pod: one pod per deployment and environment passes" || bad "one-pod: $rc $out"
grep -q -- "-n ruum-apps get pods -l ruum.managed=ruum-runtime -o json" "$TMP/calls" && ok "one-pod: reads only the driver's pods in ruum-apps" || bad "one-pod: calls $(cat "$TMP/calls")"

fake "{\"items\":[$(pod $D1 live $I1 Running),$(pod $D1 live $I2 Running)]}"
run
[[ $rc == 1 && "$out" == *"FAIL: deployment $D1 env live: 2 pods of 2 instances"* ]] && ok "one-pod: two instances of one deployment fail (the bug of I6-15)" || bad "one-pod: $rc $out"
[[ "$out" != *"$T"* ]] && ok "one-pod: the tenant is not printed" || bad "one-pod: tenant printed"

fake "{\"items\":[$(pod $D1 live $I1 Running),$(pod $D1 live $I1 Pending)]}"
run
[[ $rc == 1 && "$out" == *"2 pods of 1 instances"* ]] && ok "one-pod: two pods of one instance fail" || bad "one-pod: $rc $out"

fake "{\"items\":[$(pod $D1 live $I1 Running),$(pod $D1 live $I2 Running x),$(pod $D1 live $I3 Succeeded),$(pod $D1 live $I3 Failed)]}"
run
[[ $rc == 0 ]] && ok "one-pod: ending pods and ended phases do not count" || bad "one-pod: $rc $out"

fake "{\"items\":[$(pod $D1 live $I1 Running),$(pod $D1 live $I2 Unknown)]}"
run
[[ $rc == 1 && "$out" == *"2 pods of 2 instances"* ]] && ok "one-pod: a pod in phase Unknown counts (a lost node may still run it)" || bad "one-pod: $rc $out"
noten="$(pod $D1 live $I2 Running | sed 's/"ruum.tenant":"[^"]*",//')"
fake "{\"items\":[$(pod $D1 live $I1 Running),$noten]}"
run
[[ $rc == 2 ]] && ok "one-pod: a pod without the tenant label fails closed" || bad "one-pod: $rc $out"
fake "{\"items\":[$(pod $D1 staging $I1 Running)]}"
run
[[ $rc == 2 ]] && ok "one-pod: a pod with an unknown environment fails closed" || bad "one-pod: $rc $out"
fake "{\"items\":[$(pod $D1 live not-a-uuid Running)]}"
run
[[ $rc == 2 ]] && ok "one-pod: a pod with a malformed instance label fails closed" || bad "one-pod: $rc $out"

fake '{"items":[]}'
run
[[ $rc == 0 && "$out" == *"(0 running)"* ]] && ok "one-pod: no app running passes" || bad "one-pod: $rc $out"

fake '{"items":[]}' 1
run
[[ $rc == 2 ]] && ok "one-pod: a failed kubectl is exit 2" || bad "one-pod: $rc $out"
fake 'not json'
run
[[ $rc == 2 ]] && ok "one-pod: a broken pod list is exit 2" || bad "one-pod: $rc $out"
fake '{"kind":"Status"}'
run
[[ $rc == 2 ]] && ok "one-pod: a list without items is exit 2" || bad "one-pod: $rc $out"

: >"$TMP/calls"
fake "{\"items\":[$(pod $D1 live $I1 Running)]}"
run --app "$A"
grep -q -- "-l ruum.managed=ruum-runtime,ruum.app=$A " "$TMP/calls" && [[ $rc == 0 ]] && ok "one-pod: --app selects the app's pods" || bad "one-pod: $rc $out $(cat "$TMP/calls")"
run --app 'x,ruum.tenant!=y'
[[ $rc == 2 ]] && ok "one-pod: --app takes a UUID only" || bad "one-pod: $rc $out"
run --what
[[ $rc == 2 ]] && ok "one-pod: an unknown argument is exit 2" || bad "one-pod: $rc $out"
exit "$failed"

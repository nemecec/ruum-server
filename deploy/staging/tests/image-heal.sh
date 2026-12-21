#!/usr/bin/env bash
# Tests of ops/image-heal-check.sh (card APP-HEAL, backlog T-288), offline with a fake kubectl
# (pods, exec, logs) and a fake curl (the app host): the app that comes back after the drop
# passes; one that stays down fails; a 502 meanwhile fails; a failed drop fails; no audit line
# fails; bad IDs exit 2.
# Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/image-heal-check.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
mkdir -p "$TMP/bin"
T=01a1ce73-0000-7000-8000-000000000001
A=01a23346-0000-7000-8000-000000000002

# The fake cluster: $TMP/drop (ok or fail), $TMP/log (the server log after the drop).
cat >"$TMP/bin/kubectl" <<FAKE
#!/usr/bin/env bash
case " \$* " in
  *" get pods "*"jsonpath={.items[0]"*) echo ruum-server-abc-1 ;;
  *" get pods "*) echo "ruum-server-abc-1 ruum-server-abc-2" ;;
  *" exec "*" --drop-for-check "*)
    [[ "\$(cat "$TMP/drop")" == ok ]] || { echo "error: no image registry" >&2; exit 1; }
    : >"$TMP/dropped"
    echo "deleted the live image sha256:$(printf 'a%.0s' {1..64}) and stopped its instances; the next request rebuilds it" ;;
  *" logs "*) cat "$TMP/log" ;;
  *) echo "kubectl: unexpected \$*" >&2; exit 1 ;;
esac
FAKE
# The fake host: before the drop 200; after it, the codes of $TMP/after one per request (the
# last one repeats), with the page text on 200.
cat >"$TMP/bin/curl" <<FAKE
#!/usr/bin/env bash
out=/dev/null
while [[ \$# -gt 0 ]]; do
  case "\$1" in
    -o) out="\$2"; shift 2 ;;
    -w | --max-time) shift 2 ;;
    -s) shift ;;
    *) shift ;;
  esac
done
if [[ -e "$TMP/dropped" ]]; then
  n=\$(cat "$TMP/n" 2>/dev/null || echo 0)
  code=\$(sed -n "\$((n + 1))p" "$TMP/after")
  [[ -n "\$code" ]] || code=\$(tail -n 1 "$TMP/after")
  echo \$((n + 1)) >"$TMP/n"
else
  code=200
fi
if [[ "\$code" == 200 ]]; then echo "<p>ruum-node22-smoke</p>" >"\$out"; else echo "starting" >"\$out"; fi
printf '%s' "\$code"
FAKE
chmod +x "$TMP/bin/kubectl" "$TMP/bin/curl"

# run DROP AFTER LOG: the check's exit status, with its output in $TMP/out.
run() {
  printf '%s\n' "$1" >"$TMP/drop"
  printf '%s\n' $2 >"$TMP/after"
  printf '%b\n' "$3" >"$TMP/log"
  rm -f "$TMP/dropped" "$TMP/n"
  PATH="$TMP/bin:$PATH" RUUM_HEAL_WAIT=4 RUUM_HEAL_POLL=1 bash "$CHECK" --tenant "$T" --app "$A" \
    --host node22-smoke.ws-test.apps.staging.ruumapps.net --body ruum-node22-smoke >"$TMP/out" 2>&1
}
DONE="x \033[3mevent\033[0m\033[2m=\033[0m\"app.image_heal_ended\" \033[3mapp\033[0m\033[2m=\033[0m$A \033[3mstate\033[0m\033[2m=\033[0m\"done\""

run ok "503 503 200" "$DONE"
rc=$?
if [[ $rc == 0 ]] && grep -q '^PASS after' "$TMP/out" && grep -q '^PASS audit' "$TMP/out" &&
  grep -q '^PASS meanwhile' "$TMP/out" && grep -q 'PASS drop: sha256:' "$TMP/out"; then
  ok "an app that comes back after the drop passes"
else
  bad "an app that comes back (rc $rc)"; cat "$TMP/out"
fi

run ok "503" "$DONE"
rc=$?
[[ $rc == 1 ]] && grep -q '^FAIL after' "$TMP/out" && ok "an app that stays down fails" ||
  { bad "an app that stays down (rc $rc)"; cat "$TMP/out"; }

run ok "502 200" "$DONE"
rc=$?
[[ $rc == 1 ]] && grep -q '^FAIL meanwhile' "$TMP/out" && ok "a 502 while it is rebuilt fails" ||
  { bad "a 502 meanwhile (rc $rc)"; cat "$TMP/out"; }

run fail "200" "$DONE"
rc=$?
[[ $rc == 1 ]] && grep -q '^FAIL drop' "$TMP/out" && ok "a failed drop fails" ||
  { bad "a failed drop (rc $rc)"; cat "$TMP/out"; }

run ok "200" "other line"
rc=$?
[[ $rc == 1 ]] && grep -q '^FAIL audit' "$TMP/out" && ok "no audit line fails" ||
  { bad "no audit line (rc $rc)"; cat "$TMP/out"; }

run ok "200" "x event=\"app.image_heal_ended\" app=$A state=\"failed\""
rc=$?
[[ $rc == 1 ]] && grep -q '^FAIL audit' "$TMP/out" && ok "an audit line that is not done fails" ||
  { bad "a failed audit line (rc $rc)"; cat "$TMP/out"; }

PATH="$TMP/bin:$PATH" bash "$CHECK" --tenant nope --app "$A" --host h.example >/dev/null 2>&1
[[ $? == 2 ]] && ok "a bad tenant ID exits 2" || bad "a bad tenant ID"

exit $failed

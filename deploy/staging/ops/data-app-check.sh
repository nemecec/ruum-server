#!/usr/bin/env bash
# An app with a database on the data cluster, from end to end (card DATA-STG; README "The data cluster",
# "The test app"). In the tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/data-app-check.sh --app <app uuid> [--delete-rows | --expect-rows N]
#
# A person deploys testapps/node22-db with a database next to it (create), opens a preview (migrate, a branch
# with masked data) and publishes it (publish). This script then checks, from inside the app's own sandbox:
#   1. live: the app reads its rows through the pooler, with verify-full and the platform's CA, and the
#      values are the real ones;
#   2. what the app must not reach with its own password: every line of its /isolation is "refused", also
#      another database of the cluster and Postgres without the pooler;
#   3. one query over the memory limit of a session is refused, and Postgres did not restart;
#   4. Postgres has the app's role only from the pooler's address;
#   5. a preview of the app, when one runs: the same number of rows and every address a pseudonym;
#      BLOCKED without one.
# The restore: --delete-rows deletes the rows of the live app (after a person made a restore point) and prints
# their number; the person restores the database in place; --expect-rows N then checks that N rows are back.
# Changes nothing but the rows of the test app with --delete-rows. Prints no value of the database. Exit 0
# when every line is PASS, 1 on any FAIL, 3 when a line is BLOCKED, 2 on bad arguments.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=kube-read.sh
. "$HERE/kube-read.sh"
trap kread_cleanup EXIT
usage() { sed -n '2,5p' "$0" >&2; exit 2; }
UUID_RE='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
app="" delete="" expect=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --app) app="${2:-}"; shift 2 || usage ;;
    --delete-rows) delete=1; shift ;;
    --expect-rows) expect="${2:-}"; shift 2 || usage ;;
    *) usage ;;
  esac
done
[[ "$app" =~ $UUID_RE && ( -z "$expect" || "$expect" =~ ^[1-9][0-9]{0,6}$ ) && ( -z "$delete" || -z "$expect" ) ]] || usage
fail=0 blocked=0
pass() { printf 'PASS %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; fail=1; }
block() { printf 'BLOCKED %s\n' "$*"; blocked=1; }
finish() {
  if [[ $fail != 0 ]]; then echo "data-app-check: FAILED"; exit 1
  elif [[ $blocked != 0 ]]; then echo "data-app-check: not everything was checked (BLOCKED above)"; exit 3; fi
  echo "data-app-check: all checks passed"; exit 0
}
# pod_of ENVIRONMENT: the one running pod of the app (the runtime driver writes the labels, no app can).
pod_of() { kread kubectl -n ruum-apps get pods -l "ruum.app=$app,ruum.env=$1" --field-selector=status.phase=Running -o 'jsonpath={range .items[*]}{.metadata.name}{"\n"}{end}'; }
# ask POD METHOD PATH: the app's answer, from inside its container (Node.js is the image's own).
ask() {
  kubectl -n ruum-apps exec "$1" -c app -- node -e '
    fetch("http://127.0.0.1:" + (process.env.PORT || 8080) + process.argv[2], { method: process.argv[1], signal: AbortSignal.timeout(90000) })
      .then((r) => r.text()).then((t) => process.stdout.write(t)).catch(() => process.exit(1))' "$2" "$3" </dev/null 2>"$KREAD_ERR"
}
num() { jq -r --arg k "$2" '.[$k] | select(type == "number")' <<<"$1" 2>/dev/null; }
sql() { kread kubectl -n ruum-data exec "$primary" -c postgres -- psql -U postgres -d postgres -tAXq -v ON_ERROR_STOP=1 -c "$1"; }

primary="$(kread --nonempty kubectl -n ruum-data get cluster data -o 'jsonpath={.status.currentPrimary}')" && [[ "$primary" =~ ^data-[0-9]+$ ]] ||
  { bad "the data cluster has no primary: $(kread_err)"; finish; }
live="$(pod_of live)" || { bad "cannot read the app's pods: $(kread_err)"; finish; }
if [[ -z "$live" || "$(grep -c . <<<"$live")" != 1 ]]; then
  bad "the live app has $(grep -c . <<<"$live") running pods, not 1: open the app once (it sleeps after 15 minutes), then run this again"; finish
fi
s="$(ask "$live" GET /state)" || s=""
rows="$(num "$s" rows)" clear="$(num "$s" clear)"
if [[ -z "$rows" ]]; then bad "the live app cannot read its database ($(jq -r '.error // "no answer"' <<<"$s" 2>/dev/null | LC_ALL=C tr -cd 'A-Za-z0-9 _.' | cut -c1-60))"; finish; fi
[[ "$(jq -r '"\(.sslmode) \(.ca)"' <<<"$s")" == "verify-full true" ]] && pass "the app's connection checks the pooler's certificate and name (verify-full, the platform's CA)" ||
  bad "the app's connection string does not ask for verify-full with the platform's CA"

if [[ -n "$delete" ]]; then
  [[ "$rows" -gt 0 ]] || { bad "the app has no row to delete"; finish; }
  s="$(ask "$live" POST /delete)" || s=""
  [[ "$(num "$s" rows)" == 0 ]] && pass "the app deleted its $rows rows. Now restore the database in place in the web UI, then run this with --expect-rows $rows" || bad "the rows were not deleted"
  finish
fi
if [[ -n "$expect" ]]; then
  [[ "$rows" == "$expect" && "$clear" == "$expect" ]] && pass "the restore gave the $rows rows back" || bad "the app has $rows rows after the restore, not $expect"
  finish
fi
[[ "$rows" -gt 0 && "$clear" == "$rows" ]] && pass "live: the app reads its $rows rows through the pooler, with the real values" || bad "live: $rows rows, $clear of them with the real value"

# 2. Another database to try: any other one of the engine (its name is no secret, pg_database shows it).
# It is no failure to have none.
own="$(sql "select datname from pg_stat_activity where usename ~ '^r_' and datname ~ '^d_' order by backend_start desc limit 1")" || own=""
other="$(sql "select datname from pg_database where datname ~ '^d_[0-9a-f]{16}\$' and datallowconn and datname <> '${own//[^a-z0-9_]/}' limit 1")" || other=""
cluster="$(kread --nonempty kubectl -n ruum-data get service data-rw -o 'jsonpath={.spec.clusterIP}')" || cluster=""
s="$(ask "$live" GET "/isolation?cluster=${cluster//[^0-9.]/}&other=${other//[^a-z0-9_]/}")" || s=""
lines="$(jq -r 'to_entries[] | "\(.value) \(.key)"' <<<"$s" 2>/dev/null | LC_ALL=C tr -cd "A-Za-z0-9 _.'\n")" || lines=""
# 8 lines that need nothing, one for the address of Postgres, one for another database when there is one.
want=9; [[ -z "${other//[[:space:]]/}" ]] || want=10
if [[ "$(grep -c . <<<"$lines")" != "$want" ]] || ! grep -q 'Postgres without the pooler$' <<<"$lines"; then bad "the app's isolation test did not try everything ($(kread_err))"; else
  while read -r result what; do
    case "$result" in
      refused) pass "the app does not reach: $what" ;;
      failed) bad "not checked, the try ended with another error: $what" ;;
      *) bad "the app reaches: $what" ;;
    esac
  done <<<"$lines"
  [[ -n "${other//[[:space:]]/}" ]] || block "no other database exists, so the wall between two was not tried"
fi

# 3. The memory limit.
start="$(sql 'select pg_postmaster_start_time()')" || start=""
s="$(ask "$live" GET /memory)" || s=""
[[ "$(jq -r '.query' <<<"$s" 2>/dev/null)" == refused ]] && pass "a query over the memory limit of a session is refused" || bad "a query over the memory limit was not refused (backlog T-401)"
[[ -n "$start" && "$(sql 'select pg_postmaster_start_time()')" == "$start" ]] && pass "Postgres did not restart" || bad "Postgres restarted, or it does not answer"

# 4. Only the pooler brings app roles.
ask "$live" GET /state >/dev/null
pooler="$(kread --nonempty kubectl -n ruum-data get pods -l app=data-pooler --field-selector=status.phase=Running -o 'jsonpath={range .items[*]}{.status.podIP}{"\n"}{end}')" || pooler=""
from="$(sql "select distinct host(client_addr) from pg_stat_activity a join pg_roles r on r.rolname = a.usename where shobj_description(r.oid, 'pg_authid') like 'ruum: app of %'")" || from=""
if [[ -z "${from//[[:space:]]/}" || -z "$pooler" ]]; then bad "no session of an app role is open right after a query"
elif [[ -z "$(grep . <<<"$from" | grep -vxF -f <(grep . <<<"$pooler"))" ]]; then pass "every session of an app role comes from the pooler"
else bad "a session of an app role does not come from the pooler"; fi

# 5. The preview.
preview="$(pod_of preview | head -n 1)" || preview=""
if [[ -z "$preview" ]]; then block "no preview of the app runs: open one, then run this again (masked data was not checked)"; else
  s="$(ask "$preview" GET /state)" || s=""
  [[ "$(num "$s" rows)" -gt 0 && "$(num "$s" pseudonyms)" == "$(num "$s" rows)" && "$(num "$s" clear)" == 0 ]] 2>/dev/null &&
    pass "preview: its branch has $(num "$s" rows) rows and every address is a pseudonym" || bad "preview: its branch holds real values, or no rows"
fi
finish

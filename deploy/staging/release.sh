#!/usr/bin/env bash
# Releases one commit of a work branch to main and to staging (card REL-1): the steps that the
# orchestrator did by hand, in order, and it stops at the first failure with a clear message.
#
#   deploy/staging/release.sh <branch> [<sha>]
#
# Run it from a checkout (worktree) of <branch> whose HEAD is <sha> (default: HEAD) with no
# uncommitted change: the platform step installs the deploy controller and the cluster manifests
# of this checkout. The steps:
#   1. the checks of the commits origin/main..<sha>: <sha> is the tip of <branch> and main can
#      fast-forward to it; every author and committer is neeme@praks.net; no Co-Authored-By line;
#      gitleaks (Docker) exits 0. Its exit status is read directly, never through a pipe;
#   2. push <branch> to origin (the credential helper of the GitHub user, for pushes only). A push
#      that origin refuses because <branch> exists there with other history (a rebase rewrote it)
#      says so and names a new branch name to use (<branch>-r1, or the next -rN that origin does
#      not have) with the exact commands to rename the branch and release again, instead of
#      git's raw rejection (cards REL-2, OPS-3);
#   3. wait for the `ci` run of the push of <sha> on <branch>, then for the `images` run of that
#      push: its jobs "build <image> (no push)" must all have run and passed (card OPS-7: run
#      27's main passed ci, but two of its images did not compile). images.yml builds every image
#      on a push of a branch named integ*, rel*, ops* or s3*; on another branch the builds can be
#      skipped, and then the release stops before main moves;
#   4. fast-forward main to <sha> and push it (a push that is no fast-forward is refused by git);
#   5. wait for the `ci` run of the push of <sha> on main;
#   6. wait for the `images` run of <sha>. A skipped images run does not count: GitHub starts one
#      for every ci run of main, also for a failed attempt that step 5 ran again, and its publish
#      job is skipped. When no other run appears within 15 minutes of the ci success (GitHub did
#      not fire the workflow_run, 2026-12-02), start images.yml by workflow_dispatch with the full
#      sha and wait for that run;
#   7. RUUM_STAGING_APPLY=yes secrets-push.sh platform (repeated up to two times after a network
#      error, but never when its output has a FAIL line of a check: a check result is final).
#      Before it, and three minutes after it, ops/edge-source-check.sh (card CTRLSAFE): the platform
#      step sets the one address that reaches the edge, and a wrong one closes the site. Each of the
#      two stops the release;
#   8. deploy.sh <sha> --acme zerossl;
#   9. status.sh --netpol, before the other checks: those wake test apps that then hold the room of its
#      probe pods. Its exit 2 (paths without an answer after its retries: the admin tunnel or the
#      API) is named as an infrastructure error, and its exit 3 (a check could not run, for example
#      no room on a node; card OPS-13) as a check that did not look: neither is a policy failure,
#      and both stop the release too (card REL-2);
#      status.sh --checks (it exits 0 also when a check fails, so a FAIL line in its output fails
#      this step, and so does a missing success line of ops/smoke.sh, ops/smoke-apps.sh,
#      ops/error-log-check.sh, ops/egress-check.sh (card EGRESS-1), ops/runtime-api-check.sh (card
#      RT-DEPLOY: the runtime API on the real cluster; a probe that fails fails the release),
#      ops/jobs-check.sh (card JOBS-1; it may SKIP its test app, with a warning), ops/report-replicas-check.sh or
#      ops/report-edge-check.sh (the last two need STG_SMOKE_REPORT_HOST in secrets.env;
#      their SKIP stops the release): a check that crashed prints no FAIL line);
#      tool.sh bash deploy/staging/ops/rbac-check.sh live.
# A failed run of ci or images is run again once (gh run rerun --failed) when every failed job
# failed for an infrastructure reason (runner DNS, artifact upload, ...) or in a known flaky check
# (the Docker sandbox memory check, backlog T-75, T-78, T-109; the timing test
# one_tenant_cannot_hold_every_connection, T-76; the Kubernetes conformance case
# other_tenant_cannot_act whose log never had its "boot" line, T-106, T-128; card OPS-3; a
# `#[sqlx::test]` whose only panics are PoolTimedOut at its test pool setup, T-220, card OPS-6); the
# log of every failed run is saved first (RUUM_RELEASE_LOG_DIR). Never more than one such rerun
# per run. One outside outage has its own count (card OPS-6): when every failed job failed only
# because the Sigstore transparency log answered "(500) unexpected result from transparency log"
# to the provenance attestation (actions/attest-build-provenance), the failed jobs run again up
# to RUUM_RELEASE_SIGSTORE_RERUNS times, each after RUUM_RELEASE_SIGSTORE_WAIT seconds. A rerun
# runs the whole job again, attestation included: nothing is published without it, and deploy.sh
# still verifies it. The two counts add up: one run gets at most RUUM_RELEASE_SIGSTORE_RERUNS + 1
# reruns (the outage, then another rerunnable failure). The script runs again safely after a failure: the steps that are done find
# their state (a pushed branch, a green run) and go on.
#
# It never prints a secret: the GitHub token goes into GH_TOKEN only for gh and for deploy.sh (no
# other step gets it), into git only through the credential helper of a push, and it never runs
# with `set -x`. The token must belong to RUUM_RELEASE_GH_USER (checked with gh api user), so gh
# and the pushes act as one account. The log files are readable by their owner only.
#
# Settings (environment):
#   RUUM_REPO                    the GitHub repository (nemecec/ruum-server)
#   RUUM_RELEASE_GH_USER         the gh account for the API and for pushes (nemecec)
#   RUUM_RELEASE_AUTHOR          the only allowed author and committer email (neeme@praks.net)
#   RUUM_RELEASE_LOG_DIR         where the logs of failed runs go (~/.cache/ruum/release)
#   RUUM_RELEASE_POLL            seconds between two looks at a run (30)
#   RUUM_RELEASE_VIEW_TRIES      tries of one read of GitHub (gh api user, gh run list, a run's state
#                                with gh run view) before it fails (5)
#   RUUM_RELEASE_VIEW_BACKOFF    seconds before the second try of that read; doubled for each next one (2)
#   RUUM_RELEASE_APPEAR_TIMEOUT  seconds for a ci run to appear (900)
#   RUUM_RELEASE_RUN_TIMEOUT     seconds for a run to end (7200)
#   RUUM_RELEASE_IMAGES_WAIT     seconds after the ci success before images.yml is dispatched (900)
#   RUUM_RELEASE_SIGSTORE_RERUNS reruns of a run whose jobs failed only on the transparency log (3)
#   RUUM_RELEASE_SIGSTORE_WAIT   seconds before each such rerun (300)
#   RUUM_RELEASE_EDGE_WAIT       seconds between the platform step and the second look at the edge (180:
#                                the nodes forget ended connections after 120)
#   RUUM_RELEASE_GITLEAKS_IMAGE  the gitleaks image (zricethezav/gitleaks:v8.18.4)
set -euo pipefail
# Never trace: a trace would print the token (bash -x, SHELLOPTS).
{ set +x; } 2>/dev/null

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="${RUUM_REPO:-nemecec/ruum-server}"
GH_USER="${RUUM_RELEASE_GH_USER:-nemecec}"
AUTHOR="${RUUM_RELEASE_AUTHOR:-neeme@praks.net}"
LOG_DIR="${RUUM_RELEASE_LOG_DIR:-$HOME/.cache/ruum/release}"
POLL="${RUUM_RELEASE_POLL:-30}"
VIEW_TRIES="${RUUM_RELEASE_VIEW_TRIES:-5}"
EDGE_WAIT="${RUUM_RELEASE_EDGE_WAIT:-180}"
VIEW_BACKOFF="${RUUM_RELEASE_VIEW_BACKOFF:-2}"
APPEAR_TIMEOUT="${RUUM_RELEASE_APPEAR_TIMEOUT:-900}"
RUN_TIMEOUT="${RUUM_RELEASE_RUN_TIMEOUT:-7200}"
IMAGES_WAIT="${RUUM_RELEASE_IMAGES_WAIT:-900}"
SIGSTORE_RERUNS="${RUUM_RELEASE_SIGSTORE_RERUNS:-3}"
SIGSTORE_WAIT="${RUUM_RELEASE_SIGSTORE_WAIT:-300}"
GITLEAKS_IMAGE="${RUUM_RELEASE_GITLEAKS_IMAGE:-zricethezav/gitleaks:v8.18.4}"

# Failures of a CI job that a rerun may fix: the infrastructure of the runner or of GitHub.
# Card INFRA-48: MANIFEST_UNKNOWN (ghcr.io answered it to a scan seconds after a push on 2026-12-25), and
# the end of the wait for a pushed digest in images.yml.
INFRA_RE='Temporary failure in name resolution|Could not resolve host|Failed to upload artifact|Failed to CreateArtifact|Unable to download artifact|ECONNRESET|ETIMEDOUT|TLS handshake timeout|The runner has received a shutdown signal|lost communication with the server|502 Bad Gateway|503 Service Unavailable|toomanyrequests|MANIFEST_UNKNOWN|did not become readable on ghcr\.io'
# Known flaky checks. A job counts as flaky only when they are its only failures: at least one
# failed test (cargo: "test NAME ... FAILED"), every failed test one of the families below, and
# every failed row of a report ("FAIL  NAME ...") a row of the family of a failed test, which
# needs at least one such row (function only_flaky).
# 1. Backlog T-75, T-78, T-109: the Docker sandbox memory checks, the row of the sandbox report
#    and the case of the Docker conformance suite (tests FLAKY_TESTS_RE, rows FLAKY_RE).
#    Also backlog T-283 (card TEST-8): a DNS row of the sandbox report whose own lookup did not
#    resolve (EAI_AGAIN, the expected answer inside) and whose control, on a network that is not
#    internal, failed with EAI_AGAIN after its retries while the host resolver resolves: the
#    runner's Docker embedded DNS could not forward. Only that whole row; an inside lookup that
#    resolves, or another control answer, is real.
FLAKY_RE='^FAIL  ((memory: a memory hog ends as out of memory|memory_limit_enforced)( |$)|network: DNS [A-Za-z0-9.-]+ does not resolve inside \(an internal network\) \(EAI_AGAIN; control FAILED on a network that is not internal \(EAI_AGAIN(; [0-9]+ tries)?\); host resolver resolves\)[[:space:]]*$)'
# A row of the memory check that says the engine reported the kill and the driver missed it is a
# driver bug, never flaky.
NOT_FLAKY_RE='the driver missed it'
FLAKY_TESTS_RE='^(the_sandbox_holds|the_docker_driver_passes_the_conformance_suite)$'
# 2. Backlog T-106, T-128 (card OPS-3): the Kubernetes conformance case other_tenant_cannot_act
#    whose log stayed empty without its "boot" line (the log follower that ends early). Only that
#    symptom: any other failure of the case (it checks tenant isolation) is real.
KUBE_TESTS_RE='^the_kubernetes_driver_passes_the_conformance_suite$'
KUBE_FLAKY_RE='^FAIL  other_tenant_cannot_act \(the log never had the line "boot": \[\]\)[[:space:]]*$'
# 3. Backlog T-76 (card OPS-3): the timing test of the runtime API's connection share. It has no
#    report row.
ALONE_TESTS_RE='^(security::)?one_tenant_cannot_hold_every_connection$'
# 4. Backlog T-220 (card OPS-6): a `#[sqlx::test]` that could not get a connection while its test
#    database and pool were set up (the runner under load). Any test name, but only when every
#    panic of the test (its "---- NAME stdout ----" block) is one of these, at its place:
#    sqlx's own setup (sqlx-core src/testing), or the conformance fixtures of
#    crates/ruum-core/src/identity/tests.rs (which every area's postgres_impl tests use) with
#    one of their own two messages: the test pool (`test_pool`) or the fixtures' first query
#    (`user`, its message FIXTURE_FIRST_QUERY there). A PoolTimedOut anywhere else, also an
#    unwrap in a test body of that file (a test or the code under test that holds its
#    connections), is real. The run 27 log had the first query's old message (a plain unwrap
#    at identity/tests.rs:319): that message is not accepted any more, and the fixture
#    t220-run27.txt has the new one (review-ops6 3).
#    At most POOL_SETUP_MAX such tests in one job: run 27 had 2, the CI of 2026-12-11 3 (w-3c).
#    More is a stall of the whole pool (a leak in the code under test, or the runner), not a
#    flake, and gets no rerun (review-ops6 2).
POOL_SETUP_AT_RE='/sqlx-core-[0-9][0-9.]*/src/testing/mod\.rs:[0-9]+:[0-9]+$'
POOL_SETUP_RE='^(failed to connect test pool|failed to connect to setup test database): PoolTimedOut$'
POOL_FIXTURE_AT_RE='^crates/ruum-core/src/identity/tests\.rs:[0-9]+:[0-9]+$'
POOL_FIXTURE_RE='^(conformance fixture user: first query: Database\(PoolTimedOut\)|failed to connect test pool: PoolTimedOut)$'
POOL_SETUP_MAX=3
# The outage of the Sigstore transparency log (card OPS-6): the only error line of a failed job of
# images.yml, from actions/attest-build-provenance. Its own rerun count (see the header).
SIGSTORE_RE='^##\[error\]InternalError: error creating tlog entry - \(500\) unexpected result from transparency log[[:space:]]*$'
# Network errors of the platform step that a repeat may fix. The last one is the ERROR line of a
# check in ops/ whose cluster read kept failing (card OPS-8, ops/kube-read.sh).
# A check result in the output of the platform step (ops/gvisor-check.sh, called by k8s/apply.sh):
# a FAIL line or the FAILED summary. Never repeated, also next to a network error (card OPS-8).
CHECK_FAIL_RE='(^|[[:space:]])FAIL |^gvisor check( \([^)]*\))?: FAILED'
NET_RE='connection reset|connection refused|i/o timeout|TLS handshake timeout|Unable to connect to the server|no route to host|unexpected EOF|Connection timed out|Could not resolve|ssh: connect to host|broken pipe|http2: client connection lost|a cluster read, not a check result'

STEP=""
say() { printf '\033[1;34mrelease:\033[0m %s\n' "$*" >&2; }
die() {
  printf '\033[1;31mrelease FAILED%s:\033[0m %s\n' "${STEP:+ at \"$STEP\"}" "$*" >&2
  exit 1
}
step() {
  STEP="$1"
  say "== $STEP"
}

usage() { sed -n '5,5p' "$0" | sed 's/^# *//' >&2; exit 2; }
[[ $# -ge 1 && $# -le 2 ]] || usage
[[ "$1" != -* ]] || usage
branch="$1"
[[ "$branch" != main ]] || die "the branch is main: release a work branch"
git check-ref-format --branch "$branch" >/dev/null 2>&1 || die "not a branch name: $branch"
[[ "$GH_USER" =~ ^[A-Za-z0-9][A-Za-z0-9-]{0,38}$ ]] || die "not a GitHub user name: $GH_USER"
[[ "$REPO" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "not a GitHub repository: $REPO"
command -v jq >/dev/null || die "jq is required"
[[ "$SIGSTORE_RERUNS" =~ ^[0-9]+$ && "$SIGSTORE_WAIT" =~ ^[0-9]+$ ]] ||
  die "RUUM_RELEASE_SIGSTORE_RERUNS and RUUM_RELEASE_SIGSTORE_WAIT must be whole numbers"
# Checked here: a bad value would otherwise end the release after the platform step.
[[ "$EDGE_WAIT" =~ ^[0-9]+$ ]] || die "RUUM_RELEASE_EDGE_WAIT must be a whole number of seconds"
command -v gh >/dev/null || die "gh is required"

ROOT="$(git -C "$HERE" rev-parse --show-toplevel)" || die "not in a git checkout"
sha="$(git -C "$ROOT" rev-parse --verify "${2:-HEAD}^{commit}" 2>/dev/null)" || die "not a commit: ${2:-HEAD}"

# The GitHub token for gh, read once and never printed. An existing GH_TOKEN is kept. It is not
# exported: gh (the function below) and deploy.sh get it per call, the other steps never.
token="${GH_TOKEN:-}"
export -n GH_TOKEN 2>/dev/null || true
unset GH_TOKEN
if [[ -z "$token" ]]; then
  token="$(command gh auth token --user "$GH_USER" 2>/dev/null)" || die "gh has no token of the user $GH_USER (gh auth login)"
  [[ -n "$token" ]] || die "gh has no token of the user $GH_USER (gh auth login)"
fi
gh() { GH_TOKEN="$token" command gh "$@"; }
# gh_read WHAT ARGS...: the standard output of gh ARGS, a read of GitHub. A failed read (a short
# network drop, an API hiccup: releases run35b to run35f failed on one gh api user and one gh run
# list) is tried again up to VIEW_TRIES times, with the backoff of run_state (card OPS-8, as card
# OPS-4 did for gh run view). A refused token (HTTP 401, Bad credentials) is not tried again.
# Exit 1 when no try succeeded; gh's last error line was said.
gh_read() {
  local what="$1" out err try=1 pause="$VIEW_BACKOFF"
  shift
  err="$(mktemp)" || die "cannot make a temporary file"
  while :; do
    if out="$(gh "$@" 2>"$err")"; then
      rm -f "$err"
      printf '%s\n' "$out"
      return 0
    fi
    if grep -Eq 'HTTP 401|Bad credentials' "$err"; then
      say "$what: GitHub refused the token: $(tail -n 1 "$err")"
      rm -f "$err"
      return 1
    fi
    if ((try >= VIEW_TRIES)); then
      say "$what failed $VIEW_TRIES times; the last error: $(tail -n 1 "$err")"
      rm -f "$err"
      return 1
    fi
    say "$what failed (try $try of $VIEW_TRIES): $(tail -n 1 "$err"); again in $pause s"
    sleep "$pause"
    try=$((try + 1))
    pause=$((pause * 2))
  done
}
# The pushes use the token of $GH_USER from gh's store: the API token must be of the same user.
login="$(gh_read "gh api user" api user --jq .login)" || die "gh api user failed: is the token valid? (tried $VIEW_TRIES times unless GitHub refused the token)"
[[ "$login" == "$GH_USER" ]] || die "the GitHub token belongs to ${login:-nobody}, not to $GH_USER (unset GH_TOKEN or set RUUM_RELEASE_GH_USER)"

# git push with the credential helper of the gh user (pushes only; the helper prints the token to
# git on its standard output, never to ours).
push() {
  # shellcheck disable=SC2016 # the helper is expanded by git's shell, not here
  git -C "$ROOT" -c credential.helper= \
    -c "credential.helper=!f() { echo username=$GH_USER; echo \"password=\$(gh auth token --user $GH_USER)\"; }; f" \
    push "$@"
}

now() { date +%s; }

# next_name BRANCH: a new branch name for a rewritten branch: BRANCH-r1, or -r(N+1) for BRANCH-rN.
next_name() {
  if [[ "$1" =~ ^(.*)-r([0-9]+)$ ]]; then
    printf '%s-r%d' "${BASH_REMATCH[1]}" "$((10#${BASH_REMATCH[2]} + 1))"
  else
    printf '%s-r1' "$1"
  fi
}

# new_log FILE: makes an empty log file that only its owner can read (the logs hold CI and staging
# output).
new_log() { ( umask 077 && : >"$1" ) 2>/dev/null || die "cannot write $1"; }

# ------------------------------------------------------------------------------- CI runs

# find_run WORKFLOW BRANCH EVENT_RE [SKIP_IDS]: the id of the newest run of WORKFLOW for $sha on
# BRANCH whose event matches EVENT_RE, or nothing. With a fourth argument (space-separated ids,
# may be empty), runs that ended as skipped and the runs in SKIP_IDS do not count.
find_run() {
  local json noskip=false
  [[ $# -lt 4 ]] || noskip=true
  json="$(gh_read "gh run list for $1 on $2" run list --repo "$REPO" --workflow "$1" --branch "$2" --commit "$sha" \
    --json databaseId,headSha,event,status,conclusion,createdAt --limit 20)" ||
    die "gh run list failed for $1 on $2 ($VIEW_TRIES tries)"
  jq -r --arg sha "$sha" --arg ev "$3" --argjson noskip "$noskip" --arg skip " ${4:-} " \
    '[.[] | select(.headSha == $sha and (.event | test("^(" + $ev + ")$")))
       | .databaseId as $id
       | select(($noskip | not) or
           (.conclusion != "skipped" and (($skip | index(" \($id) ")) == null)))]
     | sort_by(.createdAt) | last | .databaseId // empty' <<<"$json" ||
    die "unreadable answer of gh run list for $1 on $2"
}

# run_state ID: "<status> <conclusion> <attempt>" of a run (the conclusion "-" while it runs).
# One failed or unreadable read (a GitHub API hiccup) does not stop the release: the read is
# tried up to VIEW_TRIES times, with a backoff of VIEW_BACKOFF, 2*VIEW_BACKOFF, 4*VIEW_BACKOFF ...
# seconds between the tries (card OPS-4).
run_state() {
  local json state try=1 pause="$VIEW_BACKOFF"
  while :; do
    if json="$(gh run view "$1" --repo "$REPO" --json status,conclusion,attempt)" &&
      state="$(jq -er '"\(.status) \(if (.conclusion // "") == "" then "-" else .conclusion end) \(.attempt // 1)"' <<<"$json")"; then
      printf '%s\n' "$state"
      return 0
    fi
    ((try < VIEW_TRIES)) || die "gh run view $1 failed or gave an unreadable answer $VIEW_TRIES times"
    say "gh run view $1 failed or gave an unreadable answer (try $try of $VIEW_TRIES); again in $pause s"
    sleep "$pause"
    try=$((try + 1))
    pause=$((pause * 2))
  done
}

# log_text LINES: the text of the log lines of a job: without gh's job and step columns (the
# first two tab-separated fields), the runner's time stamp and a carriage return.
log_text() {
  cut -f3- <<<"$1" | tr -d '\r' | sed -E 's/^[^ ]*[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z ?//'
}

# pool_setup_tests LINES: the tests (one per line) of a job's log whose failure block
# ("---- NAME stdout ----" up to the next block or "failures:") has at least one panic and only
# panics with PoolTimedOut at the test pool setup (T-220, see POOL_SETUP_RE above). A panic
# without its message line counts as another panic.
pool_setup_tests() {
  local panics name at msg verdicts=""
  panics="$(log_text "$1" | awk '
    function flush() { if (want) { print cur "\t" at "\t"; want = 0 } }
    /^---- .* stdout ----$/ { flush(); cur = substr($0, 6, length($0) - 17); next }
    $0 == "failures:" { flush(); cur = ""; next }
    cur != "" && want { print cur "\t" at "\t" $0; want = 0; next }
    cur != "" && /^thread .* panicked at .*:$/ {
      at = $0; sub(/^.* panicked at /, "", at); sub(/:$/, "", at); want = 1; next }
    END { flush() }')" || return 1
  [[ -n "$panics" ]] || return 0
  while IFS=$'\t' read -r name at msg; do
    if [[ ( "$at" =~ $POOL_SETUP_AT_RE && "$msg" =~ $POOL_SETUP_RE ) ||
      ( "$at" =~ $POOL_FIXTURE_AT_RE && "$msg" =~ $POOL_FIXTURE_RE ) ]]; then
      verdicts+="good"$'\t'"$name"$'\n'
    else
      verdicts+="bad"$'\t'"$name"$'\n'
    fi
  done <<<"$panics"
  awk -F'\t' '$1 == "bad" { bad[$2] = 1 } $1 == "good" { good[$2] = 1 }
    END { for (n in good) if (!(n in bad)) print n }' <<<"$verdicts"
}

# sigstore_only LINES: whether (exit 0) the job's log has error lines (##[error]) and every one is
# the transparency log's 500 of the provenance attestation (SIGSTORE_RE).
sigstore_only() {
  local errors rc=0
  errors="$(log_text "$1" | grep -F '##[error]')" || return 1
  grep -Evq -- "$SIGSTORE_RE" <<<"$errors" || rc=$?
  [[ $rc == 1 ]]
}

# only_flaky TESTS ROWS LINES: whether (exit 0) the failed tests and rows of a job (one per line)
# are known flaky checks only (see FLAKY_RE above); prints what they are. LINES: the job's log.
only_flaky() {
  local tests="$1" rows="$2" t r docker=0 kube=0 what="" pool npool=0
  [[ -n "$tests" ]] || return 1
  pool="$(pool_setup_tests "$3")" || return 1
  while IFS= read -r t; do
    if [[ "$t" =~ $FLAKY_TESTS_RE ]]; then docker=1
    elif [[ "$t" =~ $KUBE_TESTS_RE ]]; then kube=1
    elif [[ "$t" =~ $ALONE_TESTS_RE ]]; then what+=" $t (T-76);"
    elif [[ -n "$pool" ]] && grep -qxF -- "$t" <<<"$pool"; then what+=" $t (T-220);"; npool=$((npool + 1))
    else return 1; fi
  done <<<"$tests"
  if [[ $npool -gt $POOL_SETUP_MAX ]]; then
    say "$npool tests failed with PoolTimedOut at the test pool setup, more than $POOL_SETUP_MAX: a stall of the whole pool, not the flake T-220"
    return 1
  fi
  if [[ -n "$rows" ]]; then
    while IFS= read -r r; do
      if [[ $docker -ge 1 && "$r" =~ $FLAKY_RE && "$r" != *"$NOT_FLAKY_RE"* ]]; then docker=2
      elif [[ $kube -ge 1 && "$r" =~ $KUBE_FLAKY_RE ]]; then kube=2
      else return 1; fi
    done <<<"$rows"
  fi
  # A failed test of a report family needs its row: without it the report failed otherwise.
  [[ $docker != 1 && $kube != 1 ]] || return 1
  [[ $docker == 0 ]] || what+=" $(grep -Eo -- "$FLAKY_RE" <<<"$rows" | head -n 1);"
  [[ $kube == 0 ]] || what+=" $(grep -Eo -- '^FAIL  other_tenant_cannot_act' <<<"$rows" | head -n 1) (T-106);"
  what="${what# }"
  printf '%s' "${what%;}"
}

# rerunnable ID WHAT: saves the failed log of run ID and says (exit 0) whether every failed job
# failed for a reason a rerun may fix. Sets RERUN_KIND: "sigstore" when every failed job failed
# only on the transparency log (its own rerun count), else "once".
RERUN_KIND=once
rerunnable() {
  local id="$1" what="$2" json jobs log job lines tests rows flaky reason=0 all=0 sigstore=0
  RERUN_KIND=once
  mkdir -p "$LOG_DIR" || die "cannot make $LOG_DIR"
  log="$LOG_DIR/${what//[^A-Za-z0-9._-]/-}-$id-$(now).log"
  new_log "$log"
  # Without the whole log there is no evidence for a rerun.
  if ! gh run view "$id" --repo "$REPO" --log-failed >"$log" 2>&1; then
    say "the log of the failed jobs of run $id could not be read (no rerun): $log"
    return 1
  fi
  say "the log of the failed jobs of run $id: $log"
  json="$(gh run view "$id" --repo "$REPO" --json jobs)" || die "gh run view $id --json jobs failed"
  jobs="$(jq -r '.jobs[] | select(.conclusion == "failure" or .conclusion == "timed_out" or .conclusion == "startup_failure") | .name' <<<"$json")" ||
    die "unreadable answer of gh run view $id --json jobs"
  [[ -n "$jobs" ]] || { say "run $id failed without a failed job"; return 1; }
  while IFS= read -r job; do
    all=$((all + 1))
    # gh prefixes every line of --log-failed with the job's name and a tab.
    # Colour codes removed first (CI sets CARGO_TERM_COLOR=always).
    lines="$(sed $'s/\x1b\\[[0-9;]*[A-Za-z]//g' "$log" | awk -F'\t' -v j="$job" '$1 == j')" || die "cannot read $log"
    # The failed tests and the failed rows of the sandbox and conformance reports.
    # One awk each, every match of a line (not only the first); awk exits 0 also without a
    # match, so any failure is a failure (no rerun). A row runs to the next row or the line's end.
    tests="$(awk '{ while (match($0, /test [^ ]+ \.\.\. FAILED/)) {
        split(substr($0, RSTART, RLENGTH), w, " "); if (!seen[w[2]]++) print w[2]
        $0 = substr($0, RSTART + RLENGTH) } }' <<<"$lines")" ||
      die "cannot read the failed tests of job \"$job\" in $log"
    rows="$(awk '{ n = split($0, p, /FAIL  /); for (i = 2; i <= n; i++) print "FAIL  " p[i] }' <<<"$lines")" ||
      die "cannot read the failed rows of job \"$job\" in $log"
    if [[ -z "$lines" ]]; then
      say "failed job \"$job\": no lines in the log"
      reason=1
    elif [[ -z "$tests" && -z "$rows" ]] && sigstore_only "$lines"; then
      say "failed job \"$job\": the Sigstore transparency log answered 500 to the provenance attestation, an outside outage (rerun allowed)"
      sigstore=$((sigstore + 1))
    elif grep -Eq 'Total: [1-9][0-9]* \((UNKNOWN|LOW|MEDIUM|HIGH|CRITICAL): ' <<<"$lines"; then
      say "failed job \"$job\": the scan of the image found something"
      reason=1
    elif [[ -z "$tests" && -z "$rows" ]] && grep -Eq -- "$INFRA_RE" <<<"$lines"; then
      say "failed job \"$job\": an infrastructure error and no failed test (rerun allowed)"
    elif flaky="$(only_flaky "$tests" "$rows" "$lines")"; then
      say "failed job \"$job\": only a known flaky check, $flaky (rerun allowed)"
    else
      say "failed job \"$job\": no known infrastructure error or flaky check"
      reason=1
    fi
  done <<<"$jobs"
  [[ $sigstore != "$all" ]] || RERUN_KIND=sigstore
  return "$reason"
}

# wait_run ID WHAT [skipped]: waits until run ID ends; a failure is run again once when rerunnable
# says so, or up to SIGSTORE_RERUNS times when it is the transparency log's outage. With
# "skipped", a run that ends as skipped returns 2 (the caller looks for another run).
wait_run() {
  local id="$1" what="$2" deadline status conclusion attempt want=1 reruns=0 sigstore_reruns=0
  deadline=$(($(now) + RUN_TIMEOUT))
  say "$what: run $id (https://github.com/$REPO/actions/runs/$id)"
  while :; do
    read -r status conclusion attempt <<<"$(run_state "$id")"
    [[ "$attempt" =~ ^[0-9]+$ ]] || die "unreadable attempt of run $id: $attempt"
    # After a rerun, the state of the old attempt does not count (GitHub shows it for a while).
    if ((attempt >= want)) && [[ "$status" == completed ]]; then
      case "$conclusion" in
        success) say "$what: run $id passed"; return 0 ;;
        skipped) [[ "${3:-}" != skipped ]] || { say "$what: run $id was skipped"; return 2; } ;;
      esac
      say "$what: run $id ended with $conclusion"
      if [[ $reruns == 0 || $sigstore_reruns -lt $SIGSTORE_RERUNS ]] && rerunnable "$id" "$what"; then
        if [[ $RERUN_KIND == sigstore && $sigstore_reruns -lt $SIGSTORE_RERUNS ]]; then
          sigstore_reruns=$((sigstore_reruns + 1))
          want=$((attempt + 1))
          say "$what: run $id runs its failed jobs again in $SIGSTORE_WAIT s (transparency log outage: rerun $sigstore_reruns of $SIGSTORE_RERUNS, attempt $want)"
          sleep "$SIGSTORE_WAIT"
          gh run rerun "$id" --repo "$REPO" --failed >/dev/null || die "gh run rerun $id failed"
          deadline=$(($(now) + RUN_TIMEOUT))
          sleep "$POLL"
          continue
        elif [[ $RERUN_KIND != sigstore && $reruns == 0 ]]; then
          reruns=1
          want=$((attempt + 1))
          gh run rerun "$id" --repo "$REPO" --failed >/dev/null || die "gh run rerun $id failed"
          say "$what: run $id runs its failed jobs again (once, attempt $want)"
          deadline=$(($(now) + RUN_TIMEOUT))
          sleep "$POLL"
          continue
        fi
        say "$what: run $id has no rerun left for this failure"
      fi
      die "$what: run $id ended with $conclusion; see https://github.com/$REPO/actions/runs/$id"
    fi
    (($(now) < deadline)) || die "$what: run $id did not end within $RUN_TIMEOUT s; it can still wait for a runner. Start release.sh again: it goes on with the same run"
    sleep "$POLL"
  done
}

# wait_for WORKFLOW BRANCH EVENT_RE WHAT: waits for the run to appear, then for its end. The
# run's id goes to RUN_ID.
RUN_ID=""
wait_for() {
  local id deadline
  deadline=$(($(now) + APPEAR_TIMEOUT))
  while :; do
    id="$(find_run "$1" "$2" "$3")"
    [[ -z "$id" ]] || break
    (($(now) < deadline)) || die "$4: no $1 run for $sha on $2 within $APPEAR_TIMEOUT s"
    sleep "$POLL"
  done
  RUN_ID="$id"
  wait_run "$id" "$4"
}

# image_builds ID: dies unless the run ID of images.yml ran its image builds (the jobs
# "build <image> (no push)") and every one passed (card OPS-7). The jobs are read after the run
# passed (wait_run), also after a rerun.
image_builds() {
  local json names bad
  json="$(gh run view "$1" --repo "$REPO" --json jobs)" || die "gh run view $1 --json jobs failed"
  names="$(jq -r '.jobs[] | select(.name | test("^build .* \\(no push\\)$")) | "\(.name)\t\(.conclusion)"' <<<"$json")" ||
    die "unreadable answer of gh run view $1 --json jobs"
  [[ -n "$names" ]] || die "the images run $1 of $branch has no image build job (https://github.com/$REPO/actions/runs/$1)"
  bad="$(awk -F'\t' '$2 != "success"' <<<"$names")"
  if [[ -n "$bad" ]]; then
    if ! awk -F'\t' '$2 != "skipped" { f = 1 } END { exit f }' <<<"$bad"; then
      die "image builds of $branch did not pass in run $1:"$'\n'"$bad"
    fi
    die "the images run $1 skipped the image builds of $branch: images.yml builds every image only on a push of a branch named integ*, rel*, ops* or s3*; release such a branch (https://github.com/$REPO/actions/runs/$1)"
  fi
  say "image builds of $branch: $(wc -l <<<"$names" | tr -d ' ') images built (run $1)"
}

# run_logged NAME COMMAND...: runs a command with its output on the terminal and in a file
# ($out); returns its exit status.
run_logged() {
  local name="$1" st
  shift
  mkdir -p "$LOG_DIR" || die "cannot make $LOG_DIR"
  out="$LOG_DIR/$name-${sha:0:12}-$(now).log"
  new_log "$out"
  set +e
  "$@" 2>&1 | tee -a "$out"
  st=("${PIPESTATUS[@]}")
  set -e
  # The output file is the evidence of later checks: a failed write fails the step.
  [[ ${st[1]} == 0 ]] || die "cannot write $out"
  return "${st[0]}"
}

# --------------------------------------------------------------------------------- steps

step "1. checks of the commits"
[[ "$(git -C "$ROOT" rev-parse HEAD)" == "$sha" ]] ||
  die "this checkout is not at $sha (the platform step uses this checkout): check out $branch"
status="$(git -C "$ROOT" status --porcelain)" || die "git status failed"
[[ -z "$status" ]] || die "this checkout has uncommitted changes or untracked files"
tip="$(git -C "$ROOT" rev-parse --verify "refs/heads/$branch^{commit}" 2>/dev/null)" ||
  die "no local branch $branch"
[[ "$tip" == "$sha" ]] || die "$sha is not the tip of $branch ($tip)"
git -C "$ROOT" fetch -q origin || die "git fetch origin failed"
main="$(git -C "$ROOT" rev-parse origin/main)"
git -C "$ROOT" merge-base --is-ancestor "$main" "$sha" ||
  die "main cannot fast-forward to $sha: rebase $branch onto origin/main"
range="origin/main..$sha"
count="$(git -C "$ROOT" rev-list --count "$range")"
say "$count commits in $range"
# Whole-line compares (an email can hold spaces, never a newline).
emails="$(git -C "$ROOT" log --format='%ae%n%ce' "$range")" || die "git log failed"
messages="$(git -C "$ROOT" log --format=%B "$range")" || die "git log failed"
# Two lines per commit; an empty email is a line too, and a mismatch.
lines=0 bad=0
if [[ $count -gt 0 ]]; then
  read -r lines bad < <(awk -v a="$AUTHOR" '$0 != a {b++} END {print NR, b + 0}' <<<"$emails")
fi
[[ $lines == $((count * 2)) && $bad == 0 ]] || die "commits with another author or committer than $AUTHOR:"$'\n'"$(git -C "$ROOT" log --format='%h %ae %ce' "$range")"
if awk 'tolower($0) ~ /^[[:space:]]*co-authored-by:/ {f=1} END {exit !f}' <<<"$messages"; then
  die "a commit message has a Co-Authored-By line: $(git -C "$ROOT" log --format='%h' --grep='co-authored-by' -i "$range" | tr '\n' ' ')"
fi
# gitleaks reads the repository with its object store: the main checkout of a worktree.
common="$(cd "$ROOT" && cd "$(git rev-parse --git-common-dir)" && pwd)"
repo_dir="$(dirname "$common")"
[[ -f "$ROOT/.gitleaks.toml" ]] || die "no .gitleaks.toml in $ROOT"
docker run --rm -v "$repo_dir:/repo" -v "$ROOT/.gitleaks.toml:/gitleaks.toml:ro" -w /repo \
  "$GITLEAKS_IMAGE" detect --source /repo --config /gitleaks.toml \
  --log-opts="$main..$sha" --redact --no-banner ||
  die "gitleaks found a leak or did not run (exit $?)"
say "authors, Co-Authored-By and gitleaks: clean"

step "2. push $branch"
# git's messages of the push go to a file first: a refused push of a rewritten branch gets a clear
# message with the next commands instead of git's raw rejection (card OPS-3). The file holds no
# token (the credential helper answers git, not the terminal).
push_err="$(mktemp)" || die "mktemp failed"
if ! push -u origin "$sha:refs/heads/$branch" 2>"$push_err"; then
  # A refused push of a rewritten branch: origin has the branch at a commit that is not an
  # ancestor of $sha. Read origin's branch again to tell it from other push failures.
  if git -C "$ROOT" fetch -q origin "+refs/heads/$branch:refs/remotes/origin/$branch" 2>/dev/null &&
    there="$(git -C "$ROOT" rev-parse --verify -q "refs/remotes/origin/$branch^{commit}")" &&
    ! git -C "$ROOT" merge-base --is-ancestor "$there" "$sha"; then
    rm -f "$push_err"
    # The first -rN name that origin does not have (refs/remotes/origin/* of the last fetch).
    new_name="$(next_name "$branch")"
    for _ in $(seq 1 50); do
      git -C "$ROOT" rev-parse --verify -q "refs/remotes/origin/$new_name" >/dev/null || break
      new_name="$(next_name "$new_name")"
    done
    die "git push of $branch was refused: the branch exists on origin with other history (${there:0:12}, not an ancestor of ${sha:0:12}; a rebase rewrote it). Never force-push: use a new name such as $new_name and release again:"$'\n'"  git -C $(printf '%q' "$ROOT") branch -m $(printf '%q' "$branch") $(printf '%q' "$new_name")"$'\n'"  $(printf '%q' "$ROOT/deploy/staging/release.sh") $(printf '%q' "$new_name") $sha"
  fi
  cat "$push_err" >&2
  rm -f "$push_err"
  die "git push of $branch failed (git's messages above)"
fi
cat "$push_err" >&2
rm -f "$push_err"

step "3. ci and image builds of $branch"
wait_for ci.yml "$branch" push "ci of $branch"
wait_for images.yml "$branch" push "image builds of $branch"
image_builds "$RUN_ID"

step "4. fast-forward main"
git -C "$ROOT" fetch -q origin || die "git fetch origin failed"
main="$(git -C "$ROOT" rev-parse origin/main)"
git -C "$ROOT" merge-base --is-ancestor "$main" "$sha" ||
  die "main moved to $main and cannot fast-forward to $sha: rebase $branch and release again"
if [[ "$main" != "$sha" ]]; then
  push origin "$sha:refs/heads/main" || die "git push of main failed"
else
  say "main is already at $sha"
fi
git -C "$ROOT" fetch -q origin || die "git fetch origin failed"

step "5. ci of main"
wait_for ci.yml main push "ci of main"

step "6. images of $sha"
# A skipped run (the publish job did not run: the run of a failed ci attempt) counts as no run.
deadline=$(($(now) + IMAGES_WAIT))
events='workflow_run|workflow_dispatch'
skipped_ids="" dispatched=0
while :; do
  images="$(find_run images.yml main "$events" "$skipped_ids")"
  if [[ -n "$images" ]]; then
    rc=0
    wait_run "$images" "images of $sha" skipped || rc=$?
    [[ $rc == 2 ]] || break
    skipped_ids="$skipped_ids $images"
    continue
  fi
  if (($(now) >= deadline)); then
    [[ $dispatched == 0 ]] || die "the dispatched images run for $sha did not appear within $APPEAR_TIMEOUT s"
    say "no images run for $sha within $IMAGES_WAIT s of the ci success: starting images.yml by workflow_dispatch"
    gh workflow run images.yml --repo "$REPO" --ref main -f "sha=$sha" >/dev/null ||
      die "gh workflow run images.yml failed"
    dispatched=1 events=workflow_dispatch
    deadline=$(($(now) + APPEAR_TIMEOUT))
    continue
  fi
  sleep "$POLL"
done

# edge_sources WHEN HELP: ops/edge-source-check.sh. A FAIL line is its result: it stops the release and is
# never repeated. Any other failure could not look (exit 2: a node was not read; else tool.sh itself: the
# tunnel, the Hetzner API, docker), so it is tried three times.
edge_sources() {
  local rc try fails
  for try in 1 2 3; do
    rc=0
    run_logged "edge-$1" bash "$HERE/tool.sh" bash deploy/staging/ops/edge-source-check.sh || rc=$?
    [[ $rc != 0 ]] || return 0
    fails="$(grep -E -- "$CHECK_FAIL_RE" "$out" || true)"
    [[ -z "$fails" ]] ||
      die "ops/edge-source-check.sh $1 the platform step failed with a check result (exit $rc, not repeated). $2:"$'\n'"$fails"$'\n'"its output: $out"
    ((try < 3)) || break
    say "the look at the edge could not run (exit $rc, not a check result); again ($((try + 1)) of 3)"
    sleep "$POLL"
  done
  die "ops/edge-source-check.sh $1 the platform step could not run in three tries (exit $rc, not a check result: a node was not read, or the tunnel or an API did not answer). $2; its output: $out"
}

step "7. platform step (secrets-push.sh platform)"
edge_sources before "Nothing changed on staging"
for attempt in 1 2 3; do
  rc=0
  run_logged platform env RUUM_STAGING_APPLY=yes bash "$HERE/secrets-push.sh" platform || rc=$?
  [[ $rc != 0 ]] || break
  # A check result is final, also next to a network error (the rule of ops/netpol-probe.sh: every
  # answer of every try counts). A FAIL of ops/gvisor-check.sh that a repeat could turn into a pass
  # must stop the release here, so a FAIL line is never repeated (review of card OPS-8).
  fails="$(grep -E -- "$CHECK_FAIL_RE" "$out" || true)"
  [[ -z "$fails" ]] ||
    die "secrets-push.sh platform failed with a check result (exit $rc, attempt $attempt of 3, not repeated):"$'\n'"$fails"$'\n'"its output: $out"
  if [[ $attempt -lt 3 ]] && grep -Eiq -- "$NET_RE" "$out"; then
    say "the platform step failed with a network error (exit $rc); again ($((attempt + 1)) of 3)"
    sleep "$POLL"
    continue
  fi
  die "secrets-push.sh platform failed (exit $rc, attempt $attempt of 3); its output: $out"
done
say "the edge: a second look at who reaches it, in $EDGE_WAIT s"
sleep "$EDGE_WAIT"
edge_sources after "Nothing was deployed. When the site is closed, open the edge again (README \"Who reaches the edge\", the way back)"

step "8. deploy $sha"
# deploy.sh reads the ci run and verifies the attestation with gh: the only step with the token.
GH_TOKEN="$token" run_logged deploy bash "$HERE/deploy.sh" "$sha" --acme zerossl ||
  die "deploy.sh $sha --acme zerossl failed (exit $?); its output: $out"

step "9. checks of staging"
# The network check runs before the other checks: those wake test apps, which then hold the room of
# its probe pods for 15 minutes (card OPS-13, backlog O-108).
rest="the other checks of this step did not run: run deploy/staging/status.sh --checks and tool.sh bash deploy/staging/ops/rbac-check.sh live too"
rc=0
run_logged netpol bash "$HERE/status.sh" --netpol || rc=$?
if [[ $rc == 2 ]]; then
  die "status.sh --netpol could not probe every path (exit 2: an infrastructure error, the admin tunnel or the API, not a policy failure; its INFRA lines say which): run deploy/staging/status.sh --netpol again; $rest; its output: $out"
elif [[ $rc == 3 ]]; then
  die "status.sh --netpol could not run every check (exit 3: for example no room on a node for a probe pod, or a cluster read that failed; no path got a wrong answer; its lines with \"not checked\" say which): let test apps sleep (15 minutes without a visit), then run deploy/staging/status.sh --netpol again; $rest; its output: $out"
elif [[ $rc != 0 ]]; then
  die "status.sh --netpol failed (exit $rc): with FAIL lines a path got a wrong answer, without them status.sh or tool.sh itself failed (for example the admin tunnel is not up; exit 64 is a bad NETPOL_PROBE_* setting); its output: $out"
fi
run_logged checks bash "$HERE/status.sh" --checks || die "status.sh --checks failed (exit $?); its output: $out"
rc=0
fails="$(grep -E '(^|[[:space:]])FAIL' "$out")" || rc=$?
[[ $rc == 0 || $rc == 1 ]] || die "cannot read the output of status.sh --checks: $out"
[[ -z "$fails" ]] || die "status.sh --checks reported failures:"$'\n'"$fails"
# A check whose cluster read kept failing (card OPS-8) prints an ERROR line and no success line:
# name it as a read error of the admin tunnel, not a check result.
unread="$(grep -F '(a cluster read, not a check result)' "$out" || true)"
[[ -z "$unread" ]] ||
  die "status.sh --checks could not read the cluster (a flaky admin tunnel or API, not a check result): run deploy/staging/status.sh --checks again:"$'\n'"$unread"
# A test app got no place in its space (card OPS-12, ops/app-call.sh): the check could not look, which is
# neither a pass nor a fault of the release.
noplace="$(grep -E '^BLOCKED .*\(no place for a test app, not a check result\)' < <(tr -d '\r' <"$out") || true)"
[[ -z "$noplace" ]] ||
  die "status.sh --checks could not check everything: a test app got no place in its space (not a check result): let other apps of the space sleep (15 minutes without a visit), then run deploy/staging/status.sh --checks again:"$'\n'"$noplace"
# A release tests the report path: without its host the two report checks SKIP and prove nothing
# (Kimi review of REPORT-6). status.sh --checks alone may SKIP them.
skips="$(grep -E '^SKIP report (replicas|edge): ' < <(tr -d '\r' <"$out") || true)"
[[ -z "$skips" ]] ||
  die "the report checks did not run: a release needs STG_SMOKE_REPORT_HOST in secrets.env, the host of a public live app (README \"Turning the report widget on for a test app\"):"$'\n'"$skips"
# A check that crashed (an unbound variable, a missing tool, error-log-check's exit 2, tool.sh
# without its container) prints no FAIL line: each check must also print its success line.
for want in '^smoke: all checks passed$' '^smoke-apps: all checks passed$' \
  '^[[:space:]]*PASS: [0-9]+ ERROR lines since the last deploy' '^runtime-api-check: all checks passed( \(binding path BLOCKED\))?$' \
  '^egress-check: (all checks passed( \(app path SKIPPED\))?|the internet of apps and builds is off)$' \
  '^jobs-check: (all checks passed( \(job app SKIPPED\))?|scheduled jobs are off)$' \
  '^report replicas: all checks passed$' '^report edge: all checks passed$'; do
  rc=0
  grep -Eq -- "$want" < <(tr -d '\r' <"$out") || rc=$?
  [[ $rc == 0 || $rc == 1 ]] || die "cannot read the output of status.sh --checks: $out"
  [[ $rc == 0 ]] || die "status.sh --checks has no line matching $want (a check did not finish); its output: $out"
done
# The binding path of the runtime API needs the person's test apps once (README "The runtime API
# on staging"): until then the release says so; with STG_SMOKE_RTAPI_CALLER_HOST it is required.
if grep -qx 'runtime-api-check: all checks passed (binding path BLOCKED)' < <(tr -d '\r' <"$out"); then
  echo "WARNING: the runtime API's binding path was not tested (no STG_SMOKE_RTAPI_CALLER_HOST; the person's step in README \"The runtime API on staging\")" >&2
fi
# The settings of the visitor check (card APP-ENV): a sandbox that another release started may not have
# them. That proves nothing about this release, so say it.
unproven="$(grep -E '^BLOCKED the settings of the visitor check' < <(tr -d '\r' <"$out") || true)"
[[ -z "$unproven" ]] || printf 'WARNING: %s\n' "$unproven" >&2
# The internet of apps (card EGRESS-1): the release says when it is off. On, it needs every proof
# but one: the test app needs an npm dependency, so it can be built only after the first release
# with the internet on. Until STG_SMOKE_EGRESS_HOST names it, the release goes on and says so.
if grep -qx 'egress-check: all checks passed (app path SKIPPED)' < <(tr -d '\r' <"$out"); then
  echo "WARNING: THE INTERNET OF APPS IS ON, BUT egress.allow OF A REAL APP IS NOT TESTED (no STG_SMOKE_EGRESS_HOST). Deploy testapps/node22-egress and set it (README \"Internet for apps and builds\"); to turn the internet off at once: deploy/staging/tool.sh bash deploy/staging/ops/egress-off.sh" >&2
fi
if grep -qx 'egress-check: the internet of apps and builds is off' < <(tr -d '\r' <"$out"); then
  echo "WARNING: apps and builds have no internet: egress.control is false in charts/ruum (README \"Internet for apps and builds\")" >&2
fi
# The scheduled jobs of apps (card JOBS-1): the release goes on without the test app and with jobs
# turned off, and says so. A NOTE (jobs that nobody runs, a scheduler that is behind) is no failure.
if grep -qx 'jobs-check: all checks passed (job app SKIPPED)' < <(tr -d '\r' <"$out"); then
  echo "WARNING: that a due job starts once was not tested on staging (no STG_SMOKE_JOBS_HOST; the person's step in README \"Scheduled jobs on staging\")" >&2
fi
if grep -qx 'jobs-check: scheduled jobs are off' < <(tr -d '\r' <"$out"); then
  echo "WARNING: scheduled jobs are off: an app with jobs cannot be deployed (jobs.enabled of charts/ruum, README \"Scheduled jobs on staging\")" >&2
fi
# A test app that gave its answer only after more than one call (card OPS-12): the release says it.
notes="$(grep -E '^NOTE app call: .* was asked ' < <(tr -d '\r' <"$out") || true)"
[[ -z "$notes" ]] || sed 's/^/WARNING: /' <<<"$notes" >&2
notes="$(grep -E '^NOTE jobs: ' < <(tr -d '\r' <"$out") || true)"
[[ -z "$notes" ]] || sed 's/^/WARNING: /' <<<"$notes" >&2
# A log of the gateway that is not complete proves less, but it is no failure (an app can make the
# gateway log a lot; card REPORT-6): the release says so.
notes="$(grep -E '^NOTE report edge: ' < <(tr -d '\r' <"$out") || true)"
[[ -z "$notes" ]] || sed 's/^/WARNING: /' <<<"$notes" >&2
run_logged rbac bash "$HERE/tool.sh" bash deploy/staging/ops/rbac-check.sh live ||
  die "the live rbac check failed (exit $?); its output: $out"

STEP=""
say "released $sha: main, images, platform, deploy and checks are done"

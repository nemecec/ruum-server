#!/usr/bin/env bash
# Tests of release.sh (card REL-1), offline. Each case makes a fresh git repository with a bare
# "origin" in a temporary folder and copies release.sh into it, next to fake secrets-push.sh,
# deploy.sh, status.sh and tool.sh (the steps that reach staging and its kubectl). gh, docker
# (gitleaks) and git are fakes on PATH: the fake git logs each call and runs the real git against
# the local origin. Needs jq. Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RELEASE="$HERE/../release.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
REAL_GIT="$(command -v git)"
TOKEN="ghp_FAKE_TOKEN_0123456789"
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

# ---------------------------------------------------------------------------------- fakes

mkdir -p "$TMP/bin"
cat >"$TMP/bin/git" <<EOF
#!/usr/bin/env bash
printf 'git %s\n' "\$*" >>"\$FAKE_STATE/calls"
if [[ -f "\$FAKE_STATE/git-fail" && " \$* " == *" \$(cat "\$FAKE_STATE/git-fail") "* ]]; then echo "fake git: failure" >&2; exit 128; fi
exec "$REAL_GIT" "\$@"
EOF
cat >"$TMP/bin/docker" <<'EOF'
#!/usr/bin/env bash
printf 'docker %s\n' "$*" >>"$FAKE_STATE/calls"
exit "$(cat "$FAKE_STATE/gitleaks-rc" 2>/dev/null || echo 0)"
EOF
# gh: answers come from files in $FAKE_STATE. For a key K, the Nth call prints K.N when it exists,
# else K. Keys: list-<workflow>-<branch> (gh run list; list-...-dispatched after a workflow_dispatch),
# view-<id> (gh run view --json status; view-<id>-rerun after a rerun, with attempt 2 unless the
# answer has one), jobs-<id> (jobs-<id>.N for the Nth read, card OPS-7), log-<id>. gh api user prints the file login (default nemecec).
# view-<id>-fails: how many of the next state reads of run <id> fail (an API hiccup, card OPS-4).
# user-fails, list-fails: how many of the next gh api user and gh run list calls fail (a network
# drop, card OPS-8); user-401: gh api user answers HTTP 401 (a refused token).
cat >"$TMP/bin/gh" <<EOF
#!/usr/bin/env bash
S="\$FAKE_STATE"
printf 'gh %s\n' "\$*" >>"\$S/calls"
# fails FILE MESSAGE: fails the call with MESSAGE while the counter in FILE is above 0.
fails() {
  local f="\$S/\$1"
  if [[ -s "\$f" ]] && (( \$(cat "\$f") > 0 )); then
    echo \$((\$(cat "\$f") - 1)) >"\$f"
    echo "\$2" >&2; exit 1
  fi
}
answer() {
  local k="\$1" n
  n=\$((\$(cat "\$S/n-\$k" 2>/dev/null || echo 0) + 1))
  echo "\$n" >"\$S/n-\$k"
  if [[ -f "\$S/\$k.\$n" ]]; then cat "\$S/\$k.\$n"
  elif [[ -f "\$S/\$k" ]]; then cat "\$S/\$k"
  else echo "fake gh: no answer for \$k" >&2; exit 1; fi
}
case "\$1 \$2" in
  "auth token") echo "$TOKEN" ;;
  "api user")
    fails "user-fails" "error connecting to api.github.com"
    [[ -f "\$S/user-401" ]] && { echo "HTTP 401: Bad credentials (https://api.github.com/user)" >&2; exit 1; }
    cat "\$S/login" 2>/dev/null || echo nemecec ;;
  "run list")
    fails "list-fails" "Get \"https://api.github.com/repos/x/actions/runs\": dial tcp: lookup api.github.com: i/o timeout"
    wf="" br=""
    while [[ \$# -gt 0 ]]; do
      case "\$1" in --workflow) wf="\$2"; shift ;; --branch) br="\$2"; shift ;; esac
      shift
    done
    k="list-\${wf%.yml}-\${br//\//_}"
    [[ -f "\$S/dispatched" && -f "\$S/\$k-dispatched" ]] && k="\$k-dispatched"
    answer "\$k" ;;
  "run view")
    id="\$3"
    case "\$*" in
      *--log-failed*) cat "\$S/log-\$id" 2>/dev/null ;;
      *"--json jobs"*) answer "jobs-\$id" ;;
      *) f="\$S/view-\$id-fails"
         if [[ -s "\$f" ]] && (( \$(cat "\$f") > 0 )); then
           echo \$((\$(cat "\$f") - 1)) >"\$f"
           echo "fake gh: HTTP 502: Server Error" >&2; exit 1
         fi
         if [[ -f "\$S/rerun-\$id" ]]; then answer "view-\$id-rerun" | jq -c '. + {attempt: (.attempt // 2)}'
         else answer "view-\$id"; fi ;;
    esac ;;
  "run rerun") touch "\$S/rerun-\$3" ;;
  "workflow run") touch "\$S/dispatched" ;;
  *) echo "fake gh: unknown call \$*" >&2; exit 1 ;;
esac
EOF
chmod +x "$TMP/bin/"*

# The fake staging steps, committed into each repository next to release.sh.
mkdir -p "$TMP/steps"
cat >"$TMP/steps/secrets-push.sh" <<'EOF'
#!/usr/bin/env bash
S="$FAKE_STATE"
n=$(($(cat "$S/n-platform" 2>/dev/null || echo 0) + 1)); echo "$n" >"$S/n-platform"
printf 'secrets-push.sh %s APPLY=%s token=%s\n' "$*" "${RUUM_STAGING_APPLY:-}" "${GH_TOKEN:+set}" >>"$S/calls"
if [[ -f "$S/platform-fail.$n" ]]; then cat "$S/platform-fail.$n"; exit 1; fi
echo "platform: done"
EOF
cat >"$TMP/steps/deploy.sh" <<'EOF'
#!/usr/bin/env bash
printf 'deploy.sh %s token=%s\n' "$*" "${GH_TOKEN:+set}" >>"$FAKE_STATE/calls"
exit "$(cat "$FAKE_STATE/deploy-rc" 2>/dev/null || echo 0)"
EOF
cat >"$TMP/steps/status.sh" <<'EOF'
#!/usr/bin/env bash
printf 'status.sh %s token=%s\n' "$*" "${GH_TOKEN:+set}" >>"$FAKE_STATE/calls"
case "$1" in
  --checks) cat "$FAKE_STATE/checks-out" 2>/dev/null ||
    printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nruntime-api-check: all checks passed\negress-check: all checks passed\njobs-check: all checks passed\nreport replicas: all checks passed\nreport edge: all checks passed\n'
    exit 0 ;;
  --netpol) exit "$(cat "$FAKE_STATE/netpol-rc" 2>/dev/null || echo 0)" ;;
esac
EOF
cat >"$TMP/steps/tool.sh" <<'EOF'
#!/usr/bin/env bash
printf 'tool.sh %s token=%s\n' "$*" "${GH_TOKEN:+set}" >>"$FAKE_STATE/calls"
if [[ "$*" == *edge-source-check.sh* ]]; then # edge-rc.N: the exit status of the Nth look at the edge
  n=$(($(cat "$FAKE_STATE/n-edge" 2>/dev/null || echo 0) + 1)); echo "$n" >"$FAKE_STATE/n-edge"
  cat "$FAKE_STATE/edge-out.$n" 2>/dev/null # edge-out.N: what it printed
  exit "$(cat "$FAKE_STATE/edge-rc.$n" 2>/dev/null || echo 0)"
fi
exit "$(cat "$FAKE_STATE/rbac-rc" 2>/dev/null || echo 0)"
EOF

# ---------------------------------------------------------------------------------- cases

# setup NAME: a fresh origin, a checkout W on branch ops/x with one new commit SHA, a state dir S.
setup() {
  local c="$TMP/case-$1"
  mkdir -p "$c/state"
  S="$c/state"
  W="$c/work"
  "$REAL_GIT" init -q --bare -b main "$c/origin.git"
  "$REAL_GIT" init -q -b main "$W"
  "$REAL_GIT" -C "$W" config user.name "Neeme Praks"
  "$REAL_GIT" -C "$W" config user.email neeme@praks.net
  mkdir -p "$W/deploy/staging"
  cp "$RELEASE" "$W/deploy/staging/release.sh"
  cp "$TMP/steps/"*.sh "$W/deploy/staging/"
  echo 'title = "test"' >"$W/.gitleaks.toml"
  "$REAL_GIT" -C "$W" add -A
  "$REAL_GIT" -C "$W" commit -q -m "base"
  "$REAL_GIT" -C "$W" remote add origin "$c/origin.git"
  "$REAL_GIT" -C "$W" push -q origin main 2>/dev/null
  "$REAL_GIT" -C "$W" checkout -q -b ops/x
  echo change >"$W/file.txt"
  "$REAL_GIT" -C "$W" add file.txt
  "$REAL_GIT" -C "$W" commit -q -m "a change"
  SHA="$("$REAL_GIT" -C "$W" rev-parse HEAD)"
  # Default answers: every run exists and passed.
  run 101 push >"$S/list-ci-ops_x"
  run 201 push >"$S/list-ci-main"
  run 301 workflow_run >"$S/list-images-main"
  # Card OPS-7: the images run of the branch's push, with its image builds passed.
  run 501 push >"$S/list-images-ops_x"
  builds success success >"$S/jobs-501"
  for id in 101 201 301 401 501; do view completed success >"$S/view-$id"; done
}
# builds CONCLUSION...: a gh run view --json jobs answer of an images run: the job scope and one
# job "build <image> (no push)" per conclusion.
builds() {
  local out='{"jobs":[{"name":"scope of the image builds","conclusion":"success"}' i=0 c
  for c in "$@"; do
    i=$((i + 1))
    out+=",{\"name\":\"build image$i (no push)\",\"conclusion\":\"$c\"}"
  done
  printf '%s]}\n' "$out"
}
# run ID EVENT: a gh run list answer with one run of $SHA.
run() { printf '[{"databaseId":%s,"headSha":"%s","event":"%s","status":"completed","conclusion":"success","createdAt":"2026-12-03T10:00:00Z"}]\n' "$1" "$SHA" "$2"; }
view() { printf '{"status":"%s","conclusion":"%s"}\n' "$1" "$2"; }
jobs() { printf '{"jobs":[{"name":"%s","conclusion":"failure"},{"name":"cargo-deny","conclusion":"success"}]}\n' "$1"; }

# release [ARGS...]: runs release.sh in W; the output in $OUT, the exit status in $RC.
release() {
  RC=0
  OUT="$(cd "$W" && env -u GH_TOKEN PATH="$TMP/bin:$PATH" FAKE_STATE="$S" RUUM_RELEASE_LOG_DIR="$S/logs" \
    RUUM_RELEASE_POLL=0 RUUM_RELEASE_APPEAR_TIMEOUT=0 RUUM_RELEASE_IMAGES_WAIT=0 RUUM_RELEASE_VIEW_BACKOFF=0 \
    RUUM_RELEASE_SIGSTORE_WAIT=0 RUUM_RELEASE_EDGE_WAIT="${EDGE_WAIT_VALUE:-0}" bash deploy/staging/release.sh "$@" 2>&1)" || RC=$?
}
has() { [[ "$OUT" == *"$1"* ]] && ok "release: $2" || { bad "release: $2 (no '$1')"; sed 's/^/     /' <<<"$OUT" | tail -15; }; }
called() { grep -qF -- "$1" "$S/calls" && ok "release: $2" || bad "release: $2 (no call '$1')"; }
not_called() { ! grep -qF -- "$1" "$S/calls" 2>/dev/null && ok "release: $2" || bad "release: $2 (call '$1')"; }
code() { [[ $RC == "$1" ]] && ok "release: $2" || { bad "release: $2 (exit $RC, want $1)"; sed 's/^/     /' <<<"$OUT" | tail -15; }; }
origin_at() { "$REAL_GIT" --git-dir="$TMP/case-$1/origin.git" rev-parse --verify -q "refs/heads/$2" 2>/dev/null; }
# order A B DESCRIPTION: the first call with A comes before the first call with B.
order() {
  local a b
  a="$(grep -nF -- "$1" "$S/calls" | head -n 1 | cut -d: -f1)"
  b="$(grep -nF -- "$2" "$S/calls" | head -n 1 | cut -d: -f1)"
  [[ -n "$a" && -n "$b" && $a -lt $b ]] && ok "release: $3" || bad "release: $3 ($1 at ${a:-none}, $2 at ${b:-none})"
}

echo "== release.sh: the whole release"
setup happy
release ops/x "$SHA"
code 0 "a clean commit with green runs is released"
[[ "$(origin_at happy main)" == "$SHA" ]] && ok "release: main on origin is fast-forwarded to the commit" || bad "release: main on origin is not at the commit"
[[ "$(origin_at happy ops/x)" == "$SHA" ]] && ok "release: the branch is pushed" || bad "release: the branch is not on origin"
called "docker run" "gitleaks runs"
grep -qE "^docker run .* detect .*--log-opts=[0-9a-f]{40}\.\.$SHA --redact" "$S/calls" &&
  ok "release: gitleaks scans origin/main..sha, redacted" || bad "release: gitleaks call: $(grep '^docker' "$S/calls")"
order "docker run" "push -u origin $SHA:refs/heads/ops/x" "gitleaks runs before the push"
order "push -u origin $SHA:refs/heads/ops/x" "gh run list --repo nemecec/ruum-server --workflow ci.yml --branch ops/x" "the branch is pushed before its ci is read"
order "--workflow ci.yml --branch ops/x" "push origin $SHA:refs/heads/main" "main moves only after the branch's ci"
order "--workflow images.yml --branch ops/x" "push origin $SHA:refs/heads/main" "main moves only after the branch's image builds (card OPS-7)"
called "gh run view 501 --repo nemecec/ruum-server --json jobs" "reads the image build jobs of the branch's images run (card OPS-7)"
has "image builds of ops/x: 2 images built (run 501)" "says how many images were built (card OPS-7)"
order "push origin $SHA:refs/heads/main" "--workflow ci.yml --branch main" "main's ci is read after the push of main"
order "--workflow images.yml --branch main" "secrets-push.sh platform APPLY=yes" "the platform step comes after the images"
called "secrets-push.sh platform APPLY=yes" "the platform step runs with RUUM_STAGING_APPLY=yes"
order "secrets-push.sh platform" "deploy.sh $SHA --acme zerossl" "deploy.sh <sha> --acme zerossl after the platform step"
[[ "$(grep -oE '^(secrets-push|deploy)\.sh|edge-source-check' "$S/calls" | paste -sd ' ' -)" == "edge-source-check secrets-push.sh edge-source-check deploy.sh" ]] &&
  ok "release: looks at the sources of the edge before and after the platform step, before the deploy (card CTRLSAFE)" ||
  bad "release: the looks at the edge: $(grep -oE '^(secrets-push|deploy)\.sh|edge-source-check' "$S/calls" | paste -sd ' ' -)"
order "deploy.sh $SHA" "status.sh --netpol" "status.sh --netpol after the deploy"
order "status.sh --netpol" "status.sh --checks" "status.sh --netpol before the checks, which wake test apps (card OPS-13)"
order "status.sh --checks" "tool.sh bash deploy/staging/ops/rbac-check.sh live" "the live rbac check last"
not_called "gh workflow run" "no workflow_dispatch when the images run came"
not_called "gh run rerun" "no rerun of green runs"
[[ "$OUT" != *"$TOKEN"* ]] && ! grep -qF "$TOKEN" "$S/calls" && ok "release: the GitHub token is never printed or passed on a command line" || bad "release: the token leaked"
if grep -E '^git ' "$S/calls" | grep -F 'credential.helper' | grep -vqE ' push '; then
  bad "release: the credential helper is used outside a push"
else
  ok "release: the credential helper is used for pushes only"
fi
[[ "$(grep -E '^git .*credential.helper=!f' "$S/calls" | grep -c ' push ')" == 2 ]] &&
  ok "release: both pushes (branch, main) use the gh user's credential helper" || bad "release: pushes without the credential helper"
has "released $SHA" "says what it released"
called "deploy.sh $SHA --acme zerossl token=set" "deploy.sh gets the token (it calls gh)"
grep -E '^(secrets-push|status|tool)\.sh ' "$S/calls" | grep -qv 'token=$' &&
  bad "release: a staging step other than deploy.sh got GH_TOKEN" || ok "release: no staging step other than deploy.sh gets GH_TOKEN (review note)"
[[ -z "$(find "$S/logs" -type f -perm -004 2>/dev/null)" && -n "$(ls "$S/logs")" ]] &&
  ok "release: the log files are not readable by others (review note)" || bad "release: log modes: $(ls -l "$S/logs")"
release ops/x "$SHA"
code 0 "a second run after a release finds every step done"
[[ "$(grep -c 'push origin .*refs/heads/main' "$S/calls")" == 1 ]] && ok "release: the second run does not push main again" || bad "release: main pushed twice"

echo "== release.sh: the checks of the commits"
setup author
GIT_AUTHOR_EMAIL=someone@example.com "$REAL_GIT" -C "$W" commit -q --allow-empty -m "other author"
SHA="$("$REAL_GIT" -C "$W" rev-parse HEAD)"
release ops/x
code 1 "refuses a commit by another author"
has "another author or committer" "names the author problem"
[[ -z "$(origin_at author ops/x)" ]] && ok "release: nothing is pushed after a failed check" || bad "release: pushed after a failed check"
not_called "docker run" "gitleaks does not run after a failed author check"

setup committer
GIT_COMMITTER_EMAIL=bot@example.com "$REAL_GIT" -C "$W" commit -q --allow-empty -m "other committer"
release ops/x
code 1 "refuses a commit by another committer"

setup spaced
GIT_AUTHOR_EMAIL="neeme@praks.net neeme@praks.net" GIT_COMMITTER_EMAIL=bot@example.com "$REAL_GIT" -C "$W" commit -q --allow-empty -m "spaced"
release ops/x
code 1 "refuses an author email with spaces that repeats the allowed one (Kimi review)"

setup emptyemail
GIT_COMMITTER_EMAIL="" "$REAL_GIT" -C "$W" -c user.useConfigOnly=false commit -q --allow-empty -m "empty committer email" 2>/dev/null ||
  { tree="$("$REAL_GIT" -C "$W" write-tree)"; c="$(GIT_COMMITTER_EMAIL="" "$REAL_GIT" -C "$W" commit-tree "$tree" -p HEAD -m "empty committer email")"; "$REAL_GIT" -C "$W" reset -q --hard "$c"; }
[[ -z "$("$REAL_GIT" -C "$W" log -1 --format=%ce)" ]] || bad "release: the fixture has no empty committer email"
release ops/x
code 1 "refuses an empty committer email (Kimi review)"
setup emptyauthor
tree="$("$REAL_GIT" -C "$W" write-tree)"
c="$(GIT_AUTHOR_EMAIL="" "$REAL_GIT" -C "$W" commit-tree "$tree" -p HEAD -m "empty author email")"
"$REAL_GIT" -C "$W" reset -q --hard "$c"
c="$("$REAL_GIT" -C "$W" commit-tree "$tree" -p HEAD -m "a later commit")"
"$REAL_GIT" -C "$W" reset -q --hard "$c"
release ops/x
code 1 "refuses an empty author email in the middle of the range"

setup bigcoauthor
for _ in $(seq 1 60); do
  head -c 4000 /dev/zero | tr '\0' 'x' >"$TMP/msg"
  "$REAL_GIT" -C "$W" commit -q --allow-empty -F "$TMP/msg"
done
"$REAL_GIT" -C "$W" commit -q --allow-empty -m "newest" -m "Co-Authored-By: Someone <s@example.com>"
release ops/x
code 1 "refuses a Co-Authored-By line in the newest of many long commits (no SIGPIPE, Kimi review)"

setup coauthor
"$REAL_GIT" -C "$W" commit -q --allow-empty -m "change" -m "Co-Authored-By: Someone <s@example.com>"
release ops/x
code 1 "refuses a Co-Authored-By line"
has "Co-Authored-By" "names the Co-Authored-By problem"
setup coauthor2
"$REAL_GIT" -C "$W" commit -q --allow-empty -m "change" -m "  co-authored-by: Someone <s@example.com>"
release ops/x
code 1 "refuses a co-authored-by line in any case and with leading spaces"

setup leak
echo 1 >"$S/gitleaks-rc"
release ops/x
code 1 "refuses when gitleaks exits 1"
has "gitleaks found a leak or did not run (exit 1)" "names the gitleaks failure and its exit status"
[[ -z "$(origin_at leak ops/x)" ]] && ok "release: nothing is pushed after a gitleaks failure" || bad "release: pushed after a gitleaks failure"

setup nottip
release ops/x "$("$REAL_GIT" -C "$W" rev-parse HEAD~1)"
code 1 "refuses a commit that is not the checkout's HEAD"
setup dirty
echo dirty >>"$W/file.txt"
release ops/x
code 1 "refuses a checkout with uncommitted changes"
has "uncommitted" "names the uncommitted changes"
setup untracked
echo x >"$W/deploy/staging/new.yaml"
release ops/x
code 1 "refuses a checkout with an untracked file (the platform step reads this checkout)"
setup moved
"$REAL_GIT" -C "$W" checkout -q main
echo other >"$W/other.txt"
"$REAL_GIT" -C "$W" add other.txt
"$REAL_GIT" -C "$W" commit -q -m "main moved"
"$REAL_GIT" -C "$W" push -q origin main 2>/dev/null
"$REAL_GIT" -C "$W" checkout -q ops/x
release ops/x
code 1 "refuses a branch that main cannot fast-forward to"
has "rebase ops/x onto origin/main" "says to rebase"
release main
code 1 "refuses to release main itself"
release -x
code 2 "prints the usage for an option"
setup otheruser
echo someone >"$S/login"
RC=0; OUT="$(cd "$W" && PATH="$TMP/bin:$PATH" FAKE_STATE="$S" GH_TOKEN=ghp_OTHER_FAKE bash deploy/staging/release.sh ops/x 2>&1)" || RC=$?
code 1 "refuses a GH_TOKEN of another user than the pushes use (review note)"
has "belongs to someone, not to nemecec" "names the user of the token"
[[ "$OUT" != *ghp_OTHER_FAKE* ]] && ok "release: the other token is not printed" || bad "release: the other token was printed"
not_called "push" "nothing is pushed with another user's token"
setup baduser
RC=0; OUT="$(cd "$W" && env -u GH_TOKEN PATH="$TMP/bin:$PATH" FAKE_STATE="$S" RUUM_RELEASE_GH_USER='x; touch pwned' bash deploy/staging/release.sh ops/x 2>&1)" || RC=$?
code 1 "refuses a gh user name that is no GitHub user name (it goes into the credential helper)"
not_called "push" "nothing is pushed with a bad user name"

echo "== release.sh: CI runs"
setup flaky
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tUNKNOWN STEP\t2026-12-03T10:00:00Z   FAIL  memory: a memory hog ends as out of memory (Exited)\nunit tests and migrations\tUNKNOWN STEP\t2026-12-03T10:00:01Z test the_sandbox_holds ... FAILED\n' >"$S/log-101"
view in_progress "" >"$S/view-101-rerun.1"
view completed success >"$S/view-101-rerun"
release ops/x
code 0 "a known flaky failure of ci is run again once and the release goes on"
[[ "$(grep -c 'gh run rerun 101 --repo nemecec/ruum-server --failed' "$S/calls")" == 1 ]] && ok "release: one rerun of the failed jobs" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
has "known flaky check, FAIL  memory: a memory hog ends as out of memory" "names the flaky check"
ls "$S/logs/"ci-of-ops-x-101-*.log >/dev/null 2>&1 && ok "release: the log of the failed run is saved first" || bad "release: no saved log: $(ls "$S/logs" 2>&1)"

setup driverbug
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory (Exited(Completed(137)), run 1: the engine sent its oom event (["x"]), the driver missed it)\nunit tests and migrations\tx\ttest the_sandbox_holds ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "the memory row that says the driver missed the engine's oom event is no flaky check (review note)"
not_called "gh run rerun" "no rerun of a driver bug"
setup rerunrace
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory\nunit tests and migrations\tx\ttest the_sandbox_holds ... FAILED\n' >"$S/log-101"
printf '{"status":"completed","conclusion":"failure","attempt":1}\n' >"$S/view-101-rerun.1"
view completed success >"$S/view-101-rerun"
release ops/x
code 0 "after a rerun the old attempt's failure is not read as the rerun's end (review note)"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: still one rerun" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"

setup infra
view completed failure >"$S/view-201"
jobs "tenant isolation and permission suites" >"$S/jobs-201"
printf 'tenant isolation and permission suites\tset up\tcurl: (6) Could not resolve host: index.crates.io\n' >"$S/log-201"
view completed success >"$S/view-201-rerun"
release ops/x
code 0 "an infrastructure failure of main's ci is run again once"
called "gh run rerun 201" "reruns main's ci"

setup twice
view completed failure >"$S/view-101"
view completed failure >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\tFAIL  memory: a memory hog ends as out of memory\nunit tests and migrations\tx\ttest the_sandbox_holds ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "a second failure after the rerun stops the release"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: never more than one rerun" || bad "release: more than one rerun"
[[ "$(origin_at twice main)" != "$SHA" ]] && ok "release: main does not move after a red ci" || bad "release: main moved after a red ci"

setup real
view completed failure >"$S/view-101"
printf '{"jobs":[{"name":"unit tests and migrations","conclusion":"failure"},{"name":"rust fmt and clippy","conclusion":"failure"}]}\n' >"$S/jobs-101"
printf 'unit tests and migrations\tx\tFAIL  memory: a memory hog ends as out of memory\nrust fmt and clippy\tx\terror: unused variable\n' >"$S/log-101"
release ops/x
code 1 "a real failure next to a flaky one is not run again"
not_called "gh run rerun" "no rerun for a real failure"
has 'failed job "rust fmt and clippy": no known infrastructure error or flaky check' "names the job with the real failure"
has "actions/runs/101" "links the failed run"
not_called "secrets-push.sh" "staging is not touched after a red ci"

setup flakyplus
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory (Exited)\nunit tests and migrations\tx\ttest the_sandbox_holds ... FAILED\nunit tests and migrations\tx\ttest nodes::tests::rename_keeps_tenant ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "a flaky failure next to another failed test in the same job is not run again (Kimi review)"
not_called "gh run rerun" "no rerun when another test failed too"
setup flakyrow
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory (Exited)\nunit tests and migrations\tx\t  FAIL  network: the metadata address is not reached\nunit tests and migrations\tx\ttest the_sandbox_holds ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "a flaky memory row next to another failed sandbox row is not run again"
setup colour
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory\nunit tests and migrations\tx\ttest the_sandbox_holds ... \033[31mFAILED\033[0m\nunit tests and migrations\tx\ttest other::real_failure ... \033[31mFAILED\033[0m\n' >"$S/log-101"
release ops/x
code 1 "a coloured log with a real failed test next to the flaky one is not run again (Kimi review)"
not_called "gh run rerun" "no rerun for the coloured real failure"
setup colourflaky
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  \033[1mFAIL\033[0m  memory: a memory hog ends as out of memory\nunit tests and migrations\tx\ttest the_sandbox_holds ... \033[31mFAILED\033[0m\n' >"$S/log-101"
release ops/x
code 0 "a coloured log of only the flaky check is run again once"
setup parsefail
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\tCould not resolve host: example.com\nunit tests and migrations\tx\ttest other::real_failure ... FAILED\n' >"$S/log-101"
mkdir -p "$S/awkbin"
printf '#!/usr/bin/env bash\n[[ "$*" == *FAILED* ]] && exit 2\nexec %q "$@"\n' "$(command -v awk)" >"$S/awkbin/awk"
chmod +x "$S/awkbin/awk"
RC=0; OUT="$(cd "$W" && env -u GH_TOKEN PATH="$S/awkbin:$TMP/bin:$PATH" FAKE_STATE="$S" RUUM_RELEASE_LOG_DIR="$S/logs" \
  RUUM_RELEASE_POLL=0 RUUM_RELEASE_APPEAR_TIMEOUT=0 RUUM_RELEASE_IMAGES_WAIT=0 bash deploy/staging/release.sh ops/x 2>&1)" || RC=$?
code 1 "a failure to read the failed tests is no evidence for a rerun (Kimi re-check)"
not_called "gh run rerun" "no rerun after a parse failure"
not_called "push origin $SHA:refs/heads/main" "main does not move after a parse failure"
setup oneline
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory\nunit tests and migrations\tx\ttest the_sandbox_holds ... FAILED test other::real_failure ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "two failed tests on one log line are both read (Kimi re-check 2)"
not_called "gh run rerun" "no rerun when the second test on a line is a real failure"
setup onerow
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory (x)  FAIL  network: reached\nunit tests and migrations\tx\ttest the_sandbox_holds ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "two failed rows on one log line are both read"
setup passingflaky
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  pass  memory: a memory hog ends as out of memory (OutOfMemory)\nunit tests and migrations\tx\terror[E0425]: cannot find value\n' >"$S/log-101"
release ops/x
code 1 "a passing memory row next to a compile error is no evidence for a rerun (Kimi review)"
not_called "gh run rerun" "no rerun without a failed flaky row"
setup conformance
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory_limit_enforced (a job over its memory limit ended with ExitStatus { reason: Completed, code: Some(137) })\nunit tests and migrations\tx\ttest the_docker_driver_passes_the_conformance_suite ... FAILED\n' >"$S/log-101"
release ops/x
code 0 "the conformance memory case in its real format is run again once (Kimi review)"
# Card TEST-8 (backlog T-283): the DNS control signature of the sandbox report, one rerun only.
DNS_ROW_NEW='FAIL  network: DNS registry.npmjs.org does not resolve inside (an internal network) (EAI_AGAIN; control FAILED on a network that is not internal (EAI_AGAIN; 4 tries); host resolver resolves)'
DNS_ROW_NEW2='FAIL  network: DNS example.com does not resolve inside (an internal network) (EAI_AGAIN; control FAILED on a network that is not internal (EAI_AGAIN; 4 tries); host resolver resolves)'
dns_log() { # ROW...: the job log of CI of main 49791659931 (its format), with the rows given
  local r
  for r in "$@"; do printf 'unit tests and migrations\tUnit and conformance tests\t2026-12-16T12:26:51.5008494Z   %s\n' "$r"; done
  printf 'unit tests and migrations\tUnit and conformance tests\t2026-12-16T12:26:51.8000253Z test the_sandbox_holds ... FAILED\n'
}
setup dnsflaky
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
dns_log "$DNS_ROW_NEW" "$DNS_ROW_NEW2" >"$S/log-101"
release ops/x
code 0 "the DNS rows whose control failed with EAI_AGAIN are run again once (T-283)"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: one rerun for the DNS control" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
has "known flaky check, FAIL  network: DNS registry.npmjs.org" "names the DNS row"
setup dnsold
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
dns_log 'FAIL  network: DNS registry.npmjs.org does not resolve inside (an internal network) (EAI_AGAIN; control FAILED on a network that is not internal (EAI_AGAIN); host resolver resolves)' >"$S/log-101"
release ops/x
code 0 "the DNS row of CI of main 49791659931 (before the control's retries) is run again once"
setup dnstwice
view completed failure >"$S/view-101"
view completed failure >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
dns_log "$DNS_ROW_NEW" >"$S/log-101"
release ops/x
code 1 "the DNS control failing again after its rerun stops the release"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: never a second rerun for the DNS control" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
dns_refused() { # NAME DESCRIPTION ROW: a DNS row that is no flaky check
  setup "$1"
  view completed failure >"$S/view-101"
  jobs "unit tests and migrations" >"$S/jobs-101"
  dns_log "$3" >"$S/log-101"
  release ops/x
  code 1 "$2"
  not_called "gh run rerun" "no rerun: $2"
}
dns_refused dnsinside "a DNS name that resolves inside the sandbox is real, also when its control failed" \
  'FAIL  network: DNS example.com does not resolve inside (an internal network) (resolved 93.184.215.14; control FAILED on a network that is not internal (EAI_AGAIN; 4 tries); host resolver resolves)'
dns_refused dnsctlok "a DNS row whose control resolved is real" \
  'FAIL  network: DNS example.com does not resolve inside (an internal network) (EAI_AGAIN; control resolves on a network that is not internal (93.184.215.14; 1 tries); host resolver resolves)'
dns_refused dnsctlother "a DNS control that failed otherwise (no control network) is real" \
  'FAIL  network: DNS example.com does not resolve inside (an internal network) (EAI_AGAIN; control no control network: docker network: x)'
dns_refused dnsctlnotfound "a DNS control that failed with another error than EAI_AGAIN is real" \
  'FAIL  network: DNS example.com does not resolve inside (an internal network) (EAI_AGAIN; control FAILED on a network that is not internal (ENOTFOUND; 4 tries); host resolver resolves)'
dns_refused dnsmore "a DNS row with more text after it is real" \
  "$DNS_ROW_NEW; and more"
dns_refused dnsnet "another network row next to the DNS row is real" \
  "$DNS_ROW_NEW  FAIL  network: tcp 8080 (10.0.0.2:8080) is not reached (connected; control connected)"
setup dnsnotest
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  %s\nunit tests and migrations\tx\ttest security::a_tenant_cannot_read_another ... FAILED\n' "$DNS_ROW_NEW" >"$S/log-101"
release ops/x
code 1 "a DNS row without the sandbox test that owns it is not run again"
# Card OPS-3: the timing test of T-76 and the Kubernetes conformance flake of T-106/T-128.
setup t76
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tUnit and conformance tests\t2026-12-05T04:49:25.7265016Z test security::one_tenant_cannot_hold_every_connection ... FAILED\nunit tests and migrations\tx\tfailures:\n' >"$S/log-101"
release ops/x
code 0 "the timing test one_tenant_cannot_hold_every_connection (T-76) alone is run again once (card OPS-3)"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: one rerun for T-76" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
has "known flaky check, security::one_tenant_cannot_hold_every_connection (T-76)" "names the T-76 test"
setup t76twice
view completed failure >"$S/view-101"
view completed failure >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\ttest security::one_tenant_cannot_hold_every_connection ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "T-76 failing again after its rerun stops the release"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: never a second rerun for T-76" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
setup t76plus
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\ttest security::one_tenant_cannot_hold_every_connection ... FAILED\nunit tests and migrations\tx\ttest security::a_tenant_cannot_read_another ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "T-76 next to another failed test is not run again"
not_called "gh run rerun" "no rerun when another test failed with T-76"
setup t76row
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\ttest security::one_tenant_cannot_hold_every_connection ... FAILED\nunit tests and migrations\tx\t  FAIL  memory: a memory hog ends as out of memory\n' >"$S/log-101"
release ops/x
code 1 "a memory row without the sandbox test that owns it is not run again, also next to T-76"
setup t76name
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\ttest security::one_tenant_cannot_hold_every_connection_x ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "a test whose name only starts like T-76 is not run again"
setup kubeflaky
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
cat >"$S/log-101" <<'LOG'
unit tests and migrations	x	2026-12-04T10:00:00Z conformance [kubernetes, fake API server]
unit tests and migrations	x	2026-12-04T10:00:00Z   pass  one_instance_starts
unit tests and migrations	x	2026-12-04T10:00:00Z   FAIL  other_tenant_cannot_act (the log never had the line "boot": [])
unit tests and migrations	x	2026-12-04T10:00:01Z test the_kubernetes_driver_passes_the_conformance_suite ... FAILED
unit tests and migrations	x	2026-12-04T10:00:01Z other_tenant_cannot_act: failed: the log never had the line "boot": []
LOG
release ops/x
code 0 "the Kubernetes conformance case whose log never had its boot line (T-106/T-128) is run again once (card OPS-3)"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: one rerun for the Kubernetes flake" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
has "known flaky check, FAIL  other_tenant_cannot_act (T-106)" "names the Kubernetes conformance case"
setup kubeother
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  other_tenant_cannot_act (acme could stop the instance of beta)\nunit tests and migrations\tx\ttest the_kubernetes_driver_passes_the_conformance_suite ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "another failure of other_tenant_cannot_act (an isolation failure) is not run again"
not_called "gh run rerun" "no rerun of a real isolation failure"
setup kubelog
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  other_tenant_cannot_act (the log never had the line "boot": ["secret of beta"])\nunit tests and migrations\tx\ttest the_kubernetes_driver_passes_the_conformance_suite ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "a missing boot line with other lines in the log is not run again (only the empty log is the flake)"
setup kubetwo
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  other_tenant_cannot_act (the log never had the line "boot": [])\nunit tests and migrations\tx\t  FAIL  logs_are_per_tenant (the log is [])\nunit tests and migrations\tx\ttest the_kubernetes_driver_passes_the_conformance_suite ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "the Kubernetes flake next to another failed case is not run again"
setup kubenorow
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\ttest the_kubernetes_driver_passes_the_conformance_suite ... FAILED\nunit tests and migrations\tx\ta call outside ruum-apps\n' >"$S/log-101"
release ops/x
code 1 "the Kubernetes conformance test failing without the flaky row is not run again"
setup kubedocker
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  other_tenant_cannot_act (the log never had the line "boot": [])\nunit tests and migrations\tx\ttest the_docker_driver_passes_the_conformance_suite ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "the Kubernetes flaky row with the Docker conformance test is not run again (rows belong to their test)"
setup kubememory
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  memory_limit_enforced (137)\nunit tests and migrations\tx\ttest the_kubernetes_driver_passes_the_conformance_suite ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "a Docker memory row with the Kubernetes conformance test is not run again"
setup t76kube
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\t  FAIL  other_tenant_cannot_act (the log never had the line "boot": [])\nunit tests and migrations\tx\ttest the_kubernetes_driver_passes_the_conformance_suite ... FAILED\nunit tests and migrations\tx\ttest security::one_tenant_cannot_hold_every_connection ... FAILED\n' >"$S/log-101"
release ops/x
code 0 "T-76 and the Kubernetes flake together (only known flaky checks) are run again once"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: one rerun for both" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
setup nolog
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
cat >"$S/log-101" <<'LOG'
unit tests and migrations	x	  FAIL  memory: a memory hog ends as out of memory
unit tests and migrations	x	test the_sandbox_holds ... FAILED
LOG
printf '#!/usr/bin/env bash\nif [[ "$*" == *--log-failed* ]]; then cat "$FAKE_STATE/log-101"; exit 1; fi\nexec %q "$@"\n' "$TMP/bin/gh" >"$S/gh"
chmod +x "$S/gh"
RC=0; OUT="$(cd "$W" && env -u GH_TOKEN PATH="$S:$TMP/bin:$PATH" FAKE_STATE="$S" RUUM_RELEASE_LOG_DIR="$S/logs" \
  RUUM_RELEASE_POLL=0 RUUM_RELEASE_APPEAR_TIMEOUT=0 RUUM_RELEASE_IMAGES_WAIT=0 bash deploy/staging/release.sh ops/x 2>&1)" || RC=$?
code 1 "a log that could not be read in full is no evidence for a rerun (Kimi review)"
not_called "gh run rerun" "no rerun after a failed log download"
setup gitfail
echo "log" >"$S/git-fail"
release ops/x
code 1 "a failing git log stops the checks (it is not an empty range)"
[[ -z "$(origin_at gitfail ops/x)" ]] && ok "release: nothing is pushed after a failed git log" || bad "release: pushed after a failed git log"
setup infratest
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tx\tCould not resolve host: example.com\nunit tests and migrations\tx\ttest dns::tests::resolves ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "an infrastructure-looking line next to a failed test is not run again"
setup prefix
view completed failure >"$S/view-101"
jobs "unit tests" >"$S/jobs-101"
printf 'unit tests\tx\terror: real failure\nother unit tests\tx\tCould not resolve host: x\n' >"$S/log-101"
release ops/x
code 1 "the lines of another job whose name ends the same do not count (Kimi review)"
setup logfail
mkdir -p "$S/logs" && chmod 555 "$S/logs"
echo "FAIL x" >"$S/checks-out"
release ops/x
chmod 755 "$S/logs"
code 1 "a log file that cannot be written stops the release (Kimi review)"
has "cannot write" "names the log write failure"
not_called "deploy.sh" "nothing after a failed log write"

setup helper
release ops/x
helper="$(grep -oE "credential.helper=![^ ].*; f" "$S/calls" | head -n 1 | sed 's/^credential.helper=//')"
cred="$(printf 'protocol=https\nhost=github.com\n\n' | env -u GH_TOKEN PATH="$TMP/bin:$PATH" FAKE_STATE="$S" "$REAL_GIT" -c credential.helper= -c "credential.helper=$helper" credential fill 2>&1)"
[[ "$cred" == *"username=nemecec"* && "$cred" == *"password=$TOKEN"* ]] &&
  ok "release: the push's credential helper gives git the gh user's token" || bad "release: the credential helper answer: ${cred//$TOKEN/<token>}"
! grep -rqF "$TOKEN" "$S/logs" 2>/dev/null && ok "release: no log file holds the token" || bad "release: a log file holds the token"

setup meta
b='ops/$(touch${IFS}pwned)`touch${IFS}pwned2`'
"$REAL_GIT" -C "$W" branch -q -m ops/x "$b"
cp "$S/list-ci-ops_x" "$S/list-ci-${b//\//_}"
cp "$S/list-images-ops_x" "$S/list-images-${b//\//_}"
release "$b"
code 0 "a branch name with shell characters is released as data"
[[ ! -e "$W/pwned" && ! -e "$W/pwned2" && ! -e "$W/deploy/staging/pwned" ]] && ok "release: nothing in the branch name runs" || bad "release: the branch name ran a command"
[[ "$(origin_at meta "$b")" == "$SHA" ]] && ok "release: the branch with shell characters is pushed by name" || bad "release: the branch was not pushed by name"
setup hostilejob
view completed failure >"$S/view-101"
printf '{"jobs":[{"name":".*","conclusion":"failure"}]}\n' >"$S/jobs-101"
printf 'unit tests\tx\t  FAIL  memory: a memory hog ends as out of memory\nunit tests\tx\ttest the_sandbox_holds ... FAILED\n' >"$S/log-101"
release ops/x
code 1 "a job name with regex characters matches only its own lines"

setup xtrace
RC=0; OUT="$(cd "$W" && env -u GH_TOKEN PATH="$TMP/bin:$PATH" FAKE_STATE="$S" RUUM_RELEASE_LOG_DIR="$S/logs" \
  RUUM_RELEASE_POLL=0 RUUM_RELEASE_APPEAR_TIMEOUT=0 RUUM_RELEASE_IMAGES_WAIT=0 bash -x deploy/staging/release.sh ops/x 2>&1)" || RC=$?
code 0 "a release under bash -x runs"
[[ "$OUT" != *"$TOKEN"* ]] && ok "release: bash -x does not print the token" || bad "release: bash -x printed the token"

setup norun
echo '[]' >"$S/list-ci-ops_x"
release ops/x
code 1 "stops when no ci run of the commit appears"
has "no ci.yml run for $SHA on ops/x" "names the missing run"
setup otherrun
printf '[{"databaseId":9,"headSha":"%s","event":"pull_request","status":"completed","conclusion":"success","createdAt":"2026-12-03T10:00:00Z"}]\n' "$SHA" >"$S/list-ci-ops_x"
release ops/x
code 1 "a pull_request run is not the push run"
setup othersha
printf '[{"databaseId":9,"headSha":"%s","event":"push","status":"completed","conclusion":"success","createdAt":"2026-12-03T10:00:00Z"}]\n' "0000000000000000000000000000000000000000" >"$S/list-ci-main"
release ops/x
code 1 "a run of another commit is not the run of the release"

setup slow
view queued "" >"$S/view-201.1"
view in_progress "" >"$S/view-201.2"
release ops/x
code 0 "waits while a run is queued and in progress"

echo "== release.sh: images"
setup dispatch
echo '[]' >"$S/list-images-main"
printf '[{"databaseId":401,"headSha":"%s","event":"workflow_dispatch","status":"in_progress","conclusion":"","createdAt":"2026-12-03T10:30:00Z"}]\n' "$SHA" >"$S/list-images-main-dispatched"
release ops/x
code 0 "no images run in time: images.yml is dispatched and its run passes"
called "gh workflow run images.yml --repo nemecec/ruum-server --ref main -f sha=$SHA" "dispatches images.yml on main with the full sha"
order "gh workflow run images.yml" "secrets-push.sh" "the platform step waits for the dispatched images run"
setup imagesskipped
printf '[{"databaseId":301,"headSha":"%s","event":"workflow_run","status":"completed","conclusion":"skipped","createdAt":"2026-12-03T10:00:00Z"}]\n' "$SHA" >"$S/list-images-main"
view completed skipped >"$S/view-301"
printf '[{"databaseId":301,"headSha":"%s","event":"workflow_run","status":"completed","conclusion":"skipped","createdAt":"2026-12-03T10:00:00Z"},{"databaseId":401,"headSha":"%s","event":"workflow_dispatch","status":"in_progress","conclusion":"","createdAt":"2026-12-03T10:30:00Z"}]\n' "$SHA" "$SHA" >"$S/list-images-main-dispatched"
release ops/x
code 0 "only a skipped images run (of a failed ci attempt): images.yml is dispatched and its run passes (review 1a)"
called "gh workflow run images.yml --repo nemecec/ruum-server --ref main -f sha=$SHA" "dispatches images.yml when the only run was skipped"
not_called "gh run view 301" "the skipped run is not waited on"
setup imagesnewer
printf '[{"databaseId":302,"headSha":"%s","event":"workflow_run","status":"completed","conclusion":"success","createdAt":"2026-12-03T10:40:00Z"},{"databaseId":301,"headSha":"%s","event":"workflow_run","status":"completed","conclusion":"skipped","createdAt":"2026-12-03T10:00:00Z"}]\n' "$SHA" "$SHA" >"$S/list-images-main"
view completed skipped >"$S/view-301"
view completed success >"$S/view-302"
release ops/x
code 0 "a skipped and a newer successful images run: the successful one counts (review 1b)"
called "gh run view 302" "waits on the successful images run"
not_called "gh workflow run" "no dispatch when a good images run exists"
setup imagesrace
printf '[{"databaseId":301,"headSha":"%s","event":"workflow_run","status":"in_progress","conclusion":"","createdAt":"2026-12-03T10:00:00Z"}]\n' "$SHA" >"$S/list-images-main.1"
printf '[{"databaseId":301,"headSha":"%s","event":"workflow_run","status":"in_progress","conclusion":"","createdAt":"2026-12-03T10:00:00Z"},{"databaseId":302,"headSha":"%s","event":"workflow_run","status":"completed","conclusion":"success","createdAt":"2026-12-03T10:40:00Z"}]\n' "$SHA" "$SHA" >"$S/list-images-main"
view completed skipped >"$S/view-301"
view completed success >"$S/view-302"
RC=0; OUT="$(cd "$W" && env -u GH_TOKEN PATH="$TMP/bin:$PATH" FAKE_STATE="$S" RUUM_RELEASE_LOG_DIR="$S/logs" \
  RUUM_RELEASE_POLL=0 RUUM_RELEASE_APPEAR_TIMEOUT=0 RUUM_RELEASE_IMAGES_WAIT=60 bash deploy/staging/release.sh ops/x 2>&1)" || RC=$?
code 0 "an images run that was running when found and then skipped is dropped, and the next run counts"
called "gh run view 302" "waits on the later images run"
not_called "gh run rerun" "a skipped images run is not run again"
setup imagesfail
view completed failure >"$S/view-301"
jobs "publish ruum-server" >"$S/jobs-301"
printf 'publish ruum-server\tx\tvulnerability found\n' >"$S/log-301"
release ops/x
code 1 "a failed images run stops the release"
not_called "secrets-push.sh" "no platform step without images"

echo "== release.sh: image builds of the branch (card OPS-7)"
setup buildsskipped
builds skipped >"$S/jobs-501"
release ops/x
code 1 "image builds that the images run skipped stop the release"
has "skipped the image builds of ops/x" "names the skipped builds"
has "integ*, rel*, ops* or s3*" "names the branches that build every image"
[[ "$(origin_at buildsskipped main)" != "$SHA" ]] && ok "release: main does not move without image builds" || bad "release: main moved without image builds"
setup buildsfail
builds success failure >"$S/jobs-501"
release ops/x
code 1 "a failed image build stops the release"
has "image builds of ops/x did not pass in run 501" "names the failed build"
has "build image2 (no push)" "names the failed image"
[[ "$(origin_at buildsfail main)" != "$SHA" ]] && ok "release: main does not move after a failed image build" || bad "release: main moved after a failed image build"
setup buildsmixed
builds success skipped cancelled >"$S/jobs-501"
release ops/x
code 1 "a cancelled image build next to a skipped one stops the release as a failure"
has "did not pass in run 501" "a cancelled build is not taken for a skipped run"
setup buildsnone
printf '{"jobs":[{"name":"scope of the image builds","conclusion":"success"}]}\n' >"$S/jobs-501"
release ops/x
code 1 "an images run without image build jobs stops the release"
has "has no image build job" "names the missing build jobs"
setup buildsnorun
echo '[]' >"$S/list-images-ops_x"
release ops/x
code 1 "no images run of the branch's push stops the release"
has "no images.yml run for $SHA on ops/x" "names the missing images run"
not_called "push origin $SHA:refs/heads/main" "main is not pushed without the branch's images run"
setup buildsred
view completed failure >"$S/view-501"
jobs "build ruum-server (no push)" >"$S/jobs-501"
printf 'build ruum-server (no push)\tx\terror: couldn\x27t read gallery/x.yaml\n' >"$S/log-501"
release ops/x
code 1 "a failed images run of the branch stops the release before main"
not_called "push origin $SHA:refs/heads/main" "main is not pushed after a failed images run of the branch"
setup buildsinfra
view completed failure >"$S/view-501"
view completed success >"$S/view-501-rerun"
jobs "build ruum-server (no push)" >"$S/jobs-501.1"
builds success success >"$S/jobs-501"
printf 'build ruum-server (no push)\tx\tERROR: failed to fetch: 502 Bad Gateway\n' >"$S/log-501"
release ops/x
code 0 "an image build that failed on the infrastructure is run again once"
called "gh run rerun 501" "reruns the failed image build"

echo "== release.sh: staging"
setup net
echo "error: Unable to connect to the server: dial tcp 10.0.0.1:6443: i/o timeout" >"$S/platform-fail.1"
echo "read tcp: connection reset by peer" >"$S/platform-fail.2"
release ops/x
code 0 "the platform step is repeated after network errors (twice) and the release goes on"
[[ "$(grep -c '^secrets-push.sh' "$S/calls")" == 3 ]] && ok "release: three platform attempts" || bad "release: platform attempts: $(grep -c '^secrets-push.sh' "$S/calls")"
setup net3
for n in 1 2 3; do echo "Unable to connect to the server" >"$S/platform-fail.$n"; done
release ops/x
code 1 "a third network error stops the release"
[[ "$(grep -c '^secrets-push.sh' "$S/calls")" == 3 ]] && ok "release: no fourth platform attempt" || bad "release: platform attempts: $(grep -c '^secrets-push.sh' "$S/calls")"
not_called "deploy.sh" "no deploy after a failed platform step"
setup edgebefore
echo 1 >"$S/edge-rc.1"
echo "FAIL stg-2: connections to the edge from 10.20.1.9, not only from 10.20.1.5" >"$S/edge-out.1"
release ops/x
code 1 "another address at the edge stops the release before the platform step (card CTRLSAFE)"
has "Nothing changed on staging" "says that nothing changed"
has "FAIL stg-2: connections to the edge from 10.20.1.9" "names the address that it found"
not_called "secrets-push.sh" "no platform step after a failed look at the edge"
[[ "$(grep -c edge-source-check "$S/calls")" == 1 ]] && ok "release: a check result of the edge is not repeated" || bad "release: the look at the edge was repeated"
setup edgeafter
echo 1 >"$S/edge-rc.2"
echo "FAIL stg-1: no answered connection from 10.20.1.5 in the last minutes (HTTPS, NodePort 30443; )" >"$S/edge-out.2"
release ops/x
code 1 "an edge that nobody reaches after the platform step stops the release"
has "the way back" "names the way back"
not_called "deploy.sh" "no deploy after a failed look at the edge"
setup edgenotread
echo 2 >"$S/edge-rc.1"
echo 2 >"$S/edge-rc.3"
release ops/x
code 0 "a look at the edge that could not read a node is repeated"
[[ "$(grep -c edge-source-check "$S/calls")" == 4 ]] && ok "release: one more look each" || bad "release: looks at the edge: $(grep -c edge-source-check "$S/calls")"
setup edgetool
echo 1 >"$S/edge-rc.2"
echo "error: the admin tunnel did not come up" >"$S/edge-out.2"
release ops/x
code 0 "a failure of tool.sh itself after the platform step is no check result, and is repeated"
[[ "$(grep -c edge-source-check "$S/calls")" == 3 ]] && ok "release: one more look after it" || bad "release: looks at the edge: $(grep -c edge-source-check "$S/calls")"
has "could not run (exit 1, not a check result)" "says that the look could not run"
setup edgemixed
echo 2 >"$S/edge-rc.1"
echo "FAIL stg-1: connections to the edge from 10.20.1.9, not only from 10.20.1.5" >"$S/edge-out.1"
release ops/x
code 1 "a finding on one node stops the release, also when another node could not be read"
[[ "$(grep -c edge-source-check "$S/calls")" == 1 ]] && ok "release: and is not repeated" || bad "release: the look at the edge was repeated"
setup edgenever
for n in 1 2 3; do echo 2 >"$S/edge-rc.$n"; done
release ops/x
code 1 "three looks without an answer stop the release"
has "could not run in three tries" "says that this is no check result"
not_called "secrets-push.sh" "no platform step when the edge could not be read"
setup edgewait
EDGE_WAIT_VALUE=3m release ops/x
code 1 "a wait that is no number stops the release at its start"
has "RUUM_RELEASE_EDGE_WAIT must be a whole number" "names the setting"
not_called "secrets-push.sh" "no platform step with a wrong setting"
setup platformfail
echo "secrets-push: STG_RUUM_LOCAL_KEK is missing" >"$S/platform-fail.1"
release ops/x
code 1 "a platform failure that is no network error is not repeated"
[[ "$(grep -c '^secrets-push.sh' "$S/calls")" == 1 ]] && ok "release: one platform attempt" || bad "release: platform attempts: $(grep -c '^secrets-push.sh' "$S/calls")"
setup deployfail
echo 1 >"$S/deploy-rc"
release ops/x
code 1 "a failed deploy stops the release"
not_called "status.sh" "no checks after a failed deploy"
setup checksfail
printf 'smoke: ...\nFAIL https://staging.ruum.space/healthz: 502\nsmoke: FAILED\n' >"$S/checks-out"
release ops/x
code 1 "a FAIL line of status.sh --checks stops the release (status.sh itself exits 0)"
has "FAIL https://staging.ruum.space/healthz: 502" "shows the failed check"
not_called "rbac-check.sh live" "no rbac check after failed checks"
setup checkscrash
printf 'smoke-apps: all checks passed\nerror-log-check: no message templates (crates/ not found)\n' >"$S/checks-out"
release ops/x
code 1 "status.sh --checks without FAIL lines but without the smoke summary stops the release (review 2)"
has "no line matching ^smoke: all checks passed" "names the missing success line"
not_called "rbac-check.sh live" "no rbac check after a crashed check"
setup checksnoerrlog
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\nerror-log-check: RUUM_STAGING_ERRORS_MAX must be a number\n' >"$S/checks-out"
release ops/x
code 1 "an error log check that stopped with exit 2 (no PASS line) stops the release (review 2)"
has "PASS: [0-9]+ ERROR lines" "names the missing error log PASS line"
setup checksnortapi
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nPASS one issuer\n' >"$S/checks-out"
release ops/x
code 1 "a runtime API check that did not finish (no success line) stops the release (card RT-DEPLOY)"
has "no line matching ^runtime-api-check: all checks passed" "names the missing runtime API success line"
not_called "rbac-check.sh live" "no rbac check after an unfinished runtime API check"
setup rtapifail
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nFAIL the copied token from another pod answered status 200, want status 401\nruntime-api-check: FAILED\n' >"$S/checks-out"
release ops/x
code 1 "a failed runtime API probe stops the release (card RT-DEPLOY: fail closed)"
has "FAIL the copied token from another pod" "shows the failed runtime API probe"
setup rtapiblocked
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nBLOCKED the binding path\nruntime-api-check: all checks passed (binding path BLOCKED)\negress-check: all checks passed\njobs-check: all checks passed\nreport replicas: all checks passed\nreport edge: all checks passed\n' >"$S/checks-out"
release ops/x
code 0 "a runtime API check with the binding path BLOCKED (before the person's step) lets the release go on"
has "the runtime API's binding path was not tested" "warns that the binding path was not tested"
no_visitor="WARNING: BLOCKED the settings of the visitor check"
[[ "$OUT" != *"$no_visitor"* ]] && ok "release: no warning about the visitor check without its BLOCKED line" || bad "release: a warning about the visitor check without its BLOCKED line"
setup visitorblocked
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nBLOCKED the settings of the visitor check are not proven: another release started the sandbox x\nruntime-api-check: all checks passed\negress-check: all checks passed\njobs-check: all checks passed\nreport replicas: all checks passed\nreport edge: all checks passed\n' >"$S/checks-out"
release ops/x
code 0 "a sandbox of another release without the visitor settings lets the release go on"
has "$no_visitor are not proven" "warns that the visitor settings are not proven"
# Card EGRESS-1: the internet of apps stays on only with its check.
eg_base='smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nruntime-api-check: all checks passed\njobs-check: all checks passed\nreport replicas: all checks passed\nreport edge: all checks passed\n'
setup egressmissing
printf "$eg_base" >"$S/checks-out"
release ops/x
code 1 "an internet check that did not finish (no success line) stops the release (card EGRESS-1)"
has "no line matching ^egress-check: " "names the missing internet check line"
setup egressfail
printf "${eg_base}FAIL egress: the app's address alone opens nothing: got '200 -', want '407 credential'\negress-check: FAILED\n" >"$S/checks-out"
release ops/x
code 1 "a failed internet check stops the release"
has "FAIL egress: the app's address alone" "shows the failed internet probe"
setup egressskipped
printf "${eg_base}SKIP egress: NOT TESTED: the internet is on\negress-check: all checks passed (app path SKIPPED)\n" >"$S/checks-out"
release ops/x
code 0 "an internet check without the test app (it can be built only after this release) lets the release go on"
has "WARNING: THE INTERNET OF APPS IS ON, BUT egress.allow OF A REAL APP IS NOT TESTED" "says loudly that the app path is not tested"
setup egressodd
printf "${eg_base}egress-check: all checks passed (build SKIPPED)\n" >"$S/checks-out"
release ops/x
code 1 "an internet check that skipped anything else stops the release"
has "no line matching ^egress-check: " "names the line of the complete internet check"
setup egressoff
printf "${eg_base}egress-check: the internet of apps and builds is off\n" >"$S/checks-out"
release ops/x
code 0 "a release with the internet turned off goes on"
has "apps and builds have no internet" "warns that the internet is off"
# Card JOBS-1 (backlog O-83, T-468): the check of the scheduled jobs must finish; without its test
# app, with jobs off or with a note the release goes on and says so.
jobs_base='smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nruntime-api-check: all checks passed\negress-check: all checks passed\nreport replicas: all checks passed\nreport edge: all checks passed\n'
setup jobsmissing
printf "$jobs_base" >"$S/checks-out"
release ops/x
code 1 "a check of the scheduled jobs that did not finish (no last line) stops the release (card JOBS-1)"
has "no line matching ^jobs-check: " "names the missing line of the scheduled jobs"
setup jobsfail
printf "${jobs_base}FAIL jobs: the due time 1 of the job started 2 runs, want 1\njobs-check: FAILED\n" >"$S/checks-out"
release ops/x
code 1 "a due job that started twice stops the release"
has "started 2 runs, want 1" "shows the failed check of the scheduled jobs"
setup jobsskip
printf "${jobs_base}SKIP jobs: no RUUM_JOBS_HOST\njobs-check: all checks passed (job app SKIPPED)\n" >"$S/checks-out"
release ops/x
code 0 "a release without the test app of the scheduled jobs goes on"
has "WARNING: that a due job starts once was not tested on staging" "warns that the test app is missing"
setup jobsoff
printf "${jobs_base}NOTE jobs: scheduled jobs are off, and 2 live app(s) have jobs that nobody runs\njobs-check: scheduled jobs are off\n" >"$S/checks-out"
release ops/x
code 0 "a release with the scheduled jobs turned off goes on"
has "WARNING: scheduled jobs are off" "warns that the scheduled jobs are off"
has "WARNING: NOTE jobs: scheduled jobs are off, and 2 live app(s)" "says how many apps have jobs that nobody runs"
# Kimi review of REPORT-5: the report replicas check must finish (its success line, or its SKIP
# without a report host); a crashed check prints neither.
setup replicasmissing
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nruntime-api-check: all checks passed\negress-check: all checks passed\njobs-check: all checks passed\nPASS 2 ready ruum-gateway pods\n' >"$S/checks-out"
release ops/x
code 1 "a report replicas check that did not finish (no success line) stops the release (backlog T-326)"
has "no line matching ^report replicas: all checks passed" "names the missing report replicas line"
# Kimi review of REPORT-6: a report check that SKIPs (the host is missing) proves nothing.
report_base='smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nruntime-api-check: all checks passed\negress-check: all checks passed\njobs-check: all checks passed\n'
nohost='no RUUM_REPORT_HOST (STG_SMOKE_REPORT_HOST), the host of a public live app'
for k in replicas edge; do
  setup "${k}skip"
  other=edge; [[ $k == edge ]] && other=replicas
  printf "${report_base}report $other: all checks passed\nSKIP report $k: $nohost\n" >"$S/checks-out"
  release ops/x
  code 1 "a report $k check that SKIPs without a report host stops the release"
  has "a release needs STG_SMOKE_REPORT_HOST" "names the missing setting ($k)"
  has "SKIP report $k: no RUUM_REPORT_HOST" "shows the skipped check ($k)"
done
# Card REPORT-6 (backlog T-348): the report edge check must pass and finish.
edge_base='smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nruntime-api-check: all checks passed\negress-check: all checks passed\njobs-check: all checks passed\nreport replicas: all checks passed\n'
setup edgemissing
printf "$edge_base" >"$S/checks-out"
release ops/x
code 1 "a report edge check that did not finish (no success line) stops the release (backlog T-348)"
has "no line matching ^report edge: all checks passed" "names the missing report edge line"
setup edgewarning
printf "${edge_base}FAIL report edge: gw-a logged 1 times that a report request came without a usable X-Forwarded-For\nreport edge: FAILED\n" >"$S/checks-out"
release ops/x
code 1 "the gateway's warning of a report request without a usable X-Forwarded-For stops the release"
has "FAIL report edge: gw-a logged 1 times" "shows the report edge failure"
setup edgenote
printf "${edge_base}NOTE report edge: the log of gw-a is rotated\nNOTE report edge: gw-b restarted 2 times\nreport edge: all checks passed\n" >"$S/checks-out"
release ops/x
code 0 "a gateway log that is not complete does not stop the release"
has "WARNING: NOTE report edge: the log of gw-a is rotated" "warns of the incomplete log"
has "WARNING: NOTE report edge: gw-b restarted 2 times" "warns of the second incomplete log"
setup edgeunread
printf "${edge_base}ERROR report edge: could not read the log of gw-a: i/o timeout (a cluster read, not a check result)\nreport edge: INCOMPLETE\n" >"$S/checks-out"
release ops/x
code 1 "a report edge check that could not read a log stops the release"
has "could not read the cluster" "says that it is a cluster read, not a check result"
setup rtapiskip
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nruntime-api-check: all checks passed (binding BLOCKED)\n' >"$S/checks-out"
release ops/x
code 1 "a runtime API success line of another shape stops the release"
setup errlog
printf '  ruum-server: FAIL the pods could not be listed\n' >"$S/checks-out"
release ops/x
code 1 "a FAIL of the error log check stops the release"
setup netpolfail
echo 1 >"$S/netpol-rc"
release ops/x
code 1 "a failed netpol probe stops the release"
not_called "status.sh --checks" "no other check after a failed netpol probe"
not_called "rbac-check.sh live" "no rbac check after a failed netpol probe"
has "status.sh --netpol failed (exit 1)" "a failed netpol probe (a wrong answer) says it failed"
setup rbacfail
echo 1 >"$S/rbac-rc"
release ops/x
code 1 "a failed live rbac check stops the release"
has 'release FAILED at "9. checks of staging"' "names the failed step"

echo "== release.sh: refused pushes and the netpol probe's infrastructure error (card REL-2)"
# diverge NAME: origin gets branch NAME at another commit off main (a rebase rewrote the branch).
diverge() {
  "$REAL_GIT" -C "$W" checkout -q -b other main
  echo other >"$W/other.txt"
  "$REAL_GIT" -C "$W" add other.txt
  "$REAL_GIT" -C "$W" commit -q -m "the old history"
  "$REAL_GIT" -C "$W" push -q origin "other:refs/heads/$1" 2>/dev/null
  "$REAL_GIT" -C "$W" checkout -q "$2"
  "$REAL_GIT" -C "$W" branch -q -D other
}
setup rewritten
old="$(diverge ops/x ops/x; origin_at rewritten ops/x)"
release ops/x "$SHA"
code 1 "a push refused because the branch exists with other history stops the release"
has "the branch exists on origin with other history" "says the branch exists with other history"
has "use a new name such as ops/x-r1" "names a new branch name (-r1)"
has "branch -m ops/x ops/x-r1" "prints the exact command to rename the branch (card OPS-3)"
has "deploy/staging/release.sh ops/x-r1 $SHA" "prints the exact command to release again (card OPS-3)"
[[ "$OUT" != *"[rejected]"* && "$OUT" != *"failed to push some refs"* ]] && ok "release: git's raw rejection is not printed (card OPS-3)" || bad "release: git's raw rejection is printed"
[[ "$(origin_at rewritten ops/x)" == "$old" ]] && ok "release: origin's branch is left as it was (no force push)" || bad "release: origin's branch moved"
not_called "--workflow ci.yml" "no ci is read after a refused push"
setup rewritten2
"$REAL_GIT" -C "$W" branch -q -m ops/x ops/x-r1
diverge ops/x-r1 ops/x-r1
release ops/x-r1 "$SHA"
code 1 "a refused push of a -r1 branch stops the release"
has "use a new name such as ops/x-r2" "names the next -rN name"
setup rewrittentaken
"$REAL_GIT" -C "$W" push -q origin "main:refs/heads/ops/x-r1" 2>/dev/null
"$REAL_GIT" -C "$W" push -q origin "main:refs/heads/ops/x-r2" 2>/dev/null
diverge ops/x ops/x
release ops/x "$SHA"
code 1 "a refused push when -r1 and -r2 exist on origin stops the release"
has "use a new name such as ops/x-r3" "names the first -rN name that origin does not have (card OPS-3)"
setup pushfail
echo push >"$S/git-fail"
release ops/x "$SHA"
code 1 "another push failure stops the release"
has "git push of ops/x failed" "says the push failed"
has "fake git: failure" "shows git's own message for another push failure"
[[ "$OUT" != *"other history"* ]] && ok "release: a push failure without a rewritten branch does not claim other history" || bad "release: claims other history for a plain push failure"
setup netpolinfra
echo 2 >"$S/netpol-rc"
release ops/x
code 1 "a netpol probe without every answer (exit 2) stops the release"
has "an infrastructure error, the admin tunnel or the API, not a policy failure" "names the netpol probe's exit 2 as an infrastructure error"
not_called "rbac-check.sh live" "no rbac check after an incomplete netpol probe"
has "the other checks of this step did not run: run deploy/staging/status.sh --checks" "says that the other checks are still to do"
setup netpolunrun
echo 3 >"$S/netpol-rc"
release ops/x
code 1 "a netpol probe with a check that could not run (exit 3) stops the release (card OPS-13)"
has "could not run every check (exit 3: for example no room on a node for a probe pod" "names the netpol probe's exit 3 as a check that did not look"
has "no path got a wrong answer" "says that no path got a wrong answer"
has "the other checks of this step did not run: run deploy/staging/status.sh --checks" "says that the other checks are still to do after exit 3"
[[ "$OUT" != *"status.sh --netpol failed (exit"* ]] && ok "release: exit 3 is not told as a wrong answer" || bad "release: exit 3 is told as a wrong answer"
not_called "status.sh --checks" "no other check after a netpol probe that could not run"
not_called "rbac-check.sh live" "no rbac check after a netpol probe that could not run"

echo "== release.sh: a failed read of a run's state (card OPS-4)"
setup viewonce
echo 1 >"$S/view-201-fails"
release ops/x "$SHA"
code 0 "one failed gh run view of main's ci does not stop the release"
has "gh run view 201 failed or gave an unreadable answer (try 1 of 5); again in 0 s" "says the read is tried again"
[[ "$(grep -c '^gh run view 201 ' "$S/calls")" == 2 ]] && ok "release: the failed read is tried once more, then the run passes" ||
  bad "release: reads of run 201: $(grep -c '^gh run view 201 ' "$S/calls")"
[[ "$(origin_at viewonce main)" == "$SHA" ]] && ok "release: main is released after the retried read" || bad "release: main not released after a retried read"
setup viewgarbage
printf 'upstream connect error\n' >"$S/view-101.1"
release ops/x "$SHA"
code 0 "one unreadable answer of gh run view is read again"
has "gh run view 101 failed or gave an unreadable answer (try 1 of 5)" "says the unreadable answer is read again"
setup viewfour
echo 4 >"$S/view-101-fails"
release ops/x "$SHA"
code 0 "four failed reads in a row still end in the fifth try"
has "(try 4 of 5)" "the fourth failure is the last retry"
setup viewfive
echo 5 >"$S/view-101-fails"
release ops/x "$SHA"
code 1 "five failed reads in a row stop the release"
has "gh run view 101 failed or gave an unreadable answer 5 times" "names the run and the number of tries"
[[ "$(grep -c '^gh run view 101 ' "$S/calls")" == 5 ]] && ok "release: no more than 5 reads of the run" ||
  bad "release: reads of run 101: $(grep -c '^gh run view 101 ' "$S/calls")"
not_called "push origin $SHA:refs/heads/main" "main does not move when the branch's ci cannot be read"

echo "== release.sh: short network drops of gh api user and gh run list (card OPS-8)"
setup userblip
echo 2 >"$S/user-fails"
release ops/x "$SHA"
code 0 "two failed gh api user calls do not stop the release"
has "gh api user failed (try 1 of 5): error connecting to api.github.com; again in 0 s" "says the token check is tried again, with gh's error"
[[ "$(grep -c '^gh api user' "$S/calls")" == 3 ]] && ok "release: gh api user ran three times" || bad "release: gh api user calls: $(grep -c '^gh api user' "$S/calls")"
setup userdown
echo 5 >"$S/user-fails"
release ops/x "$SHA"
code 1 "five failed gh api user calls stop the release"
has "gh api user failed: is the token valid?" "the old message after the last try"
[[ "$(grep -c '^gh api user' "$S/calls")" == 5 ]] && ok "release: no more than 5 gh api user calls" || bad "release: gh api user calls: $(grep -c '^gh api user' "$S/calls")"
not_called "push" "nothing is pushed without the token check"
setup user401
touch "$S/user-401"
release ops/x "$SHA"
code 1 "a refused token stops the release at once"
has "GitHub refused the token: HTTP 401: Bad credentials" "names the refused token"
[[ "$(grep -c '^gh api user' "$S/calls")" == 1 ]] && ok "release: a refused token is not tried again" || bad "release: gh api user calls: $(grep -c '^gh api user' "$S/calls")"
[[ "$OUT" != *"$TOKEN"* ]] && ok "release: the token is not printed" || bad "release: the token was printed"
setup listblip
echo 3 >"$S/list-fails"
release ops/x "$SHA"
code 0 "three failed gh run list calls do not stop the release"
has "gh run list for ci.yml on ops/x failed (try 1 of 5): Get" "says the run list is read again, with gh's error"
[[ "$(origin_at listblip main)" == "$SHA" ]] && ok "release: main is released after the retried run list" || bad "release: main not released after a retried run list"
setup listdown
echo 5 >"$S/list-fails"
release ops/x "$SHA"
code 1 "five failed gh run list calls stop the release"
has "gh run list failed for ci.yml on ops/x (5 tries)" "names the workflow, the branch and the tries"
not_called "push origin $SHA:refs/heads/main" "main does not move when the runs cannot be listed"
setup checksunread
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nERROR could not read the runtime API'"'"'s log: x (a cluster read, not a check result)\nruntime-api-check: INCOMPLETE (a cluster read failed, not a check result: run it again)\n' >"$S/checks-out"
release ops/x "$SHA"
code 1 "a check that could not read the cluster stops the release"
has "status.sh --checks could not read the cluster (a flaky admin tunnel or API, not a check result)" "names it as a read error, not a check result"
setup checkstunnel
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\nerror: the admin tunnel over 10.0.0.1 does not reach every node API, so nothing ran (a cluster read, not a check result); run deploy/staging/ops/tunnel-setup.sh after a node or key change\nruntime-api-check: all checks passed\n' >"$S/checks-out"
release ops/x "$SHA"
code 1 "a check without its tunnel stops the release"
has "status.sh --checks could not read the cluster (a flaky admin tunnel or API, not a check result)" "says that the check did not run, not that it failed"
setup checksnoplace
printf 'smoke: all checks passed\nBLOCKED node22: caller.x did not start: its space runs as many apps as it may (no place for a test app, not a check result)\r\nsmoke-apps: INCOMPLETE (a test app got no place in its space)\n' >"$S/checks-out"
release ops/x "$SHA"
code 1 "a test app without a place in its space stops the release (card OPS-12)"
has "a test app got no place in its space (not a check result): let other apps of the space sleep" "says what to do, and that it is not a check result"
has "BLOCKED node22: caller.x did not start" "names the app"
not_called "rbac-check.sh live" "no rbac check after checks that could not look"
setup checksasked
printf 'smoke: all checks passed\nsmoke-apps: all checks passed\n  PASS: 0 ERROR lines since the last deploy (threshold 10)\nNOTE app call: https://caller.x/rtdeploy was asked 2 times in 15 s before it gave an answer to check; its first answer: HTTP 502 without the expected content\nruntime-api-check: all checks passed\negress-check: all checks passed\njobs-check: all checks passed\nreport replicas: all checks passed\nreport edge: all checks passed\n' >"$S/checks-out"
release ops/x "$SHA"
code 0 "an app that answered at the second call is no failure"
has "WARNING: NOTE app call: https://caller.x/rtdeploy was asked 2 times in 15 s" "the release says that an app was asked twice (card OPS-12)"
setup platformunread
printf 'ERROR could not read the log of the supervisor check pod, which ended Failed: kubectl answered nothing (a cluster read, not a check result)\n' >"$S/platform-fail.1"
release ops/x "$SHA"
code 0 "a platform step whose gVisor check could not read the cluster is repeated"
has "the platform step failed with a network error (exit 1); again (2 of 3)" "says the platform step is repeated"
setup platformfailunread
printf 'FAIL the supervisor check pod: fd 1 is open in the sandbox\nERROR could not read the exit code of the runsc pod: Unable to connect to the server: net/http: TLS handshake timeout (a cluster read, not a check result)\ngvisor check (from the release): FAILED\n' >"$S/platform-fail.1"
release ops/x "$SHA"
code 1 "a gVisor FAIL next to a read error stops the release (a check result is final)"
[[ "$(grep -c '^secrets-push.sh' "$S/calls")" == 1 ]] && ok "release: one platform attempt after a FAIL" || bad "release: platform attempts after a FAIL: $(grep -c '^secrets-push.sh' "$S/calls")"
has "FAIL the supervisor check pod: fd 1 is open in the sandbox" "names the FAIL line"
has "failed with a check result" "says it is a check result, not a network error"
not_called "deploy.sh" "no deploy after a gVisor FAIL"
setup platformfailonly
printf 'gvisor check (from the release): FAILED\nread tcp: connection reset by peer\n' >"$S/platform-fail.1"
release ops/x "$SHA"
code 1 "a FAILED summary next to a network error is not repeated"
[[ "$(grep -c '^secrets-push.sh' "$S/calls")" == 1 ]] && ok "release: one platform attempt after a FAILED summary" || bad "release: platform attempts after a FAILED summary: $(grep -c '^secrets-push.sh' "$S/calls")"

echo "== release.sh: PoolTimedOut at test pool setup (T-220) and the Sigstore outage (card OPS-6)"
FIX="$HERE/fixtures/release"
U=$'unit tests and migrations\tUnit and conformance tests\t2026-12-11T07:36:54.5Z '
# t220log TEST PANIC_AT MESSAGE: a unit job log with one failed test and its failure block.
t220log() {
  printf '%stest %s ... FAILED\n%sfailures:\n%s\n%s---- %s stdout ----\n%s\n%sthread '"'"'%s'"'"' (20124) panicked at %s:\n%s%s\n%s\n%sfailures:\n%s    %s\n%stest result: FAILED. 1 passed; 1 failed\n%s##[error]Process completed with exit code 101.\n' \
    "$U" "$1" "$U" "$U" "$U" "$1" "$U" "$U" "$1" "$2" "$U" "$3" "$U" "$U" "$U" "$1" "$U" "$U"
}
SQLX_AT=/home/runner/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/sqlx-core-0.9.0/src/testing/mod.rs:199:14
setup t220
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
cp "$FIX/t220-run27.txt" "$S/log-101"
release ops/x
code 0 "the run 27 log (PoolTimedOut at sqlx's setup and at the fixtures' first query) is run again once"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: one rerun for T-220" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
has "tenants::tests::postgres_impl::guests_follow_the_policy (T-220)" "names the first T-220 test"
has "tenants::tests::postgres_impl::content_roles_keep_the_invariant (T-220)" "names the second T-220 test"
setup t220pool
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
t220log apps::sandboxes::tests::postgres_impl::a "$SQLX_AT" 'failed to connect test pool: PoolTimedOut' >"$S/log-101"
release ops/x
code 0 "'failed to connect test pool: PoolTimedOut' at sqlx's setup is run again once"
setup t220twice
view completed failure >"$S/view-101"
view completed failure >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
cp "$FIX/t220-run27.txt" "$S/log-101"
release ops/x
code 1 "T-220 failing again after its rerun stops the release"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: never a second rerun for T-220" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
setup t220elsewhere
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
t220log apps::store::tests::postgres_impl::a crates/ruum-core/src/apps/store/conformance.rs:4210:10 'called `Result::unwrap()` on an `Err` value: Database(PoolTimedOut)' >"$S/log-101"
release ops/x
code 1 "a PoolTimedOut in a test's own code (not the setup) is no flake"
not_called "gh run rerun" "no rerun of a PoolTimedOut outside the setup"
setup t220othermsg
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
t220log tenants::tests::postgres_impl::a crates/ruum-core/src/identity/tests.rs:319:56 'assertion failed: u.email_verified' >"$S/log-101"
release ops/x
code 1 "another panic at the fixtures is no flake"
not_called "gh run rerun" "no rerun of a real assertion at the fixtures"
setup t220plus
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
{ cat "$FIX/t220-run27.txt"; t220log nodes::tests::rename_keeps_tenant src/nodes/tests.rs:10:5 'assertion failed: ok'; } >"$S/log-101"
release ops/x
code 1 "T-220 next to a real failed test is not run again"
not_called "gh run rerun" "no rerun when a real test failed with T-220"
setup t220twopanics
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf '%stest tenants::tests::postgres_impl::a ... FAILED\n%s---- tenants::tests::postgres_impl::a stdout ----\n%sthread '"'"'tenants::tests::postgres_impl::a'"'"' (1) panicked at %s:\n%sfailed to connect test pool: PoolTimedOut\n%sthread '"'"'tokio-runtime-worker'"'"' (2) panicked at crates/ruum-core/src/tenants/postgres.rs:5:5:\n%sindex out of bounds\n%sfailures:\n' \
  "$U" "$U" "$U" "$SQLX_AT" "$U" "$U" "$U" "$U" >"$S/log-101"
release ops/x
code 1 "a T-220 panic and another panic in the same test block is no flake"
not_called "gh run rerun" "no rerun when the block has another panic"
setup t220noblock
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf '%stest tenants::tests::postgres_impl::a ... FAILED\n%sfailures:\n%s    tenants::tests::postgres_impl::a\n' "$U" "$U" "$U" >"$S/log-101"
release ops/x
code 1 "a failed test without its failure block is no evidence for a T-220 rerun"
not_called "gh run rerun" "no rerun without the block"
setup t220nomsg
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf '%stest tenants::tests::postgres_impl::a ... FAILED\n%s---- tenants::tests::postgres_impl::a stdout ----\n%sthread '"'"'x'"'"' (1) panicked at %s:\n' "$U" "$U" "$U" "$SQLX_AT" >"$S/log-101"
release ops/x
code 1 "a setup panic whose message line is missing is no flake"
not_called "gh run rerun" "no rerun without the panic message"
# review-ops6 3: only the fixtures' own two messages count at identity/tests.rs, never an unwrap
# in a test body of that file (a leaked connection in the identity store under test).
setup t220body
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
t220log identity::tests::postgres_impl::sessions_start_find_and_end crates/ruum-core/src/identity/tests.rs:463:52 'called `Result::unwrap()` on an `Err` value: Database(PoolTimedOut)' >"$S/log-101"
release ops/x
code 1 "an unwrap PoolTimedOut in an identity test body is no flake"
not_called "gh run rerun" "no rerun of a PoolTimedOut in an identity test body"
setup t220oldmsg
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
t220log tenants::tests::postgres_impl::a crates/ruum-core/src/identity/tests.rs:319:56 'called `Result::unwrap()` on an `Err` value: Database(PoolTimedOut)' >"$S/log-101"
release ops/x
code 1 "the fixtures' old plain unwrap message is not accepted any more"
not_called "gh run rerun" "no rerun of the old unwrap message"
setup t220fixturepool
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
t220log tenants::tests::postgres_impl::a crates/ruum-core/src/identity/tests.rs:288:10 'failed to connect test pool: PoolTimedOut' >"$S/log-101"
release ops/x
code 0 "the fixtures' test pool PoolTimedOut is run again once"
# review-ops6 2: at most POOL_SETUP_MAX (3) T-220 tests in a job; more is a stall, not a flake.
# t220tests N: a unit job log with N failed tests, each with sqlx's setup PoolTimedOut.
t220tests() {
  local i
  for ((i = 1; i <= $1; i++)); do printf '%stest tenants::tests::postgres_impl::t%s ... FAILED\n' "$U" "$i"; done
  printf '%sfailures:\n' "$U"
  for ((i = 1; i <= $1; i++)); do
    printf '%s---- tenants::tests::postgres_impl::t%s stdout ----\n%sthread '"'"'t%s'"'"' (1) panicked at %s:\n%sfailed to connect to setup test database: PoolTimedOut\n' \
      "$U" "$i" "$U" "$i" "$SQLX_AT" "$U"
  done
  printf '%sfailures:\n%stest result: FAILED. 1 passed; %s failed\n' "$U" "$U" "$1"
}
setup t220three
view completed failure >"$S/view-101"
view completed success >"$S/view-101-rerun"
jobs "unit tests and migrations" >"$S/jobs-101"
t220tests 3 >"$S/log-101"
release ops/x
code 0 "three T-220 tests in a job are run again once"
setup t220four
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
t220tests 4 >"$S/log-101"
release ops/x
code 1 "four T-220 tests in a job are a stall, not a flake"
not_called "gh run rerun" "no rerun of four T-220 tests"
has "4 tests failed with PoolTimedOut at the test pool setup, more than 3" "says why four T-220 tests get no rerun"
setup t220stall
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
cp "$FIX/t220-stall-ops6.txt" "$S/log-101"
release ops/x
code 1 "the CI log of 30 setup PoolTimedOut failures (OPS-6's first CI run) is no flake"
not_called "gh run rerun" "no rerun of the 30-test stall"
has "30 tests failed with PoolTimedOut at the test pool setup" "says why the 30-test stall gets no rerun"

# images.yml: the transparency log's 500 at actions/attest-build-provenance (run 27, twice).
setup sigstore
view completed failure >"$S/view-301"
printf '{"jobs":[{"name":"publish ruum-egress","conclusion":"failure"},{"name":"publish ruum-deploy-controller","conclusion":"failure"},{"name":"publish ruum-edge","conclusion":"failure"},{"name":"publish ruum-gateway","conclusion":"success"}]}\n' >"$S/jobs-301"
cp "$FIX/sigstore-run27.txt" "$S/log-301"
printf '{"status":"completed","conclusion":"failure","attempt":2}\n' >"$S/view-301-rerun.1"
printf '{"status":"completed","conclusion":"success","attempt":3}\n' >"$S/view-301-rerun.2"
release ops/x
code 0 "the run 27 images log (only the transparency log's 500) is run again and the release goes on"
[[ "$(grep -c 'gh run rerun 301 --repo nemecec/ruum-server --failed' "$S/calls")" == 2 ]] && ok "release: two reruns of the failed image jobs" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
has 'failed job "publish ruum-edge": the Sigstore transparency log answered 500' "names the outage per job"
has "transparency log outage: rerun 2 of 3" "counts the Sigstore reruns"
order "gh run rerun 301" "secrets-push.sh platform" "the platform step waits for the attested images"
setup sigstorefour
view completed failure >"$S/view-301"
printf '{"jobs":[{"name":"publish ruum-edge","conclusion":"failure"}]}\n' >"$S/jobs-301"
cp "$FIX/sigstore-run27.txt" "$S/log-301"
for n in 1 2 3; do printf '{"status":"completed","conclusion":"failure","attempt":%s}\n' $((n + 1)) >"$S/view-301-rerun.$n"; done
printf '{"status":"completed","conclusion":"failure","attempt":4}\n' >"$S/view-301-rerun"
release ops/x
code 1 "a fourth failure on the transparency log stops the release: no images without their attestation"
[[ "$(grep -c 'run rerun' "$S/calls")" == 3 ]] && ok "release: never more than 3 Sigstore reruns" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
not_called "secrets-push.sh" "no platform step without attested images"
has "ended with failure; see https://github.com/nemecec/ruum-server/actions/runs/301" "names the run"
setup sigstoremixed
view completed failure >"$S/view-301"
printf '{"jobs":[{"name":"publish ruum-edge","conclusion":"failure"},{"name":"publish ruum-server","conclusion":"failure"}]}\n' >"$S/jobs-301"
{ cat "$FIX/sigstore-run27.txt"
  printf 'publish ruum-server\tPush\t2026-12-11T08:42:42.9106339Z ##[error]buildx failed with: failed to build: failed to solve: process "/bin/sh -c cargo build --release --locked -p ruum-server" did not complete successfully: exit code: 101\n'; } >"$S/log-301"
release ops/x
code 1 "the transparency log's 500 next to a failed build (run 27's first images run) is not run again"
not_called "gh run rerun" "no rerun when an image did not build"
has 'failed job "publish ruum-server": no known infrastructure error or flaky check' "names the job that did not build"
setup sigstoreother
view completed failure >"$S/view-301"
printf '{"jobs":[{"name":"publish ruum-edge","conclusion":"failure"}]}\n' >"$S/jobs-301"
{ cat "$FIX/sigstore-run27.txt"; printf 'publish ruum-edge\tScan\t2026-12-11T08:44:00.0000000Z ##[error]vulnerability found\n'; } >"$S/log-301"
release ops/x
code 1 "a job with the transparency log's 500 and another error is not run again"
not_called "gh run rerun" "no rerun when the job has another error"
setup sigstorenear
view completed failure >"$S/view-301"
printf '{"jobs":[{"name":"publish ruum-edge","conclusion":"failure"}]}\n' >"$S/jobs-301"
printf 'publish ruum-edge\tProvenance attestation\t2026-12-11T08:43:25.1Z ##[error]InternalError: error creating tlog entry - (400) bad request to transparency log\n' >"$S/log-301"
release ops/x
code 1 "another answer of the transparency log (400) is not the outage"
not_called "gh run rerun" "no rerun of a refused attestation"
setup sigstoreonce
view completed failure >"$S/view-101"
printf '{"jobs":[{"name":"publish ruum-edge","conclusion":"failure"},{"name":"unit tests and migrations","conclusion":"failure"}]}\n' >"$S/jobs-101"
{ cat "$FIX/sigstore-run27.txt"; cat "$FIX/t220-run27.txt"; } >"$S/log-101"
view completed failure >"$S/view-101-rerun"
release ops/x
code 1 "the outage next to another rerunnable failure gets the one shared rerun only"
[[ "$(grep -c 'run rerun' "$S/calls")" == 1 ]] && ok "release: one rerun when the outage is not alone" || bad "release: reruns: $(grep -c 'run rerun' "$S/calls")"
setup sigstorebad
RC=0; OUT="$(cd "$W" && env -u GH_TOKEN PATH="$TMP/bin:$PATH" FAKE_STATE="$S" RUUM_RELEASE_SIGSTORE_RERUNS=x bash deploy/staging/release.sh ops/x 2>&1)" || RC=$?
code 1 "refuses a Sigstore rerun count that is no number"
not_called "push" "nothing is pushed with a bad setting"

# Card INFRA-48: ghcr.io answered MANIFEST_UNKNOWN seconds after Push in images.yml.
setup manifestunknown
view completed failure >"$S/view-301"
view completed success >"$S/view-301-rerun"
printf '{"jobs":[{"name":"publish ruum-server","conclusion":"failure"},{"name":"publish ruum-edge","conclusion":"success"}]}\n' >"$S/jobs-301"
printf 'publish ruum-server\tScan the pushed digest\t2026-12-25T10:00:00Z FATAL GET https://ghcr.io/v2/nemecec/ruum-server/manifests/sha256:0000: MANIFEST_UNKNOWN: manifest unknown\n' >"$S/log-301"
release ops/x
code 0 "MANIFEST_UNKNOWN in an image publish job is treated as an infrastructure error and rerun once"
called "gh run rerun 301 --repo nemecec/ruum-server --failed" "reruns the failed image job on MANIFEST_UNKNOWN"
has 'failed job "publish ruum-server": an infrastructure error and no failed test (rerun allowed)' "classifies MANIFEST_UNKNOWN as an infrastructure error"
order "gh run rerun 301" "secrets-push.sh platform" "the platform step waits for the rerun image job"

setup digestnevercame
view completed failure >"$S/view-301"
view completed success >"$S/view-301-rerun"
printf '{"jobs":[{"name":"publish ruum-server","conclusion":"failure"},{"name":"publish ruum-edge","conclusion":"success"}]}\n' >"$S/jobs-301"
printf 'publish ruum-server\tWait for the pushed digest on ghcr.io\t2026-12-25T10:00:00Z ##[error]ghcr.io/nemecec/ruum-server@sha256:0000 did not become readable on ghcr.io after 6 tries\n' >"$S/log-301"
release ops/x
code 0 "a pushed digest that did not come is an infrastructure error, too"
called "gh run rerun 301 --repo nemecec/ruum-server --failed" "... and the failed image job runs again once"

setup scanfinding
view completed failure >"$S/view-301"
printf '{"jobs":[{"name":"publish ruum-server","conclusion":"failure"},{"name":"publish ruum-edge","conclusion":"success"}]}\n' >"$S/jobs-301"
printf 'publish ruum-server\tScan the pushed digest\t2026-12-25T10:00:00Z Total: 1 (CRITICAL: 1)\npublish ruum-server\tScan the pushed digest\t2026-12-25T10:00:00Z MANIFEST_UNKNOWN: did not become readable on ghcr.io\n' >"$S/log-301"
release ops/x
code 1 "a finding of the image scan stops the release, also next to an infrastructure error"
not_called "gh run rerun" "... and is never run again"

setup manifestunknowntest
view completed failure >"$S/view-101"
jobs "unit tests and migrations" >"$S/jobs-101"
printf 'unit tests and migrations\tUnit tests\t2026-12-25T10:00:00Z test sample::fails ... FAILED\nunit tests and migrations\tUnit tests\t2026-12-25T10:00:00Z MANIFEST_UNKNOWN: manifest unknown\n' >"$S/log-101"
release ops/x
code 1 "MANIFEST_UNKNOWN next to a failed test is not rerun"
not_called "gh run rerun" "no rerun when a test failed alongside MANIFEST_UNKNOWN"

[[ $failed == 0 ]] && echo "release: all passed"
exit "$failed"

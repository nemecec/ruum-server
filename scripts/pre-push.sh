#!/usr/bin/env bash
# The quick checks of CI, before a push: mistakes that otherwise show only after a CI run.
#
#   scripts/pre-push.sh --install   git push runs the checks from now on (all worktrees of the clone)
#   scripts/pre-push.sh [COMMIT [BASE]]   check COMMIT (default HEAD) now, compared with BASE
#
# It checks the commit, not the working tree, in a temporary worktree, so it changes no file here.
# It compares the commit with origin/main (or BASE) and runs only the checks that the changed files need, at
# the same time:
#   patterns   every mutation pattern matches its file (crates/ and the other files of the
#              mutations, about 25 s)
#   settings   crates/ruum-server/env-names.txt lists the settings that the server reads (crates/)
#   generated  scripts/gen-all.sh --check (contracts/ and the generated files)
#   gateway    a gateway case names every operation of contracts/apps/gateway.openapi.yaml
#   shell      shellcheck, the same files as in CI (any *.sh, .githooks/)
# A check that cannot run (no tool, no space on the disk, a commit older than the check) says NOT
# CHECKED and does not stop the push; CI still runs it. When a check itself is wrong, push with
# `git push --no-verify` and say so in your report.
# A commit that is on the remote already is not checked again. Needs no Rust build.
# Also warns (without stopping the push) when a pushed commit does not contain origin/main
# (backlog M-277).
# Not here: deploy/staging/tests/run.sh takes over 13 minutes on the Mac. CI runs it; the check
# "settings" is the part of it that found most mistakes.
set -euo pipefail

say() { printf 'pre-push: %s\n' "$*" >&2; }
top="$(git rev-parse --show-toplevel)"

commits=()
base_arg=""
case "${1:-}" in
  --install)
    git config core.hooksPath .githooks
    say "installed: git push runs scripts/pre-push.sh"
    exit 0
    ;;
  --hook)
    while read -r _ sha _ _; do
      [[ -n "$sha" && ! "$sha" =~ ^0+$ ]] || continue # a deleted branch
      sha="$(git rev-parse --verify -q "$sha^{commit}")" || continue # a tag of no commit
      [[ -z "$(git branch -r --contains "$sha")" ]] || continue
      [[ " ${commits[*]-} " == *" $sha "* ]] || commits+=("$sha")
    done
    ;;
  -*) sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 64 ;;
  *)
    commits=("$(git rev-parse --verify "${1:-HEAD}^{commit}")")
    [[ -z "${2:-}" ]] || base_arg="$(git rev-parse --verify "$2^{commit}")"
    ;;
esac
[[ ${#commits[@]} -gt 0 ]] || exit 0

# git gives a hook GIT_DIR and more; they would point the git calls of the checks at this clone.
common="$(cd "$(git rev-parse --git-common-dir)" && pwd)"
while IFS= read -r v; do unset "$v"; done < <(git rev-parse --local-env-vars)

# One run needs about 70 MB. TMPDIR is named here because the mktemp of macOS ignores it.
room() { [[ "$(df -Pk "$tmp" 2>/dev/null | awk 'NR == 2 { print $4 }')" -ge "$1" ]]; }
not_checked() { say "NOT CHECKED: $1; the push goes on, CI still runs the checks"; }
tmp="$(mktemp -d "${TMPDIR:-/tmp}/ruum-pre-push.XXXXXX" 2>/dev/null)" ||
  { not_checked "no temporary folder in ${TMPDIR:-/tmp}"; exit 0; }
tree="$tmp/tree"
cleanup() {
  local p
  for p in $(jobs -p); do kill "$p" 2>/dev/null || true; done
  git --git-dir="$common" worktree remove --force "$tree" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
room 200000 || { not_checked "less than 200 MB free for $tmp"; exit 0; }

check_patterns() {
  grep -q -- '"--check-patterns"' crates/ruum-testkit/scripts/mutation_check.sh 2>/dev/null ||
    { echo "this commit has no --check-patterns"; return 77; }
  crates/ruum-testkit/scripts/mutation_check.sh --check-patterns
}
check_settings() {
  # The part of the staging test that compares the code with the list; no chart is rendered here.
  local out
  [[ -x deploy/staging/tests/server-env.sh ]] || { echo "this commit has no server-env.sh"; return 77; }
  # It exits 1 here in any case (no chart), so only its lines about the list count.
  out="$(deploy/staging/tests/server-env.sh /dev/null || true)"
  [[ -n "$out" ]] || { echo "server-env.sh said nothing about an empty chart"; return 1; }
  ! grep -F env-names.txt <<<"$out"
}
check_generated() {
  local m other=""
  [[ -x scripts/gen-all.sh ]] || { echo "this commit has no scripts/gen-all.sh"; return 77; }
  command -v node >/dev/null || { echo "node is missing"; return 77; }
  for m in "$top/web/node_modules" "$(dirname "$common")/web/node_modules"; do
    [[ -x "$m/.bin/openapi-typescript" ]] || continue
    # Another version of the generator can write other files than the commit's own.
    node -e 'const [lock, dir] = process.argv.slice(1), p = require(lock).packages;
      for (const n of ["openapi-typescript", "typescript", "yaml"])
        if (require(`${dir}/${n}/package.json`).version !== p[`node_modules/${n}`].version) process.exit(1)' \
      "$PWD/web/package-lock.json" "$m" 2>/dev/null || { other=1; continue; }
    ln -s "$m" web/node_modules
    scripts/gen-all.sh --check
    return
  done
  if [[ -n "$other" ]]; then echo "web/node_modules has other versions than the commit wants (npm ci in web/)"
  else echo "web/node_modules is missing (npm ci in web/)"; fi
  return 77
}
check_gateway() {
  local id bad=0
  while IFS= read -r id; do
    grep -qF "\"$id\"" crates/ruum-testkit/src/gateway/cases_*.rs ||
      { echo "no gateway case names $id (crates/ruum-testkit/src/gateway/cases_*.rs)"; bad=1; }
  done < <(sed -n 's/^ *operationId: *//p' contracts/apps/gateway.openapi.yaml)
  return $bad
}
check_shell() {
  command -v shellcheck >/dev/null || { echo "shellcheck is missing"; return 77; }
  # The file lists of ci.yml, job "staging", and this script.
  local f
  for f in deploy/staging/*.sh deploy/staging/ops/*.sh deploy/staging/k8s/*.sh deploy/staging/tests/*.sh \
    scripts/gen-all.sh scripts/pre-push.sh .githooks/pre-push scripts/buildbox/*.sh scripts/buildbox/tests/*.sh; do
    [[ ! -f "$f" ]] || printf '%s\0' "$f" # an older commit may lack one
  done | xargs -0 -n 12 -P 4 shellcheck -x -S warning
}

bad=0
# Backlog M-277: main as it is on the remote now; without an answer, as it was at the last fetch. A
# commit that is not here at all is not in the branch either.
main_now=""
if [[ -z "$base_arg" ]]; then
  main_now="$(GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND="${GIT_SSH_COMMAND:-ssh -o BatchMode=yes -o ConnectTimeout=5}" \
    git -C "$top" -c http.lowSpeedLimit=1 -c http.lowSpeedTime=5 ls-remote origin refs/heads/main 2>/dev/null </dev/null | cut -f1)" || true
  [[ -n "$main_now" ]] || main_now="$(git -C "$top" rev-parse --verify -q origin/main 2>/dev/null)" || true
fi
for sha in "${commits[@]}"; do
  if [[ -n "$main_now" ]]; then
    if ! git -C "$top" merge-base --is-ancestor "$main_now" "$sha" 2>/dev/null; then
      say "WARNING: ${sha:0:8} does not contain origin/main (fetch and rebase on origin/main before pushing a new branch; backlog M-277)"
    fi
  fi
  base="$base_arg"
  [[ -n "$base" ]] || base="$(git -C "$top" merge-base origin/main "$sha" 2>/dev/null)" ||
    base="$(git -C "$top" hash-object -t tree /dev/null)"
  git -C "$top" diff --name-only --no-renames "$base" "$sha" >"$tmp/files"
  changed() { grep -qE "$1" "$tmp/files"; }
  checks=()
  git -C "$top" grep -h '^FILE=' "$sha" -- crates/ruum-testkit/mutations 2>/dev/null |
    sed 's/^FILE="\(.*\)"$/\1/' >"$tmp/targets" || true
  if changed '^crates/' || grep -qxFf "$tmp/targets" "$tmp/files"; then checks+=(patterns); fi
  if changed '^crates/|^deploy/staging/tests/server-env\.sh$'; then checks+=(settings); fi
  if changed '^contracts/|^web/(src/api/|package)|^crates/ruum-(api|mcp)/(scripts/|src/(principal_paths|tools)\.json)|^scripts/gen-all\.sh'; then checks+=(generated); fi
  if changed '^contracts/apps/|^crates/ruum-testkit/src/gateway/'; then checks+=(gateway); fi
  if changed '\.sh$|^\.githooks/'; then checks+=(shell); fi
  [[ ${#checks[@]} -gt 0 ]] || { say "${sha:0:8}: nothing to check"; continue; }

  say "${sha:0:8}: ${checks[*]}"
  if ! git -C "$top" worktree add -q --detach "$tree" "$sha" >/dev/null 2>&1; then
    not_checked "${sha:0:8}: no temporary worktree in $tmp (is the disk full?)"
    break
  fi
  pids=()
  for c in "${checks[@]}"; do
    (cd "$tree" && "check_$c") >"$tmp/$c.log" 2>&1 </dev/null &
    pids+=($!)
  done
  for i in "${!checks[@]}"; do
    c="${checks[$i]}"
    st=0
    wait "${pids[$i]}" || st=$?
    case $st in
      0) say "ok           $c" ;;
      77) say "NOT CHECKED  $c: $(tail -n 1 "$tmp/$c.log")" ;;
      *)
        # A disk that filled up on the way makes a check fail for no fault of the commit.
        room 20000 || { say "NOT CHECKED  $c: the disk is full"; continue; }
        bad=1
        say "FAIL         $c"
        tail -n 40 "$tmp/$c.log" >&2
        ;;
    esac
  done
  git -C "$top" worktree remove --force "$tree" >/dev/null 2>&1 || true
done
[[ $bad == 0 ]] || say "not pushed: fix this first"
exit $bad

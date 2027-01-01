#!/usr/bin/env bash
# Mutation check of the security suites (docs/DESIGN.md, section 18.2).
#
# For each file in crates/ruum-testkit/mutations/, the script breaks one security rule on purpose
# in a temporary copy of the repository and runs the suites named by the mutation. The suites
# must fail ("killed"). A mutation that the suites do not notice ("survived") is a hole in the
# suites.
#
# Usage:
#   crates/ruum-testkit/scripts/mutation_check.sh            # all mutations
#   crates/ruum-testkit/scripts/mutation_check.sh NAME...    # some, by file name without .sh
#   crates/ruum-testkit/scripts/mutation_check.sh --shards   # print the shard names as JSON
#   crates/ruum-testkit/scripts/mutation_check.sh --list     # print the names of MUTATION_SHARD
#   crates/ruum-testkit/scripts/mutation_check.sh --check-patterns
#                                    # only check that every pattern matches its file once (T-262)
#
# Environment:
#   MUTATION_STRICT=1      survived and skipped mutations fail the run (use when step 1 is built)
#   MUTATION_SHARD         run only the mutations of this shard (see `shards` below; backlog T-82:
#                          the whole check takes about 10 hours, more than one GitHub job may
#                          run). Ignored when names are given.
#   MUTATION_TARGET_DIR    the cargo target dir for the copies (default: <repo>/target/mutation);
#                          the copy itself is in <MUTATION_TARGET_DIR>.work/repo
#   RUUM_REQUIRE_IMPLEMENTED is passed through to the suites.
#   DATABASE_URL           needed by the mutations whose ENV picks the Postgres backend
#                          (eval "$(scripts/dev.sh env)" on the laptop).
#   CI                     when set (also when empty), the case filters that the tests refuse under CI (T-26:
#                          RUUM_BUILD_CASES, RUUM_SANDBOX_CASES) are dropped from ENV, so the
#                          baseline and the mutation run the whole test (backlog T-79).
#
#   MUTATION_BUILD_RETRIES     how many times to retry a build when the compiler or linker was
#                              killed (signal 9 / OOM; default 3, backlog B-78).
#   MUTATION_BUILD_RETRY_WAIT  seconds to wait before each retry (default 15).
#   MUTATION_RUN_LIMIT         seconds for one test run (default 7200; 0: no limit). Needs `timeout`
#                              (coreutils); without it there is no limit (backlog B-84).
#
# A mutation file sets DESCRIPTION, FILE, PERL, TESTS, optionally PLACEHOLDER=1 and ENV: extra
# environment variables (NAME=value, separated by spaces) for its cargo test runs, for example
# ENV="RUUM_SUITE_BACKEND=postgres RUUM_SUITE_RLS=off".
#
# Results: KILLED (good), SURVIVED, SKIP (placeholder: the file or pattern does not exist yet),
# BROKEN (the mutated code does not compile, or PERL is not a list of s///: fix the mutation),
# BUILD_ERR (the compiler, the linker or the test process was killed (signal 9: out of memory), also
# after the retries; this proves nothing about the mutation; backlog B-78),
# HANGS (the tests did not end within MUTATION_RUN_LIMIT: give the test a limit of its own, so that
# it fails; backlog B-84),
# AMBIGUOUS (a substitution without the flag g matches its file more than once: perl changes the
# first match only, so the mutation may hit the wrong place; make the pattern match one place).
# Exit status 0 when no mutation fails under the current mode.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
mutations_dir="$repo/crates/ruum-testkit/mutations"
strict="${MUTATION_STRICT:-0}"
build_retries="${MUTATION_BUILD_RETRIES:-3}"
build_retry_wait="${MUTATION_BUILD_RETRY_WAIT:-15}"
[[ "$build_retries" =~ ^[0-9]+$ ]] || { echo "MUTATION_BUILD_RETRIES must be a non-negative integer" >&2; exit 2; }
[[ "$build_retry_wait" =~ ^[0-9]+(\.[0-9]+)?$ ]] || { echo "MUTATION_BUILD_RETRY_WAIT must be a non-negative number" >&2; exit 2; }
run_limit="${MUTATION_RUN_LIMIT:-7200}"
[[ "$run_limit" =~ ^[0-9]+$ ]] || { echo "MUTATION_RUN_LIMIT must be a non-negative integer" >&2; exit 2; }
limited=""
if [ "$run_limit" != 0 ] && command -v timeout >/dev/null; then limited="timeout --kill-after=30 $run_limit"; fi
export CARGO_TARGET_DIR="${MUTATION_TARGET_DIR:-$repo/target/mutation}"

# The copy has a fixed path next to its target dir, so cargo can reuse earlier builds of it.
work="$CARGO_TARGET_DIR.work"
copy="$work/repo"

# Without -t and with --checksum, rsync rewrites only files whose content differs, and they get
# a new mtime. So cargo rebuilds exactly what a mutation (or a change in the repo) touched.
sync_copy() {
  rsync -rlp --checksum --delete --exclude /target --exclude node_modules --exclude /.git \
    --exclude /web/dist "$repo/" "$copy/"
}

# The case filters that a test refuses when CI is set (backlog T-26): a filter skips cases, so CI
# must run them all. Under CI the script drops them from a mutation's ENV and runs the whole test,
# which holds every case of the filtered run (backlog T-79). Without CI they stay (the build
# server's strict check, the laptop).
ci_refused_filters="RUUM_BUILD_CASES RUUM_SANDBOX_CASES"

# The shards of the nightly check (backlog T-82). A list holds name prefixes: "apps" takes every
# mutation whose name starts with "apps-", "apps-binding" every one that starts with
# "apps-binding-". A mutation belongs to the shard of its longest matching prefix; the shard
# "rest" takes every other mutation, so a mutation with a new prefix still runs. Each shard runs
# its own baselines, so a prefix whose mutations share test runs stays in one shard. Each shard
# should stay under 3 hours on one GitHub runner. Times of run 49211278910 (2026-12-14): apps
# 3 h 56 min with 97 mutations (backlog T-263), databases 2 h 48 min, rest 2 h 39 min. So apps
# is split in three (T-263; minutes of that run, without the baselines): apps-binding 74,
# apps-roles (roles and static sites) 60, apps (the others) 90. Of their test runs, only
# the Postgres apps store conformance test is shared, and its baseline is short.
# "runtime" holds the Docker driver, build and sandbox mutations, alone in their shard.
# Times of run 49613241589 (2026-12-15, mutations only): databases 2 h 52 min, of which
# databases-query (27 mutations) took 80 min, and rest 2 h 45 min, of which issues, templates,
# publication and providers took 59 min. So both are split in two (backlog T-270). The query
# mutations share the long runs of `databases::query`; the other databases mutations share only
# two single tests of `postgres_mask::engine_tests` with them. Issues, templates, publication and
# providers share no test run with the rest of "rest" (that shard keeps the testkit suites).
# Times of run 51062665767 (2026-12-22, run 41, whole jobs): rest was cut off at 5 hours with 102 of
# its 103 mutations done, apps 2 h 52 min (54), runtime 2 h 34 min (85), databases 2 h 17 min (47),
# telemetry 2 h 16 min (56). Run 42 adds 126 mutations, so four shards are split (backlog T-475):
# usage (the metering and the jobs of run 41: 42 mutations, about 1 h 40 min) leaves rest, public
# goes to databases-query (both run `databases::query`) and reports to issues; apps-heal,
# runtime-api and telemetry-scrub are new. **A card that adds more than about 10 mutations with a
# new prefix gives them a shard here.**
# Times of run 51329062752 (2026-12-23, run 45, whole jobs): core was still busy after 4 h 20 min with 97
# mutations, because TREE-1 brought 34 for the permission outbox, and rest took 3 h 42 min. So
# authz is a shard of its own, and nodes and tenants go from rest to core. The others took 2 h 50 min at most.
# Run 46 adds 50 mutations to the prefixes of rest: "files" and "records" are new.
# Times of run 51484972857 (run 46): core took 4 h 18 min with 86 mutations and apps 2 h 14 min with 42. Run 47
# brings 38 more to apps and 32 to the gateway, so "apps-publish", "tree" and "gateway" are new.
# Card R-6b1 brings 44 with the new prefix "apps-events".
shards="
databases=databases
databases-query=databases-query public
apps=apps
apps-publish=apps-publish apps-cut apps-release apps-trash apps-taken apps-preview apps-lost apps-interrupted apps-held apps-new apps-old apps-late apps-failed apps-ended apps-approval
apps-events=apps-events
apps-heal=apps-heal apps-sandbox
apps-binding=apps-binding
apps-roles=apps-roles apps-static
dbengine=dbengine egress
gateway=gateway
runtime=runtime
runtime-api=runtime-api runtime-internal runtime-held
telemetry=telemetry
telemetry-scrub=telemetry-scrub telemetry-matcher telemetry-classes
core=privacy feed agents email csrf
tree=nodes tenants identity mail
authz=authz
issues=issues templates publication providers reports
usage=usage jobs
files=blobs versions content sharing
records=idempotency oauth journal retention
rest=
"

shard_of() {
  # $1: a mutation name. Prints its shard: the one with the longest prefix of the name.
  local line name list item best="rest" best_len=0
  while IFS= read -r line; do
    [ -z "$line" ] && continue
    name="${line%%=*}"
    list="${line#*=}"
    for item in $list; do
      case "$1" in
        "$item"-*)
          if [ "${#item}" -gt "$best_len" ]; then
            best="$name"
            best_len="${#item}"
          fi ;;
      esac
    done
  done <<<"$shards"
  printf '%s' "$best"
}

shard_names() {
  local line
  while IFS= read -r line; do
    if [ -n "$line" ]; then printf '%s\n' "${line%%=*}"; fi
  done <<<"$shards"
}

effective_env() {
  # $1: a mutation's ENV. Prints the ENV the cargo test runs get.
  # ${CI+x}: CI set but empty counts as set, as the tests read it (var_os; backlog T-83).
  if [ -z "${CI+x}" ]; then
    printf '%s' "$1"
    return
  fi
  local out="" word name
  for word in $1; do
    name="${word%%=*}"
    case " $ci_refused_filters " in
      *" $name "*) ;;
      *) out="${out:+$out }$word" ;;
    esac
  done
  printf '%s' "$out"
}

# Counts the matches of each substitution of a mutation's PERL in a file (backlog T-262). `perl
# -0pi` changes the first match only: a pattern that matches twice changes whichever comes first,
# which after a later change of the file can be the wrong place, and the mutation then survives.
# So every substitution must match exactly once, in the file as the substitutions before it left
# it; one with the flag g changes every match on purpose and must match at least once. PERL must
# be a list of s/// (any delimiters and flags) separated by ";" or "&&".
# $1: the file, $2: the PERL. Prints the counts, one per substitution, separated by spaces, with
# "/g" after the count of a substitution with the flag g (for example "1 40/g"); exits non-zero
# (with the reason on standard error) when PERL is not such a list.
pattern_counts() {
  MUTATION_PERL="$2" perl -MText::Balanced=extract_quotelike -e '
    my $code = $ENV{MUTATION_PERL};
    local $/;
    open(my $fh, "<", $ARGV[0]) or die "cannot read $ARGV[0]: $!\n";
    $_ = <$fh>;
    my @counts;
    my $rest = $code;
    while (1) {
      $rest =~ s/\A(?:\s|;|&&)+//;
      last if $rest eq "";
      my @q = extract_quotelike($rest);
      die "PERL is not a list of s///: near <$rest>\n"
        unless defined $q[0] && length $q[0] && defined $q[3] && $q[3] eq "s";
      $rest = $q[1];
      my ($l, $pat, $r, $mods) = ($q[4], $q[5], $q[6], $q[10] // "");
      (my $m = $mods) =~ s/[gre]//g;
      # A while loop counts the matches; a list assignment would count the capture groups.
      my $n = 0;
      eval "\$n++ while m$l$pat$r" . "g$m; 1"
        or die "the pattern of <$q[0]> does not compile: $@";
      push @counts, $n . ($mods =~ /g/ ? "/g" : "");
      eval $q[0];
      die "<$q[0]> fails: $@" if $@;
    }
    die "PERL holds no substitution\n" unless @counts;
    print join(" ", @counts), "\n";
  ' "$1"
}

# $1: the file, $2: the PERL. Prints a verdict, a tab and the counts (or the reason of an error):
# "one" when every substitution matches as it must (once; with the flag g, at least once), "many"
# when one without g matches more than once, "none" when one matches nowhere, "error" when PERL
# is not a list of s/// or does not compile.
pattern_verdict() {
  local counts c verdict=one
  if ! counts="$(pattern_counts "$1" "$2" 2>&1)"; then
    printf 'error\t%s' "$(printf '%s' "$counts" | tr '\n' ' ')"
    return
  fi
  for c in $counts; do
    case "$c" in
      0 | 0/g) [ "$verdict" = one ] && verdict=none ;;
      1 | */g) ;;
      *) verdict=many ;;
    esac
  done
  printf '%s\t%s' "$verdict" "$counts"
}

# Messages from cargo, rustc, the linker or LLVM when the compiler/linker was killed by the OS
# (typically OOM / signal 9) rather than rejecting mutated code (backlog B-78).
COMPILER_KILLED_RE='^[[:space:]]+process didn'\''t exit successfully:.*signal: 9([^0-9]|$)|^error: linking with .*signal: 9([^0-9]|$)|collect2: fatal error: ld terminated with signal 9([^0-9]|$)|^([A-Za-z0-9_./-]+: )?error: unable to execute command: Killed|^LLVM ERROR: out of memory|^memory allocation of [0-9]+ bytes failed|^[[:space:]]*(cargo:warning=)?[A-Za-z0-9_./+-]*(cc|clang|[gc]\+\+|cc1|cc1plus|as|ld): fatal error: (Cannot allocate memory|Killed signal terminated program)|failed to spawn.*Cannot allocate memory'

compiler_killed() {
  # $1: exit status of cargo, $2: log file.
  # Ignore rustc source-code snippet lines (" 42 | ...") so string literals in code cannot match.
  [ "$1" -eq 137 ] && return 0
  grep -Ev '^[[:space:]]*[0-9]*[[:space:]]*\|' "$2" | grep -E -- "$COMPILER_KILLED_RE" >/dev/null
}

build_tests() {
  # $1: cargo test arguments, $2: extra environment (NAME=value ...). Output goes to $work/log.
  # Retries when the compiler or linker was killed (signal 9 / OOM), never on a compile error.
  # Returns: 0 compiled, 1 code does not compile, 3 compiler was killed after all retries.
  local attempt=0 rc=0
  while :; do
    rc=0
    # shellcheck disable=SC2086
    (cd "$copy" && env $2 cargo test --no-run $1 >"$work/log" 2>&1) || rc=$?
    [ "$rc" -eq 0 ] && return 0
    if ! compiler_killed "$rc" "$work/log"; then
      return 1
    fi
    attempt=$((attempt + 1))
    if [ "$attempt" -gt "$build_retries" ]; then
      return 3
    fi
    echo "compiler killed (exit $rc; retry $attempt of $build_retries in ${build_retry_wait}s)" >&2
    sleep "$build_retry_wait"
  done
}

run_tests() {
  # $1: cargo test arguments, $2: extra environment (NAME=value ...). Output goes to $work/log.
  # Returns 1 when a test fails. When cargo says that a process of its own (a test, rustdoc) got
  # signal 9, or cargo itself got it, it runs again, and returns 3 when that does not end. The other
  # signs of compiler_killed do not count here: a test may print them. Returns 4 when the run took
  # longer than MUTATION_RUN_LIMIT (`timeout` ends cargo and the test, which are in its group).
  local attempt=0 rc begun
  while :; do
    begun="$SECONDS"
    # shellcheck disable=SC2086
    (cd "$copy" && env $2 $limited cargo test $1 >"$work/log" 2>&1) && return 0
    rc=$?
    if [ -n "$limited" ] && { [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; } && [ "$SECONDS" -ge "$((begun + run_limit))" ]; then return 4; fi
    [ "$rc" -eq 137 ] || grep -Eq "^[[:space:]]+process didn't exit successfully:.*\(signal: 9[,)]" "$work/log" || return 1
    attempt=$((attempt + 1))
    [ "$attempt" -le "$build_retries" ] || return 3
    echo "a test process was killed (retry $attempt of $build_retries in ${build_retry_wait}s)" >&2
    sleep "$build_retry_wait"
  done
}

shard="${MUTATION_SHARD:-}"
if [ "${1:-}" = "--shards" ]; then
  # One JSON array, for a job matrix.
  shard_names | awk 'BEGIN { printf "[" } { printf "%s\"%s\"", (NR > 1 ? "," : ""), $0 } END { print "]" }'
  exit 0
fi
if [ "${1:-}" = "--check-patterns" ]; then
  # Backlog T-262: every pattern of every mutation matches its file exactly once (at least once
  # with the flag g), so a card sees a drifted pattern in its own CI and not first in the nightly.
  # No copy, no build and no test: this reads the repository only. A placeholder may wait for its
  # file or code (no match); a pattern that matches more than once is never right.
  bad=0
  n=0
  for f in "$mutations_dir"/*.sh; do
    name="$(basename "$f" .sh)"
    DESCRIPTION="" FILE="" PERL="" TESTS="" PLACEHOLDER=0 ENV=""
    # shellcheck disable=SC1090
    source "$f"
    n=$((n + 1))
    if [ -z "$FILE" ] || [ -z "$PERL" ]; then
      verdict="error"
      counts="FILE or PERL is not set"
    elif [ ! -f "$repo/$FILE" ]; then
      verdict="none"
      counts="$FILE does not exist"
    else
      out="$(pattern_verdict "$repo/$FILE" "$PERL")"
      verdict="${out%%$'\t'*}"
      counts="${out#*$'\t'}"
    fi
    case "$verdict" in
      one) ;;
      none)
        if [ "$PLACEHOLDER" = "1" ]; then
          echo "WAIT  $name (placeholder: $counts)"
        else
          echo "FAIL  $name: a pattern does not match $FILE (matches: $counts)"
          bad=1
        fi ;;
      many)
        echo "FAIL  $name: a pattern matches $FILE more than once (matches: $counts); perl changes the first match only"
        bad=1 ;;
      *)
        echo "FAIL  $name: $counts"
        bad=1 ;;
    esac
  done
  if [ "$bad" = "0" ]; then
    echo "mutation patterns: all $n mutations match their files as they must (T-262)"
  else
    echo "mutation patterns: fix the patterns above; each must match one place only (backlog T-262)" >&2
  fi
  exit "$bad"
fi
# No grep -q here: it ends early, and under pipefail the closed pipe would fail the test.
if [ -n "$shard" ] && ! printf '%s\n' "$(shard_names)" | grep -x -- "$shard" >/dev/null; then
  echo "MUTATION_SHARD=$shard is not a shard; the shards are: $(shard_names | tr '\n' ' ')" >&2
  exit 2
fi

if [ "${1:-}" != "--list" ] && [ "$#" -gt 0 ]; then
  files=()
  for n in "$@"; do
    # The file is sourced below, so it must be one of the folder.
    if [[ ! "$n" =~ ^[a-z0-9][a-z0-9-]*$ ]] || [ ! -f "$mutations_dir/$n.sh" ]; then
      echo "no mutation of this name (see --list): $n" >&2
      exit 2
    fi
    files+=("$mutations_dir/$n.sh")
  done
else
  files=()
  for f in "$mutations_dir"/*.sh; do
    if [ -z "$shard" ] || [ "$(shard_of "$(basename "$f" .sh)")" = "$shard" ]; then
      files+=("$f")
    fi
  done
fi
if [ "${1:-}" = "--list" ]; then
  for f in "${files[@]}"; do basename "$f" .sh; done
  exit 0
fi
if [ "${#files[@]}" -eq 0 ]; then
  echo "FAIL: no mutation to run${shard:+ in shard $shard}" >&2
  exit 2
fi

# Made only here: the modes above read the repository and write nothing.
mkdir -p "$work"
echo "mutation check: ${#files[@]} mutations${shard:+ of shard $shard}, strict=$strict, copy in $copy"
# A fresh copy: every file gets a new mtime, so no build of an earlier run is taken as fresh.
rm -rf "$copy"
sync_copy
# Give this check a target dir of its own (the default is one). At the end, put the clean files back
# into the copy, so that the next run does not begin with a unit built from a mutated file.
trap 'sync_copy || true' EXIT

# The suites must pass on the clean copy, or a failure proves nothing.
# Each line is "ENV|TESTS".
# Under CI the refused case filters are dropped first (effective_env), so the filtered runs of
# one test become one baseline run of the whole test.
if [ -n "${CI+x}" ]; then
  echo "CI is set: the case filters $ci_refused_filters are dropped from ENV; those mutations run the whole test (T-26, T-79)"
fi
# shellcheck disable=SC1090
baseline_tests="$(for f in "${files[@]}"; do (ENV=""; source "$f"; echo "$(effective_env "$ENV")|$TESTS"); done | sort -u)"
while IFS= read -r line; do
  [ -z "$line" ] && continue
  e="${line%%|*}"
  t="${line#*|}"
  echo "baseline: ${e:+$e }cargo test $t"
  build_rc=0
  build_tests "$t" "$e" || build_rc=$?
  if [ "$build_rc" -eq 3 ]; then
    tail -50 "$work/log"
    echo "FAIL: the compiler was killed (signal 9 / out of memory) building the baseline after $((build_retries + 1)) tries" >&2
    exit 2
  elif [ "$build_rc" -ne 0 ]; then
    tail -50 "$work/log"
    echo "FAIL: the baseline does not compile; fix it first" >&2
    exit 2
  fi
  if ! run_tests "$t" "$e"; then
    tail -50 "$work/log"
    echo "FAIL: the suites fail without a mutation; fix them first" >&2
    exit 2
  fi
done <<<"$baseline_tests"

failed=0
summary=()
for f in "${files[@]}"; do
  name="$(basename "$f" .sh)"
  DESCRIPTION="" FILE="" PERL="" TESTS="" PLACEHOLDER=0 ENV=""
  # shellcheck disable=SC1090
  source "$f"
  ENV="$(effective_env "$ENV")"
  sync_copy
  target="$copy/$FILE"
  result=""
  if [ ! -f "$target" ]; then
    result="SKIP"
    why="$FILE does not exist yet"
  else
    out="$(pattern_verdict "$target" "$PERL")"
    verdict="${out%%$'\t'*}"
    counts="${out#*$'\t'}"
    cp "$target" "$work/before"
    if [ "$verdict" = "error" ]; then
      result="BROKEN"
      why="PERL: $counts"
    elif [ "$verdict" = "many" ]; then
      # perl changes the first match only, which may not be the place the mutation means (T-262).
      result="AMBIGUOUS"
      why="a pattern matches $FILE more than once (matches: $counts)"
    elif [ "$verdict" = "none" ]; then
      result="SKIP"
      why="a pattern does not match $FILE (matches: $counts)"
    elif ! perl -0pi -e "$PERL" "$target"; then
      # pattern_verdict accepted PERL, so perl itself failed (backlog T-268).
      result="BROKEN"
      why="perl -0pi failed on $FILE"
    elif cmp -s "$target" "$work/before"; then
      result="SKIP"
      why="the pattern does not match $FILE"
    else
      build_rc=0
      build_tests "$TESTS" "$ENV" || build_rc=$?
      if [ "$build_rc" -eq 3 ]; then
        result="BUILD_ERR"
        why="the compiler was killed (signal 9 / out of memory) after $((build_retries + 1)) tries"
        tail -20 "$work/log"
      elif [ "$build_rc" -ne 0 ]; then
        result="BROKEN"
        why="the mutated code does not compile"
        tail -20 "$work/log"
      elif run_tests "$TESTS" "$ENV" || { run_rc=$?; false; }; then
        result="SURVIVED"
        why="${ENV:+$ENV }cargo test $TESTS passed with the mutation"
        # The end of the passing run, so the nightly log shows which checks ran (T-261).
        tail -60 "$work/log"
      elif [ "$run_rc" -eq 3 ]; then
        result="BUILD_ERR"
        why="the test process was killed (signal 9 / out of memory) after $((build_retries + 1)) tries"
        tail -20 "$work/log"
      elif [ "$run_rc" -eq 4 ]; then
        result="HANGS"
        why="${ENV:+$ENV }cargo test $TESTS did not end in $run_limit s"
        tail -20 "$work/log"
      else
        result="KILLED"
        why="${ENV:+$ENV }cargo test $TESTS failed, as it must"
      fi
    fi
  fi
  case "$result" in
    KILLED) ;;
    BROKEN | BUILD_ERR | AMBIGUOUS | HANGS) failed=1 ;;
    SKIP)
      # A placeholder may wait for its code; a real mutation whose target is gone is stale.
      if [ "$strict" = "1" ] || [ "$PLACEHOLDER" != "1" ]; then failed=1; fi ;;
    SURVIVED) if [ "$strict" = "1" ]; then failed=1; fi ;;
  esac
  line="$(printf '%-9s %-32s %s (%s)' "$result" "$name" "$DESCRIPTION" "$why")"
  echo "$line"
  summary+=("$line")
done

echo
echo "=== mutation check summary (strict=$strict) ==="
printf '%s\n' "${summary[@]}"
if [ "$strict" != "1" ]; then
  echo "Not strict: SURVIVED and placeholder SKIP results are warnings while handlers answer 501."
fi
exit "$failed"

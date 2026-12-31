#!/usr/bin/env bash
# Tests of the workflows of GitHub (card CISAFE), offline (needs jq):
# - images.yml: only a job that runs no code of the repository may publish or sign, it gets nothing that was
#   not scanned, and the tag main moves last. The scripts of its publish job run here with a fake skopeo;
# - a pull request, also from a fork, gets no secret and saves no cache;
# - ci.yml runs every web test, and no job reports a check that does not exist.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WF="$(cd "$HERE/../../.." && pwd)/.github/workflows"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   workflows: %s\n' "$*"; }
bad() { printf 'FAIL workflows: %s\n' "$*"; failed=1; }
im="$WF/images.yml"
# job FILE NAME: the lines of one job, without comments.
job() { awk -v j="  $2:" '$0 == j { on = 1; next } on && /^  [a-z]/ { exit } on && !/^ *#/' "$1"; }
# script FILE STEP: the body of `run: |` of the step with this name.
script() { awk -v n="      - name: $2" '$0 == n { on = 1; next } on && /^        run: \|/ { body = 1; next } body && NF && !/^          / { exit } body { print substr($0, 11) }' "$1"; }
# order TEXT LINE...: every line is there, in this order.
order() {
  local text="$1" at=0 n l
  shift
  for l in "$@"; do
    n="$(grep -nF -- "$l" <<<"$text" | head -1 | cut -d: -f1)"
    [[ -n "$n" && "$n" -gt "$at" ]] || return 1
    at="$n"
  done
}

echo "== images.yml: who may publish"
build="$(job "$im" build)" publish="$(job "$im" publish)"
[[ -n "$build" && -n "$publish" ]] || bad "images.yml has no job build or publish"
# rights JOB: its permissions, sorted.
rights() { awk '/^    permissions:/ { on = 1; next } on && !/^      / { exit } on { print $1 $2 }' <<<"$1" | sort | tr '\n' ' '; }
[[ "$(rights "$build")" == "contents:read " ]] && ok "the job that builds only reads the repository" || bad "the rights of the build job: $(rights "$build")"
[[ "$(rights "$publish")" == "attestations:write id-token:write packages:write " ]] && ok "the publish job has the rights to publish and to sign, no other" || bad "the rights of the publish job: $(rights "$publish")"
[[ "$(grep -vE '^ *#' "$im" | grep -cE '(packages|id-token|attestations): write')" == 3 ]] && grep -qxF 'permissions: {}' "$im" && ok "no other job of images.yml can write" || bad "another job of images.yml can write"
grep -qE 'checkout@|build-push-action@|docker (build|run) |deploy/|scripts/' <<<"$(grep -v 'file: ' <<<"$publish")" && bad "the publish job runs code of the repository" || ok "the publish job checks nothing out and builds nothing"
grep -qF 'push: false' <<<"$build" && ! grep -qE 'login-action|push: true|secrets\.' <<<"$build" && ok "the build job has no login and pushes nothing" || bad "the build job can push"
order "$build" 'name: Build' 'name: Load the image' 'name: Scan the image' 'exit-code: "1"' 'name: Keep the scanned image' &&
  ! grep -q 'continue-on-error\|always()' "$im" && ok "an image is handed on only after a clean scan" || bad "the build job hands an image on without a clean scan"
grep -qF 'needs: [check, build]' <<<"$publish" && grep -qF "needs.check.result == 'success' && needs.build.result == 'success'" <<<"$publish" &&
  ok "nothing is published before every image is built and scanned" || bad "the publish job does not wait for the check and every build"
order "$publish" 'download-artifact@' 'login-action@' 'name: Push the scanned image' 'name: Wait for the pushed digest' 'attest-build-provenance@' 'name: Move the tag main' &&
  ok "push, wait for the digest, attest, and the tag main last" || bad "the order of the publish job"
[[ "$(grep -cF 'DIGEST: ${{ steps.push.outputs.digest }}' <<<"$publish")" == 2 ]] && grep -qF 'subject-digest: ${{ steps.push.outputs.digest }}' <<<"$publish" &&
  ok "the digest that is attested is the one that was pushed" || bad "the publish job attests another digest"
grep -qF 'name: build ${{ matrix.image }} (no push)' <<<"$build" && grep -qF '^build .* \\(no push\\)$' "$HERE/../release.sh" &&
  ok "release.sh finds the builds by their name" || bad "the name of the builds is not the one release.sh waits for"
names() { grep -oE '\{ image: [^}]*\}' <<<"$1" | sort; }
[[ -n "$(names "$build")" && "$(names "$build")" == "$(names "$publish")" ]] && ok "the same images are built and published" || bad "the lists of images differ"
check="$(job "$im" check)"
for c in "github.repository == 'nemecec/ruum-server'" "workflow_run.conclusion == 'success'" "workflow_run.event == 'push'" "workflow_run.head_branch == 'main'" \
  'workflow_run.head_repository.full_name == github.repository' "github.ref == 'refs/heads/main'"; do
  grep -qF -- "$c" <<<"$check" || bad "the check before a publish lacks: $c"
done
# The list of files is written twice: for a pull request and for a push.
paths="$(sed -n '/^    paths: \[/,/\]/p' "$im")"
for f in Cargo.lock web/package-lock.json .dockerignore deploy/staging/versions.env; do
  grep -qF -- "$f" <<<"$paths" && grep -qF -- "${f//./\\.}\$" "$im" && ok "a change of $f builds the images" || bad "a change of $f does not build the images"
done

echo "== images.yml: the scripts of the publish job"
mkdir -p "$TMP/bin" "$TMP/run/image" "$TMP/oci"
cat >"$TMP/bin/skopeo" <<'FAKE'
#!/usr/bin/env bash
echo "$*" >>"$T/calls"
while [[ $# -gt 0 ]]; do [[ "$1" != --digestfile ]] || printf '%s' "$PUSHED" >"$2"; shift; done
FAKE
printf '#!/usr/bin/env bash\n[[ -z "${UNREAD:-}" ]] || exit 128\nprintf "%%s\\trefs/heads/main\\n" "$NEWEST"\n' >"$TMP/bin/git"
chmod +x "$TMP/bin/"*
script "$im" "Push the scanned image" >"$TMP/push.sh"
script "$im" "Move the tag main" >"$TMP/tag.sh"
[[ -s "$TMP/push.sh" && -s "$TMP/tag.sh" ]] || bad "the scripts of the publish job were not found"
D="sha256:$(printf '%064d' 1)" E="sha256:$(printf '%064d' 2)" C="$(printf '%040d' 1)" N="$(printf '%040d' 2)"
run() { # run SCRIPT [NAME=VALUE...]
  local s="$1"; shift
  : >"$TMP/calls"; : >"$TMP/output"; : >"$TMP/summary"; rc=0
  out="$(env PATH="$TMP/bin:$PATH" T="$TMP" RUNNER_TEMP="$TMP/run" GITHUB_OUTPUT="$TMP/output" GITHUB_STEP_SUMMARY="$TMP/summary" IMAGE=ghcr.io/x/y REPO=x/y \
    SHA="$C" DIGEST="$D" PUSHED="$D" NEWEST="$C" "$@" bash -e "$TMP/$s.sh" 2>&1)" || rc=$?
}
archive() { printf '%s\n' "$1" >"$TMP/oci/index.json"; tar -cf "$TMP/run/image/image.tar" -C "$TMP/oci" index.json; }
archive "{\"manifests\":[{\"digest\":\"$D\"}]}"
run push
[[ $rc == 0 && "$(cat "$TMP/output")" == "digest=$D" ]] && grep -qF -- "--all --preserve-digests" "$TMP/calls" && grep -qF "docker://ghcr.io/x/y:$C" "$TMP/calls" && ! grep -q ':main' "$TMP/calls" &&
  ok "the push gives the scanned digest and only the tag of the commit" || bad "the push (exit $rc): $out; $(cat "$TMP/calls")"
run push PUSHED="$E"
[[ $rc != 0 && ! -s "$TMP/output" ]] && ok "another digest than the scanned one fails" || bad "a push of another digest passes"
archive "{\"manifests\":[{\"digest\":\"$D\"},{\"digest\":\"$E\"}]}"; run push
[[ $rc != 0 && ! -s "$TMP/calls" ]] && ok "an artifact with two images is not pushed" || bad "an artifact with two images is pushed"
archive '{"manifests":[]}'; run push
[[ $rc != 0 && ! -s "$TMP/calls" ]] && ok "an artifact without an image is not pushed" || bad "an artifact without an image is pushed"
run tag
[[ $rc == 0 ]] && grep -qF "docker://ghcr.io/x/y@$D docker://ghcr.io/x/y:main" "$TMP/calls" && ok "the tag main moves to the attested digest" || bad "the tag main (exit $rc): $out"
run tag NEWEST="$N"
[[ $rc == 0 && ! -s "$TMP/calls" ]] && ok "a commit that is not the newest of main leaves the tag alone" || bad "an older commit moves the tag main"
run tag UNREAD=1
[[ $rc != 0 && ! -s "$TMP/calls" ]] && ok "an unreadable main fails the job" || bad "an unreadable main passes"

echo "== pull requests"
grep -vhE '^ *#' "$WF"/*.yml | grep -q 'pull_request_target' && bad "a workflow runs with pull_request_target" || ok "no workflow gives a pull request the rights of the repository"
others="$(grep -vE '^ *#' "$WF"/*.yml | grep -oE 'secrets\.[A-Za-z_]+' | sort | uniq -c | tr -s ' ')"
[[ "$others" == " 1 secrets.GITHUB_TOKEN" && "$publish" == *secrets.GITHUB_TOKEN* ]] && ok "only the publish job uses a secret, the job's own token" || bad "secrets in the workflows:$others"
for f in "$WF"/*.yml; do
  n="${f##*/}"
  [[ "$(grep -c 'uses: actions/checkout@' "$f")" == "$(grep -c 'persist-credentials: false' "$f")" ]] && ok "$n: no checkout leaves its token in the folder" || bad "$n: a checkout leaves its token in the folder"
done
[[ "$(grep -c 'uses: Swatinem/rust-cache@' "$WF/ci.yml")" == "$(grep -cF "save-if: \${{ github.event_name != 'pull_request' }}" "$WF/ci.yml")" ]] &&
  ! grep -qE '^ *cache: npm' "$WF/ci.yml" && ! grep -qE 'uses: actions/cache@' "$WF"/*.yml && ok "ci.yml: a pull request saves no cache" || bad "ci.yml: a pull request saves a cache"

# An action can use the cache of GitHub inside, by default. step ACTION <FILE: the steps with this action, one
# line each. uncached ACTION INPUT FILE: there is such a step, and each one has INPUT: "false".
step() { awk -v a="uses: $1@" 'function out() { if (index(s, a)) print s; s = "" } /^ *#/ { next } /^      - / || /^  [a-z]/ { out() } { s = s " " $0 } END { out() }'; }
uncached() { local s; s="$(step "$1" <"$3")"; [[ -n "$s" ]] && ! grep -qvE "[[:space:]]$2: \"false\"([[:space:]]|\$)" <<<"$s"; }
for a in "aquasecurity/trivy-action cache" "docker/setup-buildx-action cache-binary"; do
  uncached "${a% *}" "${a#* }" "$im" && ok "images.yml: ${a% *} uses no shared cache" || bad "images.yml: ${a% *} takes its program from a cache that ci.yml can write"
  # The same file without the setting, and with one more step that lacks it.
  grep -vE "^ *${a#* }: \"false\"" "$im" >"$TMP/cached.yml"
  { cat "$im"; printf '      - uses: %s@0\n        with:\n          x: "1"\n' "${a% *}"; } >"$TMP/second.yml"
  uncached "${a% *}" "${a#* }" "$TMP/cached.yml" || uncached "${a% *}" "${a#* }" "$TMP/second.yml" && bad "the check of the cache of ${a% *} accepts a step without the setting" || ok "the check refuses ${a% *} without the setting"
done
others="$(for f in "$WF"/*.yml; do [[ "$f" == "$im" ]] || grep -HE '^[^#]*uses: (aquasecurity/|docker/)' "$f"; done)"
[[ -z "$others" ]] && ok "no other workflow scans or builds images" || bad "another workflow uses an action with a cache inside: $others"

echo "== ci.yml and nightly.yml"
grep -qxF '      - run: npm test' <<<"$(job "$WF/ci.yml" web)" && ok "ci.yml runs every web test" || bad "ci.yml does not run the web tests"
grep -qiE 'placeholder|continue-on-error' <<<"$(grep -hvE '^ *#' "$WF"/*.yml)" && bad "a job reports a check that does not run, or hides a failure" || ok "no job stands for a check that does not exist"
grep -qF "RUUM_REQUIRE_IMPLEMENTED: \${{ vars.RUUM_REQUIRE_IMPLEMENTED || '1' }}" "$WF/nightly.yml" && ok "nightly.yml: an endpoint that is not there is a failure, as in ci.yml" || bad "nightly.yml accepts a 501"
awk '/^      - id: list/ { on = 1 } on && /^        run: \|/ { body = 1; next } body && NF && !/^          / { exit } body { print substr($0, 11) }' "$WF/nightly.yml" >"$TMP/list.sh"
list() { : >"$TMP/output"; rc=0; out="$(cd "$WF/../.." && MUTATIONS="$1" GITHUB_OUTPUT="$TMP/output" bash -e "$TMP/list.sh" 2>&1)" || rc=$?; }
list "one two-2"; [[ $rc == 0 && "$(cat "$TMP/output")" == 'shards=["named"]' ]] && ok "nightly.yml takes names of mutations" || bad "nightly.yml refuses names: $out"
for v in --list "one ../two" "*"; do list "$v"; [[ $rc != 0 ]] && ok "nightly.yml refuses '$v' as a mutation" || bad "nightly.yml takes '$v' as a mutation"; done
list " "; [[ $rc == 0 && "$(cat "$TMP/output")" == 'shards=["'*'","'* ]] && ok "nightly.yml runs every shard without names" || bad "nightly.yml without names: $out"
rc=0; out="$(bash "$WF/../../crates/ruum-testkit/scripts/mutation_check.sh" no-such-mutation 2>&1)" || rc=$?
[[ $rc == 2 && "$out" == *"no mutation of this name"* ]] && ok "mutation_check.sh refuses a name that does not exist" || bad "mutation_check.sh with an unknown name (exit $rc): $out"
# The step of the breaking changes, with a fake docker and a repository of its own.
script "$WF/ci.yml" "Breaking changes against the base branch" | sed "s#/tmp/oasdiff#$TMP/oasdiff#g" >"$TMP/breaking.sh"
printf '#!/usr/bin/env bash\necho "$*" >>"$T/calls"\n[[ "$*" != *"${BREAKS:-nothing}"* ]]\n' >"$TMP/bin/docker"
chmod +x "$TMP/bin/docker"; rm "$TMP/bin/git"
R="$TMP/repo"; mkdir -p "$R/contracts/admin" "$R/contracts/apps"
touch "$R/contracts/openapi.yaml" "$R/contracts/admin/openapi.yaml"
git -C "$R" init -q && git -C "$R" add -A && git -C "$R" -c user.name=t -c user.email=t@example.test commit -qm base && git -C "$R" update-ref refs/remotes/origin/main HEAD
touch "$R/contracts/apps/runtime.openapi.yaml"
breaking() { rm -rf "$TMP/oasdiff"; : >"$TMP/calls"; rc=0; out="$(cd "$R" && env PATH="$TMP/bin:$PATH" T="$TMP" BASE_REF=main "$@" bash -e "$TMP/breaking.sh" 2>&1)" || rc=$?; }
breaking BREAKS=nothing; [[ $rc == 0 && "$(wc -l <"$TMP/calls" | tr -d ' ')" == 2 && "$out" == *"apps/runtime.openapi.yaml is new"* ]] && ok "ci.yml compares every contract that the base branch has" || bad "the breaking changes (exit $rc): $out"
breaking BREAKS=base/contracts/openapi.yaml; [[ $rc == 1 && "$(wc -l <"$TMP/calls" | tr -d ' ')" == 2 ]] && ok "a breaking change of one contract fails, and the others are still read" || bad "a breaking change passes (exit $rc)"
breaking BASE_REF=gone; [[ $rc != 0 && ! -s "$TMP/calls" ]] && ok "a base branch that cannot be read fails" || bad "a base branch that cannot be read passes"

[[ $failed == 0 ]] && echo "workflows tests: all passed" || echo "workflows tests: FAILED"
exit "$failed"

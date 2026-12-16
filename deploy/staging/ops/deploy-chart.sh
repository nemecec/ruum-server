#!/usr/bin/env bash
# Rolls out charts/ruum by digest. Since backlog O-34 (decision 0008-2) it runs only in the deploy
# controller (namespace ruum-deploy, deploy/images/deploy-controller), with the controller's own
# ServiceAccount. The deployer no longer runs it: it may only write a release request
# (ops/release-request.sh), and the controller checks that request itself (provenance, main,
# floor, order against the live release) before it runs this script. This script checks again
# (code review F-3), so a call that skips the controller's checks cannot deploy another image:
#   - every argument is validated: the commit is 40 hex characters, the images are
#     ghcr.io/nemecec/ruum-{server,edge}@sha256:<64 hex>, the issuer is from a fixed list, the
#     email matches a strict pattern;
#   - the tag <commit> of each image resolves to exactly that digest;
#   - each digest has a provenance attestation of images.yml on refs/heads/main (cosign);
#   - the app runtime (card I-6): the gateway and egress images come from the tag <commit> of
#     ghcr.io/nemecec/ruum-{gateway,egress} (the same images.yml run), each with the same
#     provenance check and its revision label equal to <commit> (review of I-6, Kimi 5). One
#     image without the other stops the deploy; so does a lookup error (network, rate limit:
#     review of I-6, 2). A commit without both images (before I-6) deploys without the app
#     runtime only when the live release has none, or on a stated rollback (--rollback,
#     --rollback-older); otherwise helm would delete the running gateway and egress proxy;
#   - the sandbox supervisor (backlog I620-1): ghcr.io/nemecec/ruum-supervisor of the tag
#     <commit>, with the same provenance and revision checks, goes into runtime.supervisorImage
#     (always set, empty without the image, so no earlier release's supervisor runs with this
#     server; the chart refuses runtime.kubernetes without it). A lookup error stops the deploy;
#   - the values go to helm in a values file (JSON), never through --set, so no value can add
#     another key (helm splits --set on commas).
# Then (design 12.7, backlog O-25), holding the deploy lock (Lease ruum/ruum-deploy,
# ops/deploy-lock.sh; Kimi review of O-25, finding 3) from step 0 to the end of step 3:
#   0. the live release (ConfigMap ruum-release) must still be the one deploy.sh checked
#      (--expect-deployed), so no other deploy changed it in between; a rollback (--rollback)
#      must go to the previous release, unless --rollback-older (ops/release-floor.sh);
#   1. with new migrations (--backup), an on-demand CNPG backup;
#   2. the migration step: the Job of charts/ruum migrate-job.yaml with the new server image
#      runs `ruum-server migrate` under an advisory lock; when it fails, the rollout does not
#      start and the old release keeps serving (old and new releases both run on the new
#      schema: expand, then contract). Its log lines start with "migrate| ": the controller
#      keeps them in its own log (admin only) and out of the request that the deployer reads;
#   3. the rolling update (helm upgrade --wait): new pods next to the old ones, never fewer
#      ready than before.
#
#   deploy-chart.sh <commit> <server-ref@sha256:...> <edge-ref@sha256:...> --expect-deployed <commit|none>
#                   [--rollback | --rollback-older] [--backup] [--acme ISSUER] [--acme-email EMAIL] [--validate-only]
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
# shellcheck source=image-check.sh
. "$HERE/image-check.sh"
# shellcheck source=release-floor.sh
. "$HERE/release-floor.sh"
# shellcheck source=deploy-lock.sh
. "$HERE/deploy-lock.sh"
die() { echo "deploy-chart: $*" >&2; exit 1; }

[[ $# -ge 3 ]] || die "usage: deploy-chart.sh <commit> <server-ref> <edge-ref> --expect-deployed <commit|none> [--rollback | --rollback-older] [--backup] [--acme ISSUER] [--acme-email EMAIL]"
commit="$1" server="$2" edge="$3"
shift 3
backup=0
rollback=0
expect_deployed=""
validate_only=0
acme="" acme_email=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --backup) backup=1; shift ;;
    --rollback) [[ $rollback == 0 ]] || die "--rollback and --rollback-older exclude each other"; rollback=1; shift ;;
    --rollback-older) [[ $rollback == 0 ]] || die "--rollback and --rollback-older exclude each other"; rollback=2; shift ;;
    --expect-deployed) [[ $# -ge 2 ]] || die "--expect-deployed needs a value"; expect_deployed="$2"; shift 2 ;;
    --acme) [[ $# -ge 2 ]] || die "--acme needs a value"; acme="$2"; shift 2 ;;
    --acme-email) [[ $# -ge 2 ]] || die "--acme-email needs a value"; acme_email="$2"; shift 2 ;;
    --validate-only) validate_only=1; shift ;;
    *) die "unknown argument $1" ;;
  esac
done
[[ "$commit" =~ $RUUM_COMMIT_RE ]] || die "the commit must be 40 lowercase hex characters"
[[ "$server" =~ $RUUM_IMAGE_RE && "$server" == ghcr.io/nemecec/ruum-server@* ]] || die "the server image must be ghcr.io/nemecec/ruum-server@sha256:<digest>"
[[ "$edge" =~ $RUUM_IMAGE_RE && "$edge" == ghcr.io/nemecec/ruum-edge@* ]] || die "the edge image must be ghcr.io/nemecec/ruum-edge@sha256:<digest>"
if [[ -n "$acme" ]]; then
  ruum_acme_issuer_ok "$acme" || die "--acme must be one of: ${RUUM_ACME_ISSUERS[*]}"
fi
if [[ -n "$acme_email" ]]; then
  [[ "$acme_email" =~ $RUUM_EMAIL_RE ]] || die "--acme-email is not a plain email address"
fi
[[ "$acme" != zerossl || -n "$acme_email" ]] || die "--acme zerossl needs --acme-email"
[[ "$expect_deployed" == none || "$expect_deployed" =~ $RUUM_COMMIT_RE ]] ||
  die "--expect-deployed must be the live commit that deploy.sh read (40 lowercase hex characters) or none"
[[ $rollback == 0 || "$expect_deployed" != none ]] || die "a rollback needs a live release (--expect-deployed)"
[[ $validate_only == 0 ]] || { echo "deploy-chart: arguments are valid"; exit 0; }

# Only in the deploy controller's pod (backlog O-34): kubectl and helm use its ServiceAccount.
[[ "${RUUM_DEPLOY_IN_CLUSTER:-}" == 1 && -n "${KUBERNETES_SERVICE_HOST:-}" ]] ||
  die "deploy-chart.sh runs in the deploy controller (namespace ruum-deploy); deploy.sh writes a release request for it (backlog O-34)"
unset KUBECONFIG
WORK="${RUUM_STAGING_WORK:-/tmp/work}"
mkdir -p "$WORK"
# Helm keeps release records in ConfigMaps, so the controller needs no access to Secrets.
export HELM_DRIVER=configmap

echo "==> provenance of both images (images.yml on refs/heads/main), checked with cosign" >&2
for ref in "$server" "$edge"; do
  name="${ref%%@*}"; name="${name#ghcr.io/}"
  tagged="$(ghcr_digest "$name" "$commit" || true)"
  [[ "$tagged" == "${ref#*@}" ]] || die "ghcr.io/$name:$commit is not ${ref#*@} (got ${tagged:-nothing})"
  cosign_verify_provenance "$ref" || die "no valid provenance attestation for $ref"
done

# The app runtime (card I-6): the gateway and the egress proxy of the same commit, by digest.
# A missing image (status 3 of ghcr_tag_lookup) and a lookup error are told apart: an error
# stops the deploy, so a registry outage never removes the running app runtime (review of I-6, 2).
gateway="" egress=""
for kind in gateway egress; do
  rc=0
  digest="$(ghcr_tag_lookup "nemecec/ruum-$kind" "$commit")" || rc=$?
  [[ $rc == 3 ]] && continue
  [[ $rc == 0 ]] || die "cannot read the tag ghcr.io/nemecec/ruum-$kind:$commit (a registry or network error); not deploying, so a failed lookup never removes the app runtime. Run deploy.sh again later"
  [[ "$digest" =~ ^sha256:[a-f0-9]{64}$ ]] || die "ghcr.io/nemecec/ruum-$kind:$commit resolves to an odd digest"
  ref="ghcr.io/nemecec/ruum-$kind@$digest"
  [[ "$ref" =~ $RUUM_APP_IMAGE_RE ]] || die "unexpected $kind image $ref"
  cosign_verify_provenance "$ref" || die "no valid provenance attestation for $ref"
  # The signed image says which commit it was built from, as the controller checks for the
  # server and the edge (a tag moved to an older signed image fails here).
  rev="$(ghcr_revision "$ref")" || die "cannot read the revision label of $ref"
  [[ "$rev" == "$commit" ]] || die "$ref was built from ${rev:-an unknown commit}, not from $commit"
  printf -v "$kind" '%s' "$ref"
done
if [[ -n "$gateway" && -n "$egress" ]]; then
  echo "==> app runtime: $gateway, $egress (provenance and revision checked)" >&2
elif [[ -n "$gateway$egress" ]]; then
  die "only one of ruum-gateway and ruum-egress has the tag $commit; images.yml publishes both (card I-6)"
else
  echo "==> no ruum-gateway or ruum-egress image of $commit (a commit from before card I-6, or the packages are not public): allowed only when the live release has no app runtime, or on a rollback (checked under the deploy lock)" >&2
fi

# The sandbox supervisor of the same commit (backlog I620-1), by digest, for
# runtime.supervisorImage. Missing (a commit from before I620-1, or the package is private):
# empty, and the chart then refuses runtime.kubernetes (the driver stays off).
supervisor=""
rc=0
digest="$(ghcr_tag_lookup "nemecec/ruum-supervisor" "$commit")" || rc=$?
if [[ $rc == 0 ]]; then
  [[ "$digest" =~ ^sha256:[a-f0-9]{64}$ ]] || die "ghcr.io/nemecec/ruum-supervisor:$commit resolves to an odd digest"
  ref="ghcr.io/nemecec/ruum-supervisor@$digest"
  [[ "$ref" =~ $RUUM_SUPERVISOR_IMAGE_RE ]] || die "unexpected supervisor image $ref"
  cosign_verify_provenance "$ref" || die "no valid provenance attestation for $ref"
  rev="$(ghcr_revision "$ref")" || die "cannot read the revision label of $ref"
  [[ "$rev" == "$commit" ]] || die "$ref was built from ${rev:-an unknown commit}, not from $commit"
  supervisor="$ref"
  echo "==> sandbox supervisor: $supervisor (provenance and revision checked)" >&2
elif [[ $rc == 3 ]]; then
  echo "==> no ruum-supervisor image of $commit: runtime.supervisorImage stays empty (the Kubernetes driver cannot be on)" >&2
else
  die "cannot read the tag ghcr.io/nemecec/ruum-supervisor:$commit (a registry or network error); not deploying. Run deploy.sh again later"
fi

tmp="$(mktemp -d "$WORK/deploy.XXXXXX")"
holder="deploy-${commit:0:12}-$(date -u +%Y%m%dT%H%M%SZ)-$$-$RANDOM"
locked=0
cleanup() {
  [[ $locked == 0 ]] || ruum_lock_release "$holder"
  rm -rf "$tmp"
}
trap cleanup EXIT

# 0. The deploy lock, then the live release again (Kimi review of O-25, findings 2 and 3).
kubectl auth can-i update leases.coordination.k8s.io/ruum-deploy -n ruum >/dev/null 2>&1 ||
  die "the deploy controller may not use Leases in ruum; apply the platform first (k8s/apply.sh)"
rc=0
ruum_lock_acquire "$holder" || rc=$?
[[ $rc == 0 ]] || die "not deploying: $([[ $rc == 1 ]] && echo "another deploy runs (wait for it, or for the lease to expire)" || echo "the deploy lock failed")"
locked=1
echo "==> deploy lock ruum/$RUUM_DEPLOY_LOCK_NAME held by $holder" >&2
live="$(kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.commit}' 2>/dev/null || true)"
previous="$(kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.previous}' 2>/dev/null || true)"
[[ "${live:-none}" == "$expect_deployed" ]] ||
  die "the live release is ${live:-none}, not $expect_deployed as deploy.sh checked: another deploy ran in between; run deploy.sh again"
# A release without the app runtime over one with it would delete the gateway and the egress
# proxy (every app offline): only a stated rollback may do that (review of I-6, 2).
live_gateway="$(kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.gateway}' 2>/dev/null || true)"
if [[ -z "$gateway" && -n "$live_gateway" ]]; then
  [[ $rollback != 0 ]] ||
    die "the live release runs the app runtime ($live_gateway), but $commit has no ruum-gateway and ruum-egress images (the tags are missing, or the packages are private again): this deploy would delete the gateway and the egress proxy. Make the packages public, or deploy a commit with both images; only a rollback (--rollback) to a commit from before card I-6 removes the app runtime"
  echo "deploy-chart: rollback to $commit, a release without the app runtime: the gateway and the egress proxy will be removed" >&2
fi
if [[ $rollback != 0 ]]; then
  ruum_rollback_target_ok "$commit" "$previous" "$([[ $rollback == 2 ]] && echo 1 || echo 0)" ||
    die "$commit is not the previous release (${previous:-none recorded}); a plain --rollback goes back one release only (design 12.7). Use --rollback-older on purpose"
  [[ $rollback != 2 || "$commit" == "$previous" ]] || echo "deploy-chart: $RUUM_ROLLBACK_OLDER_WARNING" >&2
fi
# The release before this one, recorded in ruum-release (a redeploy of the live commit keeps it).
if [[ -n "$live" && "$live" != "$commit" ]]; then previous_value="$live"; else previous_value="$previous"; fi
[[ -z "$previous_value" || "$previous_value" =~ $RUUM_COMMIT_RE ]] || previous_value=""

if [[ $backup == 1 ]]; then
  # Review 2 U-3: a release with new migrations gets an on-demand backup first.
  name="pre-deploy-${commit:0:12}-$(date -u +%Y%m%d%H%M)"
  kubectl -n data create -f - >/dev/null <<YAML
apiVersion: postgresql.cnpg.io/v1
kind: Backup
metadata:
  name: $name
  namespace: data
spec:
  cluster: { name: pg }
  method: plugin
  pluginConfiguration:
    name: barman-cloud.cloudnative-pg.io
YAML
  echo "==> on-demand backup $name (new migrations in this release)" >&2
  for _ in $(seq 1 120); do
    phase="$(kubectl -n data get backup "$name" -o jsonpath='{.status.phase}' 2>/dev/null || true)"
    [[ "$phase" == completed ]] && break
    [[ "$phase" == failed ]] && die "the backup failed; not deploying"
    sleep 10
  done
  [[ "$phase" == completed ]] || die "the backup did not finish in 20 minutes; not deploying"
fi
ruum_lock_renew "$holder" || die "lost the deploy lock after the backup; not migrating"

# 2. The migration step (design 12.7, backlog O-25), before the rollout.
kubectl auth can-i create jobs.batch -n ruum >/dev/null 2>&1 ||
  die "the deploy controller may not create Jobs in ruum; apply the platform first (k8s/apply.sh, backlog O-34)"
job="ruum-migrate-${commit:0:12}-$(date -u +%Y%m%d%H%M)"
jq -n --arg server "$server" --arg edge "$edge" --arg commit "$commit" --arg job "$job" '
  { images: { server: $server, edge: $edge }, commit: $commit, migrationJob: true, migrationJobName: $job }
' >"$tmp/job-values.json"
helm template ruum "$STG/charts/ruum" --namespace ruum --values "$tmp/job-values.json" \
  --show-only templates/migrate-job.yaml >"$tmp/job.yaml"
echo "==> migration step $job (ruum-server migrate, image ${server#*@})" >&2
kubectl -n ruum create -f "$tmp/job.yaml" >/dev/null
state=""
for _ in $(seq 1 200); do
  state="$(kubectl -n ruum get job "$job" -o jsonpath='{.status.succeeded}/{.status.failed}' 2>/dev/null || true)"
  [[ "$state" == 1/* || "$state" == */1 ]] && break
  # A missing Secret (ruum-migrate-db before the platform step) never fails the pod; it waits.
  waiting="$(kubectl -n ruum get pods -l "job-name=$job" -o jsonpath='{.items[*].status.containerStatuses[*].state.waiting.reason}' 2>/dev/null || true)"
  if [[ "$waiting" == *CreateContainerConfigError* ]]; then
    kubectl -n ruum delete job "$job" --wait=false >/dev/null 2>&1 || true
    die "the migration step $job cannot start (CreateContainerConfigError: is the Secret ruum/ruum-migrate-db there? Run the platform step, k8s/apply.sh); not rolling out, the old release keeps serving"
  fi
  sleep 5
done
# The controller copies these lines (masked) into the request when the step fails (O-50).
kubectl -n ruum logs "job/$job" --tail 100 2>&1 | sed 's/^/migrate| /' >&2 || true
[[ "$state" == 1/* ]] || die "the migration step $job did not succeed (${state:-no status}); not rolling out, the old release keeps serving"
echo "==> migrations are up to date; rolling update" >&2
ruum_lock_renew "$holder" || die "lost the deploy lock after the migration step; not rolling out (run deploy.sh again)"

# 3. The values as JSON (valid YAML), built by jq from validated strings. values <file> <runtime API
# image>: the runtime API's image is a step of its own (below).
values() {
  jq -n --arg server "$server" --arg edge "$edge" --arg gateway "$gateway" --arg egress "$egress" --arg rtapi "$2" --arg supervisor "$supervisor" --arg commit "$commit" --arg previous "$previous_value" --arg acme "$acme" --arg email "$acme_email" '
    { images: { server: $server, edge: $edge, gateway: $gateway, egress: $egress, runtimeApi: $rtapi }, runtime: { supervisorImage: $supervisor }, commit: $commit, previousCommit: $previous }
    + (if $acme != "" then { acme: ({ issuer: $acme } + (if $email != "" then { email: $email } else {} end)) } else {} end)
  ' >"$1"
}

# --rollback-on-failure is Helm 4's name for --atomic (review 2 U-4): a failed rollout rolls
# the release back by itself (DESIGN 19.1 layer 1). The schema stays: the previous release
# runs on it (design 12.7). --wait waits for the rolling update of ruum-server and the edge.
# On a failure the warning events of ruum go into the output, so the request (which the deployer
# reads; it reads no pod log, backlog O-50) says why the rollout failed, next to helm's error.
# rollout <values file> <what> [<revision>|first]: with a revision (step 3b), a failure also goes
# back from step 3a's revision (where helm's own rollback lands) to that one, the release before
# this deploy, so no new core stays next to the old runtime API after a failed deploy (Kimi review
# 1). "first": a first install, where step 3a is the only earlier revision (the core alone).
rollout() {
  helm upgrade --install ruum "$STG/charts/ruum" --namespace ruum \
    --reset-then-reuse-values \
    --values "$1" \
    --rollback-on-failure --wait --timeout 10m || {
    echo "==> warning events in ruum (the last 30):" >&2
    kubectl -n ruum get events --field-selector type=Warning --sort-by=.lastTimestamp 2>&1 | tail -n 30 >&2 || true
    if [[ "${3:-}" == first ]]; then
      die "helm upgrade ($2) failed (above); on this first install helm goes back to step 3a when its own rollback works: then the core runs and the runtime API does not (calls to ruum.internal fail closed); if helm says its rollback failed, look at helm history ruum and the pods; run deploy.sh again"
    elif [[ -n "${3:-}" ]]; then
      echo "==> back to revision $3 (the release before this deploy)" >&2
      helm rollback ruum "$3" --namespace ruum --wait --timeout 10m ||
        die "helm upgrade ($2) failed (above), and going back to revision $3 failed: the state of ruum is unknown (possibly a mix of the new core, the old runtime API and a partial rollback); look at helm history ruum and the pods, then run deploy.sh --rollback"
      die "helm upgrade ($2) failed (above); the release went back to revision $3, the old release keeps serving"
    fi
    die "helm upgrade ($2) failed (above); the release was rolled back, the old release keeps serving"
  }
}

# The runtime API after the core (card RT-DEPLOY, backlog T-272): a new core with a peer book
# refuses the exchanges of an older runtime API, and a new runtime API needs the core's new
# internal routes. So step 3a rolls out the release with the live runtime API's image (none on the
# first deploy: then only its Service), and step 3b with this commit's (the ruum-gateway image,
# which holds both binaries). Both images were checked: the live one when it was deployed, this
# one above. An odd live record stops here.
live_rtapi="$(kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.runtimeApi}' 2>/dev/null || true)"
[[ -z "$live_rtapi" || "$live_rtapi" =~ $RUUM_APP_IMAGE_RE && "$live_rtapi" == ghcr.io/nemecec/ruum-gateway@* ]] ||
  die "the live release records an odd runtime API image ($live_rtapi); not deploying"
restore=""
if [[ -n "$gateway" && "$live_rtapi" != "$gateway" ]]; then
  # The revision before this deploy: a step 3b that fails goes back to it. Only a release that
  # does not exist yet has none ("first"); any other error stops before step 3a (Kimi review 2).
  if hist="$(helm history ruum --namespace ruum --max 1 -o json 2>"$tmp/history.err")"; then
    restore="$(jq -r '.[-1].revision // empty' <<<"$hist" 2>/dev/null || true)"
    [[ "$restore" =~ ^[0-9]+$ ]] || die "helm history ruum gave no revision; not deploying"
  elif grep -qF 'release: not found' "$tmp/history.err"; then
    restore=first
  else
    die "cannot read helm history ruum ($(head -c 300 "$tmp/history.err")); not deploying"
  fi
  echo "==> step 3a: the core first, next to the live runtime API (${live_rtapi:-none yet})" >&2
  values "$tmp/values-core.json" "$live_rtapi"
  rollout "$tmp/values-core.json" "the core"
  # Without the lock another deploy may run: this one changes nothing more. The core of this
  # commit then runs next to the live runtime API (the pair of step 3a, which the release served).
  ruum_lock_renew "$holder" || die "lost the deploy lock after the core's rollout (step 3a): the new core runs next to the old runtime API ($live_rtapi), ruum-release names this commit with runtimeApi still the old image; run deploy.sh again"
  echo "==> step 3b: the runtime API ($gateway)" >&2
fi
values "$tmp/values.json" "$gateway"
rollout "$tmp/values.json" "the release" "$restore"
kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.commit}{"\n"}'

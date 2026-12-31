#!/usr/bin/env bash
# The platform of staging, in the tools container on the Mac (steps.sh platform). The cluster
# secrets are in the environment (from secrets.env over the container's stdin; the KEK of the
# tenant keys only on file descriptor 3, never in the environment); they become one Kubernetes
# Secret per consumer and namespace (review 1 S-3), through `kubectl apply -f -` on stdin, never
# a file or an argument.
#
#   KUBECONFIG=... DEPLOY_CONTROLLER_COMMIT=<sha of main> k8s/apply.sh <generation> [<restore-from-generation>]
#
# It stops before any change while a deploy runs (the deploy lock ruum/ruum-deploy is held, or a
# release request is Running in the controller): the platform step replaces the controller pod.
# RUUM_APPLY_IGNORE_RUNNING_DEPLOY=yes (steps.sh platform --ignore-running-deploy) skips that
# check, for the admin only.
#
# It also installs the deploy controller (backlog O-34) from the image of DEPLOY_CONTROLLER_COMMIT,
# by digest, after the same provenance check as a deploy (cosign: images.yml on refs/heads/main),
# and checks on the live cluster that the deployer may only write release requests
# (ops/rbac-check.sh live).
set -euo pipefail
# The KEK of the tenant keys comes on file descriptor 3 (steps.sh platform), never in the
# environment, where every child process (kubectl, helm, cosign) would inherit it (Kimi review of
# fix/kek-hsts, finding 1). Read before the first child process; fd 3 is closed at once.
if [[ -n "${STG_RUUM_LOCAL_KEK+x}" ]]; then
  printf 'error: %s\n' "STG_RUUM_LOCAL_KEK is set in the environment; it must come on file descriptor 3 (steps.sh platform)" >&2
  exit 1
fi
# unset first: a caller's export of kek_in or kek_now would survive a plain assignment and hand
# the value to every child (Kimi re-check of fix/kek-hsts, finding 1).
unset kek_in kek_now
kek_in=""
if { : <&3; } 2>/dev/null; then
  IFS= read -r -u 3 kek_in || true
  exec 3<&-
fi
# The gateway's telemetry credential comes on file descriptor 4 (steps.sh platform), never in the
# environment, for the same reason (Kimi review of REPORT-5, finding 1). fd 4 is closed at once.
if [[ -n "${STG_GATEWAY_TELEMETRY_TOKEN+x}" ]]; then
  printf 'error: %s\n' "STG_GATEWAY_TELEMETRY_TOKEN is set in the environment; it must come on file descriptor 4 (steps.sh platform)" >&2
  exit 1
fi
unset gwt_in
gwt_in=""
if { : <&4; } 2>/dev/null; then
  IFS= read -r -u 4 gwt_in || true
  exec 4<&-
fi
# The job scheduler's credential comes on file descriptor 5 (card JOBS-1), as the gateway's on 4.
if [[ -n "${STG_RUNTIME_JOBS_TOKEN+x}" ]]; then
  printf 'error: %s\n' "STG_RUNTIME_JOBS_TOKEN is set in the environment; it must come on file descriptor 5 (steps.sh platform)" >&2
  exit 1
fi
unset jobs_in
jobs_in=""
if { : <&5; } 2>/dev/null; then
  IFS= read -r -u 5 jobs_in || true
  exec 5<&-
fi
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
# shellcheck source=../versions.env
set -a
. "$STG/versions.env"
set +a
generation="${1:?generation (tofu output pg_generation)}"
restore_from="${2:-}"
log() { printf '==> %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
k() { kubectl "$@"; }
# shellcheck source=../ops/image-check.sh
. "$STG/ops/image-check.sh"
# shellcheck source=../ops/deploy-lock.sh
. "$STG/ops/deploy-lock.sh"
# shellcheck source=../ops/secret-readers.sh
. "$STG/ops/secret-readers.sh"
# shellcheck source=apply-data.sh
. "$HERE/apply-data.sh"

# The deploy controller image (backlog O-34), checked before anything changes.
[[ "${DEPLOY_CONTROLLER_COMMIT:-}" =~ $RUUM_COMMIT_RE ]] ||
  die "DEPLOY_CONTROLLER_COMMIT must be a commit of main (40 hex; secrets-push.sh passes it)"
controller_digest="$(ghcr_digest nemecec/ruum-deploy-controller "$DEPLOY_CONTROLLER_COMMIT" || true)"
[[ "$controller_digest" =~ ^sha256:[a-f0-9]{64}$ ]] ||
  die "no image ghcr.io/nemecec/ruum-deploy-controller:$DEPLOY_CONTROLLER_COMMIT (did images.yml publish it? Is the package public?)"
export DEPLOY_CONTROLLER_IMAGE="ghcr.io/nemecec/ruum-deploy-controller@$controller_digest"
[[ "$DEPLOY_CONTROLLER_IMAGE" =~ $RUUM_CONTROLLER_IMAGE_RE ]] || die "unexpected controller image $DEPLOY_CONTROLLER_IMAGE"
cosign_verify_provenance "$DEPLOY_CONTROLLER_IMAGE" ||
  die "no valid provenance attestation (images.yml on refs/heads/main) for $DEPLOY_CONTROLLER_IMAGE"
export DEPLOY_CONTROLLER_COMMIT
log "deploy controller $DEPLOY_CONTROLLER_IMAGE (commit $DEPLOY_CONTROLLER_COMMIT, provenance checked)"

for n in SCW_BACKUP_ACCESS_KEY SCW_BACKUP_SECRET_KEY HETZNER_S3_ACCESS_KEY HETZNER_S3_SECRET_KEY \
  STG_ZITADEL_MASTERKEY STG_PG_RUUM_PASSWORD STG_PG_RUUM_APP_PASSWORD STG_PG_ZITADEL_PASSWORD STG_PG_SPICEDB_PASSWORD \
  STG_SPICEDB_PRESHARED_KEY STG_RUUM_TOKEN_SIGNING_KEY STG_RUUM_CONTENT_SIGNING_KEY \
  STG_RCLONE_CRYPT_PASSWORD STG_RCLONE_CRYPT_SALT STG_ALLOWED_EMAILS \
  SCW_DEFAULT_PROJECT_ID SCW_SMTP_SECRET_KEY \
  STG_PG_RUUM_GATEWAY_PASSWORD STG_GATEWAY_TOKEN_KEY STG_EGRESS_CONTROL_TOKEN STG_EGRESS_CONTROL_CA STG_EGRESS_CONTROL_PROXY STG_EGRESS_CONTROL_CLIENT STG_EGRESS_DENY STG_RUUM_WORKLOAD_TOKEN_KEY; do
  [[ -n "${!n:-}" ]] || die "$n is missing (secrets-push.sh sends it; steps.sh platform computes STG_EGRESS_DENY)"
done
# EGRESS_DENY of the egress proxy: comma-separated addresses or CIDR prefixes, nothing else.
[[ "$STG_EGRESS_DENY" =~ ^[0-9a-fA-F.:/,]+$ ]] || die "STG_EGRESS_DENY is not a list of addresses and prefixes"

# secret NAMESPACE NAME [TYPE]: KEY=value lines on stdin -> a Secret, applied without a file.
secret() {
  local ns="$1" name="$2" type="${3:-generic}"
  k create secret "$type" "$name" -n "$ns" --from-env-file=/dev/stdin --dry-run=client -o yaml |
    k apply -f - >/dev/null
  log "secret $ns/$name"
}

# Right after the bootstrap the API server refuses connections, and then the nodes register one by
# one; `kubectl wait --all` fails at once on the first and passes on a partial list. So: retry
# until the API answers, NODE_COUNT nodes exist, and every one is Ready (15 minutes at most).
log "waiting for the API server and $NODE_COUNT Ready nodes"
deadline=$(( $(date +%s) + 900 ))
while :; do
  ready="$(k get nodes --request-timeout=10s --no-headers 2>/dev/null |
    awk '$2 == "Ready" { r++ } END { printf "%d/%d", r, NR }')" || ready="0/0"
  [[ "$ready" == "$NODE_COUNT/$NODE_COUNT" ]] && break
  (( $(date +%s) < deadline )) || die "after 15 minutes $ready nodes are Ready (want $NODE_COUNT/$NODE_COUNT)"
  log "  nodes Ready: $ready; retry in 10 s"
  sleep 10
done

# No platform step while a deploy runs (review of O-34, change 3): the step replaces the
# controller pod, and a deploy cut in the middle of helm upgrade leaves the release
# pending-upgrade and the deploy lock held. The Lease can only be written by the controller; a
# Running request counts while it is younger than one deploy can last (5 minutes of waiting and the time that
# the controller's pod has to stop, tests/platform-safe.sh compares them; the deployer can create
# a request that looks Running, so an old one does not block the step forever).
running_deploy() {
  local now lease until
  now="$(date -u +%s)"
  if lease="$(ruum_lock_read)"; then
    until="$(ruum_lock_expiry "$lease" 2>/dev/null || echo 0)"
    if [[ "$until" =~ ^[0-9]+$ ]] && (( until > now )); then
      printf 'the deploy lock ruum/ruum-deploy is held by %s\n' "$(jq -r '.spec.holderIdentity' <<<"$lease" | LC_ALL=C tr -cd 'A-Za-z0-9._:/@-' | cut -c1-120)"
      return 0
    fi
  fi
  k -n ruum-deploy get configmaps -l ruum.space/release-request=true -o json 2>/dev/null |
    jq -r --argjson now "$now" '.items[]
      | select(.metadata.annotations["ruum.space/phase"] == "Running")
      | select((.metadata.creationTimestamp | fromdateiso8601) > $now - 4620)
      | "the release request \(.metadata.name) is Running"' 2>/dev/null | head -1 | grep . && return 0
  return 1
}
if [[ "${RUUM_APPLY_IGNORE_RUNNING_DEPLOY:-}" == yes ]]; then
  log "not checking for a running deploy (RUUM_APPLY_IGNORE_RUNNING_DEPLOY=yes)"
elif why="$(running_deploy)"; then
  die "a deploy runs now ($why). Wait for it (deploy/staging/status.sh), or, admin only, pass --ignore-running-deploy to the platform step"
fi

data_cluster_check
log "namespaces, network policy engine, local-path storage"
k apply -f "$HERE/manifests/namespaces.yaml" >/dev/null
k apply -f "$HERE/manifests/kube-network-policies.yaml" >/dev/null
k apply -f "$HERE/manifests/local-path-storage.yaml" >/dev/null
k -n kube-system rollout status ds/kube-network-policies --timeout=5m >/dev/null
# The runtime class of app sandboxes (card I-6) only when every node runs the gVisor extension
# (ops/upgrade-talos.sh with the schematic of versions.env, before this step).
log "the gVisor extension on every node, then the runtime class gvisor (card I-6)"
bash "$STG/ops/gvisor-check.sh" --class-only >&2 ||
  die "not every node runs the Talos extension gvisor: run deploy/staging/tool.sh bash deploy/staging/ops/upgrade-talos.sh first (README \"The app runtime\")"
k apply -f "$HERE/manifests/runtimeclass.yaml" >/dev/null
# Every pod of ruum-apps in gVisor, without a token (backlog S-83), and every Secret there an
# instance Secret (Kimi run 15 I6-1 finding 4), before anything can make one.
log "the admission rules of ruum-apps: gVisor only, instance Secrets only (backlog S-83, I6-1)"
k apply -f "$HERE/manifests/apps-admission.yaml" >/dev/null
# The build pods of the Kubernetes builder (card I6-13): their shape, and no Secret in ruum-builds.
log "the admission rules of ruum-builds: the build pod's shape only, no Secret (card I6-13)"
k apply -f "$HERE/manifests/builds-admission.yaml" >/dev/null

log "secrets, one per consumer"
# CNPG: the backup writer key only (object read/write, no delete; review 1 B-3).
printf 'ACCESS_KEY_ID=%s\nACCESS_SECRET_KEY=%s\n' "$SCW_BACKUP_ACCESS_KEY" "$SCW_BACKUP_SECRET_KEY" | secret data pg-backup-s3
# ruum owns the database ruum (the migration Job); ruum_app serves (no DDL; Kimi review of O-25).
for role in ruum ruum_app ruum_gateway zitadel spicedb; do
  var="STG_PG_${role^^}_PASSWORD"
  printf 'username=%s\npassword=%s\n' "$role" "${!var}" |
    k create secret generic "pg-role-${role//_/-}" -n data --type=kubernetes.io/basic-auth --from-env-file=/dev/stdin --dry-run=client -o yaml |
    k label --local -f - cnpg.io/reload=true -o yaml | k apply -f - >/dev/null
  log "secret data/pg-role-${role//_/-}"
done
printf 'masterkey=%s\n' "$STG_ZITADEL_MASTERKEY" | secret auth zitadel-masterkey
printf 'dsn=postgres://zitadel:%s@pg-rw.data.svc.cluster.local:5432/zitadel?sslmode=verify-full&sslrootcert=/db-ssl-ca-crt/ca.crt\n' \
  "$STG_PG_ZITADEL_PASSWORD" | secret auth zitadel-db
# Zitadel's SMTP login at Scaleway Transactional Email (backlog O-20): the user is the project
# ID, the password the secret key of the IAM application ruum-staging-smtp (permission
# TransactionalEmailEmailSmtpCreate only), never the agents' full Scaleway key.
printf 'user=%s\npassword=%s\n' "$SCW_DEFAULT_PROJECT_ID" "$SCW_SMTP_SECRET_KEY" | secret auth zitadel-smtp
printf 'preshared-key=%s\ndatastore-uri=postgres://spicedb:%s@pg-rw.data.svc.cluster.local:5432/spicedb?sslmode=verify-full&sslrootcert=/pg-ca/ca.crt\n' \
  "$STG_SPICEDB_PRESHARED_KEY" "$STG_PG_SPICEDB_PASSWORD" | secret authz spicedb
{
  printf 'HETZNER_ACCESS_KEY_ID=%s\nHETZNER_SECRET_ACCESS_KEY=%s\n' "$HETZNER_S3_ACCESS_KEY" "$HETZNER_S3_SECRET_KEY"
  printf 'SCW_ACCESS_KEY_ID=%s\nSCW_SECRET_ACCESS_KEY=%s\n' "$SCW_BACKUP_ACCESS_KEY" "$SCW_BACKUP_SECRET_KEY"
  printf 'CRYPT_PASSWORD=%s\nCRYPT_SALT=%s\n' "$STG_RCLONE_CRYPT_PASSWORD" "$STG_RCLONE_CRYPT_SALT"
} | secret ops blob-copy
# ruum/ruum-migrate-db and ruum/ruum-server-env: after the grants of ruum_app (below).

data_cluster_secrets
# `helmfile sync`, not `apply`: apply needs the helm-diff plugin, which the tools image does not
# carry (every tool there is pinned by SHA-256; a plugin would be one more download).
# NATS left the platform (card O-NATS): its workload goes before the platform chart drops the
# network policies of its namespace. The volume stays (ops/nats-remove.sh volume, by hand).
bash "$STG/ops/nats-remove.sh" workload >&2 || die "could not remove the NATS workload (ops/nats-remove.sh); run the platform step again"
log "platform charts (helmfile)"
# The registry's node sources: one /32 per node from its pod range (registry-node-sources.jq),
# so the nodes' containerd reaches the registry across nodes; never the whole pod range. Before
# the first helmfile call: helmfile renders the whole file (requiredEnv) for every selector.
REGISTRY_NODE_SOURCES="$(k get nodes -o json | jq -ce -f "$HERE/registry-node-sources.jq")" ||
  die "cannot derive the registry's node sources from the nodes' spec.podCIDR (registry-node-sources.jq)"
export REGISTRY_NODE_SOURCES
log "registry node sources: $REGISTRY_NODE_SOURCES"
export PG_GENERATION="$generation" PG_RESTORE_FROM="$restore_from"
export ZITADEL_PAT_EXPIRY
ZITADEL_PAT_EXPIRY="$(date -u -d '+90 days' +%Y-%m-%dT00:00:00Z)"
# The CNPG CA must exist in the client namespaces before SpiceDB and Zitadel start; the
# cluster makes it, so the first pass installs the operators and the cluster, then copies it.
helmfile --file "$HERE/helmfile.yaml.gotmpl" --selector name=cert-manager --selector name=cnpg \
  --selector name=barman-cloud sync
helmfile --file "$HERE/helmfile.yaml.gotmpl" --selector name=platform sync --skip-deps
log "waiting for the CNPG cluster pg"
k -n data wait --for=condition=Ready cluster/pg --timeout=20m >/dev/null
for ns in authz auth ruum; do
  k -n data get secret pg-ca -o jsonpath='{.data.ca\.crt}' | base64 -d |
    k create secret generic pg-ca -n "$ns" --from-file=ca.crt=/dev/stdin --dry-run=client -o yaml |
    k apply -f - >/dev/null
  log "secret $ns/pg-ca (CNPG CA)"
done
# The database roles of ruum (Kimi review of O-25, findings 1 and 5): the serving pods log in as
# ruum_app (data rights only, read-only on _sqlx_migrations); only the migration Job logs in as
# the owner ruum, with the DSN in its own Secret ruum/ruum-migrate-db that the serving pods do not
# mount. CNPG makes the role (managed roles, charts/platform cnpg.yaml); the grants run here, as
# the superuser over the primary's local socket, on every platform step (idempotent). The Secret
# of the serving pods changes only after the grants, so a pod that restarts in between still
# logs in with a role that has its rights.
log "database role ruum_app: grants (k8s/sql/ruum-runtime-grants.sql)"
primary="$(k -n data get cluster pg -o jsonpath='{.status.currentPrimary}')"
[[ "$primary" =~ ^pg-[0-9]+$ ]] || die "no CNPG primary for cluster pg (got '${primary}')"
for _ in $(seq 1 60); do
  [[ "$(k -n data exec "$primary" -c postgres -- psql -tAq -d ruum -c "select 1 from pg_roles where rolname = 'ruum_app'" 2>/dev/null)" == 1 ]] && break
  sleep 5
done
[[ "$(k -n data exec "$primary" -c postgres -- psql -tAq -d ruum -c "select 1 from pg_roles where rolname = 'ruum_app'" 2>/dev/null)" == 1 ]] ||
  die "CNPG did not make the role ruum_app in 5 minutes (managed roles of cluster pg)"
k -n data exec -i "$primary" -c postgres -- psql -q -d ruum -f - <"$HERE/sql/ruum-runtime-grants.sql" >/dev/null ||
  die "the grants of ruum_app failed (k8s/sql/ruum-runtime-grants.sql)"
# The owner's DSN: only the migration Job reads it (charts/ruum migrate-job.yaml).
printf 'DATABASE_URL=postgres://ruum:%s@pg-rw.data.svc.cluster.local:5432/ruum?sslmode=verify-full&sslrootcert=/pg-ca/ca.crt\n' "$STG_PG_RUUM_PASSWORD" |
  secret ruum ruum-migrate-db
# Everything the serving pods read; the DSN is ruum_app's.
{
  printf 'DATABASE_URL=postgres://ruum_app:%s@pg-rw.data.svc.cluster.local:5432/ruum?sslmode=verify-full&sslrootcert=/pg-ca/ca.crt\n' "$STG_PG_RUUM_APP_PASSWORD"
  printf 'RUUM_S3_ACCESS_KEY_ID=%s\nRUUM_S3_SECRET_ACCESS_KEY=%s\n' "$HETZNER_S3_ACCESS_KEY" "$HETZNER_S3_SECRET_KEY"
  printf 'RUUM_SPICEDB_PRESHARED_KEY=%s\n' "$STG_SPICEDB_PRESHARED_KEY"
  printf 'RUUM_TOKEN_SIGNING_KEY=%s\nRUUM_CONTENT_SIGNING_KEY=%s\n' "$STG_RUUM_TOKEN_SIGNING_KEY" "$STG_RUUM_CONTENT_SIGNING_KEY"
  # The sign-up allow-list (review 1 B-5). The server is closed when it is set.
  printf 'RUUM_SIGNUP_ALLOWED_EMAILS=%s\n' "$STG_ALLOWED_EMAILS"
  [[ -z "${STG_ALLOWED_UNVERIFIED_EMAILS:-}" ]] || printf 'RUUM_SIGNUP_ALLOWED_UNVERIFIED_EMAILS=%s\n' "$STG_ALLOWED_UNVERIFIED_EMAILS"
  # The platform admins of the admin console (card ADMIN-1): <issuer>#<subject> entries of the
  # identities that may approve public apps and custom domains. Unset: nobody.
  [[ -z "${STG_PLATFORM_ADMINS:-}" ]] || printf 'RUUM_PLATFORM_ADMINS=%s\n' "$STG_PLATFORM_ADMINS"
} | secret ruum ruum-server-env

# The app runtime (card I-6). The gateway's role may only execute ruum_app_host_lookup; the grants
# run before its DSN is written, and the file fails when the role can do more.
log "database role ruum_gateway: grants (k8s/sql/ruum-gateway-grants.sql)"
for _ in $(seq 1 60); do
  [[ "$(k -n data exec "$primary" -c postgres -- psql -tAq -d ruum -c "select 1 from pg_roles where rolname = 'ruum_gateway'" 2>/dev/null)" == 1 ]] && break
  sleep 5
done
k -n data exec -i "$primary" -c postgres -- psql -q -d ruum -f - <"$HERE/sql/ruum-gateway-grants.sql" >/dev/null ||
  die "the grants of ruum_gateway failed (k8s/sql/ruum-gateway-grants.sql)"
# The runtime API's key sets and the rotation of their keys (card RT-DEPLOY; card RT-SEC, backlog
# T-276), before any Secret with a signing key is written. The ConfigMap ruum/ruum-runtime-api-jwks
# holds the public key sets the runtime API checks tokens with: the workload key's (the seed
# STG_RUUM_WORKLOAD_TOKEN_KEY: ruum-server signs workload and delegated tokens with it) and the
# gateway's user-token key's (STG_GATEWAY_TOKEN_KEY: ruum-gateway and ruum-server sign with it);
# public values only, made by k8s/ed25519-jwks.sh from the seeds on its stdin. The runtime API
# reads both files again every 10 s (crates/ruum-runtime-api/src/keys.rs), so a new key needs no
# restart there. A new seed in the settings is a rotation (k8s/jwks-rotate.sh), in this order:
#   1. the ConfigMap gets the new key next to the key that signs now (the live Secret's);
#   2. this step waits until every runtime API process and every ruum-server process (the core
#      checks workload tokens a second time) logged the new kid ("the key sets are loaded", at each
#      change and every 5 minutes): the new key is accepted before anything signs with it. For a
#      user-token key it waits for the line "the app key set is loaded" of every ruum-server
#      process, and then SANDBOX_KEY_WAIT_SECONDS more: each running sandbox asks for the key set
#      every 30 s, and its app checks its visitors with it (card APP-KEYS);
#   3. the Secrets get the new seed (below), and ruum-server (and ruum-gateway, for the user-token
#      key) restart, so they sign with it; tokens of the old key still pass until they
#      expire. A later rotation drops that key, but only once the signers have run with the newer
#      key for longer than a token lives (signers_settled): until then every published key stays.
# A runtime API that does not log the new kid within 5 minutes stops the step before step 3: the
# old key keeps signing, nothing is half-changed; run the platform step again.
# Required: secrets-push.sh refuses to run without STG_RUUM_WORKLOAD_TOKEN_KEY.
[[ -n "${STG_RUUM_WORKLOAD_TOKEN_KEY:-}" ]] || die "STG_RUUM_WORKLOAD_TOKEN_KEY is missing (deploy/staging/secrets-init.sh makes it, then secrets-push.sh platform)"
[[ "$STG_RUUM_WORKLOAD_TOKEN_KEY" =~ ^[A-Za-z0-9_-]{43}$ ]] || die "STG_RUUM_WORKLOAD_TOKEN_KEY is not the base64url of 32 bytes"
# signing_jwks <secret>: the public key set of the seed in the key token-key of a live Secret of
# ruum (empty without the Secret). The seed goes from the Secret to openssl through pipes only.
signing_jwks() {
  local doc
  doc="$(k -n ruum get secret "$1" --ignore-not-found -o json)" || die "cannot read the Secret ruum/$1"
  [[ -n "$doc" ]] || return 0
  # Pipes, not here-strings: bash may keep a here-string in a temporary file (printf is a builtin).
  # Only an absent Secret means "no signer yet": an existing one that cannot be read stops the step.
  printf '%s' "$doc" | jq -e '(.data["token-key"] | type) == "string" and .data["token-key"] != ""' >/dev/null 2>&1 ||
    die "the Secret ruum/$1 exists but has no readable token-key; the signing keys did not change"
  printf '%s' "$doc" | jq -r '.data["token-key"]' | base64 -d | bash "$HERE/ed25519-jwks.sh" ||
    die "cannot derive the key set of the Secret ruum/$1"
}
# The lock of the key sets, the signing Secrets and the restarts below (Kimi review 2 of RT-SEC,
# finding 2): two platform steps at once could publish over each other's key set between the wait
# and the signing Secret. One Lease ruum/ruum-key-rotation, with the functions of the deploy lock
# (ops/deploy-lock.sh), from before the first read to after the last restart; renewed right before
# every write, so a step that lost it stops there. A step that ends early releases it; one that
# was killed blocks the next for 15 minutes.
rotation_lock() { RUUM_DEPLOY_LOCK_NAME=ruum-key-rotation RUUM_DEPLOY_LOCK_SECONDS=900 "$@"; }
hold_rotation_lock() {
  rotation_lock ruum_lock_renew "$rotation_holder" ||
    die "lost the key rotation lock (Lease ruum/ruum-key-rotation); run the platform step again when no other one runs"
}
# pods_lack <app> <line> <kid>...: prints what is missing until each pod of the app accepts each kid.
# Every pod that is not finished (Pending ones too: one may have mounted the ConfigMap before step
# 1) must be Ready, and its newest log line with the text <line> must name each kid (its current
# sets hold the keys; an older line does not count). A read error or a pod without a proper name
# or phase stops the step.
pods_lack() {
  local app="$1" line="$2" pods p ready loaded kid
  shift 2
  pods="$(k -n ruum get pods -l "app=$app" -o json)" ||
    die "cannot list the pods of $app; the old keys keep signing"
  pods="$(printf '%s' "$pods" | jq -r '
    if (.items | type) == "array" and all(.items[]; (.status.phase | type) == "string" and .status.phase != ""
      and (.metadata.name | type) == "string" and (.metadata.name | test("\\A[a-z0-9]([a-z0-9.-]*[a-z0-9])?\\z")))
    then .items[] | select(.status.phase != "Succeeded" and .status.phase != "Failed") | .metadata.name
    else error("odd pod list") end')" ||
    die "cannot read the pods of $app; the old keys keep signing"
  [[ -n "$pods" ]] || printf ' (no pod of deployment/%s yet)' "$app"
  for p in $pods; do
    ready="$(k -n ruum get pod "$p" -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}')" || ready=""
    [[ "$ready" == True ]] || { printf ' %s:not-ready' "$p"; continue; }
    loaded="$(k -n ruum logs "$p" --since=15m 2>/dev/null | grep -F -- "$line" | tail -n 1)" || loaded=""
    for kid in "$@"; do grep -qF -- "$kid" <<<"$loaded" || printf ' %s:%s' "$p" "$kid"; done
  done
}
# runtime_api_lacks <w:kid or u:kid>...: prints what is missing until the runtime API accepts each
# kid (w: the workload key, u: the user-token key) and the core each kid it uses; nothing when
# they do. The core uses a user-token key for the sandboxes only when its Deployment has the volume
# app-user-published (a release before card APP-KEYS has not). Without the Deployment
# ruum-runtime-api only the core counts: it can run first (ops/deploy-chart.sh), and it already
# checks workload tokens and gives the sandboxes the user-token keys. A core without the volumes,
# or no core at all, lacks nothing.
runtime_api_lacks() {
  local dep kid all=() workload=() user=()
  for kid in "$@"; do
    all+=("${kid#[wu]:}")
    [[ "$kid" != w:* ]] || workload+=("${kid#w:}")
    [[ "$kid" != u:* ]] || user+=("${kid#u:}")
  done
  dep="$(k -n ruum get deployment ruum-runtime-api --ignore-not-found -o name)" ||
    die "cannot read the Deployment ruum/ruum-runtime-api; the old keys keep signing"
  [[ -z "$dep" ]] || pods_lack ruum-runtime-api 'the key sets are loaded' "${all[@]}"
  [[ ${#workload[@]} -gt 0 || ${#user[@]} -gt 0 ]] || return 0
  dep="$(k -n ruum get deployment ruum-server --ignore-not-found -o json)" ||
    die "cannot read the Deployment ruum/ruum-server; the old keys keep signing"
  [[ -n "$dep" ]] || return 0
  dep="$(printf '%s' "$dep" | jq -r '
    .spec.template.spec
    | if type != "object" then error("no pod template") elif has("volumes") then .volumes else [] end
    | if type == "array" and all(.[]; type == "object" and (.name | type) == "string" and .name != "") then "\(any(.[]; .name == "workload-key")) \(any(.[]; .name == "app-user-published"))" else error("odd volumes") end')" ||
    die "cannot read the Deployment ruum/ruum-server; the old keys keep signing"
  case "$dep" in
    'true true' | 'true false' | 'false true' | 'false false') ;;
    *) die "the Deployment ruum/ruum-server is not readable; the old keys keep signing" ;;
  esac
  [[ "$dep" != 'true '* || ${#workload[@]} -eq 0 ]] || pods_lack ruum-server 'the key sets are loaded' "${workload[@]}"
  [[ "$dep" != *' true' || ${#user[@]} -eq 0 ]] || pods_lack ruum-server 'the app key set is loaded' "${user[@]}"
}
# wait_sandbox_keys <kid>...: after every server has a new user-token key, the time in which every
# running sandbox gets it (card APP-KEYS): the supervisor asks every 30 s and tries for 30 s
# (crates/ruum-runtime/supervisor), and the SDK reads the file every 5 s. A bounded wait, not an
# acknowledgment of each sandbox: an app can fill or change its own key folder, so one tenant's app
# could stop every key rotation of the platform. A sandbox that missed it gets the key at a later
# poll; the old key stays in the set, so only its own visitors' new tokens wait. Nothing to wait for
# without a new user-token key, or with a core that gives the sandboxes no keys.
wait_sandbox_keys() {
  local dep
  [[ " $*" == *" u:"* ]] || return 0
  dep="$(k -n ruum get deployment ruum-server --ignore-not-found -o json)" ||
    die "cannot read the Deployment ruum/ruum-server; the old keys keep signing"
  [[ -n "$dep" ]] || return 0
  dep="$(printf '%s' "$dep" | jq -r '.spec.template.spec.volumes // [] | any(.[]; .name == "app-user-published")')" ||
    die "cannot read the Deployment ruum/ruum-server; the old keys keep signing"
  [[ "$dep" == true ]] || return 0
  log "  waiting ${SANDBOX_KEY_WAIT_SECONDS:-90} s until every running sandbox has the new user-token key"
  sleep "${SANDBOX_KEY_WAIT_SECONDS:-90}"
}
# signers_settled: whether every signer has run with its key for longer than a token lives (15
# minutes, WORKLOAD_TOKEN_LIFETIME, and 5 for the drain and the clocks; annotation
# ruum.space/signing-since, written with signing-kids). Until then tokens of an older key may still
# be valid, so no published key is dropped (independent Kimi review of RT-SEC, finding 3). An
# existing Deployment without the record is not settled.
signers_settled() {
  local d doc since
  for d in ruum-server ruum-gateway; do
    doc="$(k -n ruum get deployment "$d" --ignore-not-found -o json)" || die "cannot read deployment/$d; the old keys keep signing"
    [[ -n "$doc" ]] || continue
    since="$(printf '%s' "$doc" | jq -r '.metadata.annotations["ruum.space/signing-since"] // ""')" || die "cannot read deployment/$d"
    [[ "$since" =~ ^[0-9]{1,12}$ ]] && (( $(date -u +%s) - since >= 1200 )) || return 1
  done
}
# wait_runtime_api_kids <kid>...: waits until runtime_api_lacks names nothing for the kids.
wait_runtime_api_kids() {
  local deadline=$(( $(date +%s) + ${APPLY_KEY_WAIT_SECONDS:-300} )) missing
  while :; do
    missing="$(runtime_api_lacks "$@")" || exit 1
    [[ -z "$missing" ]] && return 0
    (( $(date +%s) < deadline )) ||
      die "the runtime API or the core did not load the key within 5 minutes (missing:$missing); the signing keys did not change; run the platform step again"
    log "  waiting for the runtime API and the core to load the key (missing:$missing)"
    sleep "${APPLY_KEY_WAIT_PAUSE:-10}"
  done
}
# restart_signers <kids of ruum-server> <kids of ruum-gateway>: restarts each signer that is not
# known to run with these kids. Its Deployment records the kids its pods run with (annotation
# ruum.space/signing-kids, written only after its restart finished), so a step that stopped
# between the Secret and the end of the restart restarts it at the next run. A Deployment without
# the record restarts too: nothing proves which key its pods read (Kimi review 2, finding 1).
restart_signers() {
  local pair d want doc have
  for pair in "ruum-server|$1" "ruum-gateway|$2"; do
    d="${pair%%|*}" want="${pair#*|}"
    doc="$(k -n ruum get deployment "$d" --ignore-not-found -o json)" || die "cannot read deployment/$d; the restart with the new key did not run"
    [[ -n "$doc" ]] || continue
    have="$(printf '%s' "$doc" | jq -r '.metadata.annotations["ruum.space/signing-kids"] // ""')" || die "cannot read deployment/$d"
    [[ "$have" != "$want" ]] || continue
    hold_rotation_lock
    k -n ruum rollout restart "deployment/$d" >/dev/null || die "cannot restart deployment/$d with the new key; run the platform step again"
    k -n ruum rollout status "deployment/$d" --timeout=10m >/dev/null ||
      die "deployment/$d did not finish its restart with the new key in 10 minutes; look at its pods, then run the platform step again"
    hold_rotation_lock
    k -n ruum annotate "deployment/$d" --overwrite "ruum.space/signing-since=$(date -u +%s)" "ruum.space/signing-kids=$want" >/dev/null || die "cannot record the signing kids of deployment/$d; run the platform step again"
    log "deployment/$d restarted: it signs with the key of its Secret"
  done
}
rotation_holder="platform-$(date -u +%s)-$$-$RANDOM$RANDOM"
rotation_lock ruum_lock_acquire "$rotation_holder" ||
  die "another platform step holds the key rotation lock (Lease ruum/ruum-key-rotation), or it cannot be taken; run the platform step again when that one ended"
trap 'rotation_lock ruum_lock_release "$rotation_holder"' EXIT
new_workload_jwks="$(printf '%s' "$STG_RUUM_WORKLOAD_TOKEN_KEY" | bash "$HERE/ed25519-jwks.sh")" || die "cannot derive the workload key set"
new_user_jwks="$(printf '%s' "$STG_GATEWAY_TOKEN_KEY" | bash "$HERE/ed25519-jwks.sh")" || die "cannot derive the gateway's user key set"
live_jwks="$(k -n ruum get configmap ruum-runtime-api-jwks --ignore-not-found -o json)" || die "cannot read the ConfigMap ruum/ruum-runtime-api-jwks"
# Only an absent ConfigMap means "no key published yet". In an existing one both sets must be there
# (k8s/jwks-rotate.sh checks their keys): a key that cannot be read is never dropped.
live_workload_jwks="" live_user_jwks=""
if [[ -n "$live_jwks" ]]; then
  jq -e '[.data["workload.json"], .data["user.json"]] | all(.[]; type == "string" and . != "")' <<<"$live_jwks" >/dev/null 2>&1 ||
    die "the ConfigMap ruum/ruum-runtime-api-jwks exists but does not hold both key sets; nothing changed"
  live_workload_jwks="$(jq -r '.data["workload.json"]' <<<"$live_jwks")" || die "the ConfigMap ruum/ruum-runtime-api-jwks is not readable"
  live_user_jwks="$(jq -r '.data["user.json"]' <<<"$live_jwks")" || die "the ConfigMap ruum/ruum-runtime-api-jwks is not readable"
fi
signing_workload_jwks="$(signing_jwks ruum-workload-token-key)" || exit 1
signing_user_jwks="$(signing_jwks ruum-gateway)" || exit 1
# make_sets [keep]: the two sets to publish (k8s/jwks-rotate.sh).
make_sets() {
  workload_rot="$(bash "$HERE/jwks-rotate.sh" "$new_workload_jwks" "$live_workload_jwks" "$signing_workload_jwks" "${1:-}")" ||
    die "cannot make the workload key set (k8s/jwks-rotate.sh)"
  user_rot="$(bash "$HERE/jwks-rotate.sh" "$new_user_jwks" "$live_user_jwks" "$signing_user_jwks" "${1:-}")" ||
    die "cannot make the gateway's user key set (k8s/jwks-rotate.sh)"
}
# Now only for what rotates; the sets to publish are made after the restarts below.
make_sets
rotated_kids=()
[[ "$(jq -r '.rotating' <<<"$workload_rot")" == true ]] && rotated_kids+=("w:$(jq -r '.kid' <<<"$workload_rot")")
[[ "$(jq -r '.rotating' <<<"$user_rot")" == true ]] && rotated_kids+=("u:$(jq -r '.kid' <<<"$user_rot")")
# Before step 1: the signers run with the keys of the live Secrets, once the runtime API accepts
# those. This finishes a rotation that stopped after its Secret was written, before a next one
# drops the older key. A rotation waits for it; any other step leaves the signers alone while the
# runtime API does not name the keys (a release before card RT-SEC never does), and a later step
# does it.
if [[ -n "$signing_workload_jwks" && -n "$signing_user_jwks" ]]; then
  signing_user_kid="$(jq -r '.keys[0].kid' <<<"$signing_user_jwks")" || die "the signing user key set is not readable"
  signing_workload_kid="$(jq -r '.keys[0].kid' <<<"$signing_workload_jwks")" || die "the signing workload key set is not readable"
  [[ ${#rotated_kids[@]} -eq 0 ]] || wait_runtime_api_kids "w:$signing_workload_kid" "u:$signing_user_kid"
  lacks="$(runtime_api_lacks "w:$signing_workload_kid" "u:$signing_user_kid")" || exit 1
  if [[ -z "$lacks" ]]; then
    restart_signers "w:$signing_workload_kid u:$signing_user_kid" "u:$signing_user_kid"
  elif [[ ${#rotated_kids[@]} -gt 0 ]]; then
    die "the runtime API no longer accepts the signing keys (missing:$lacks); the signing keys did not change; run the platform step again"
  else
    log "the runtime API does not name the signing keys yet (missing:$lacks): the signers' keys are checked at the next platform step"
  fi
  unset signing_user_kid signing_workload_kid lacks
fi
# The sets to publish, after the restarts above, which count as new: with settled signers the older
# keys go, else every key stays (and a rotation that needs more than 4 stops here, before any change).
if signers_settled; then make_sets; else make_sets keep; fi
hold_rotation_lock
# Step 1.
k -n ruum create configmap ruum-runtime-api-jwks \
  --from-literal="workload.json=$(jq -c '.jwks' <<<"$workload_rot")" --from-literal="user.json=$(jq -c '.jwks' <<<"$user_rot")" \
  --dry-run=client -o yaml | k apply -f - >/dev/null
log "configmap ruum/ruum-runtime-api-jwks (public keys only)"
# Step 2.
if [[ ${#rotated_kids[@]} -gt 0 ]]; then
  log "key rotation: waiting until the runtime API and the core accept the new key(s) before they sign"
  wait_runtime_api_kids "${rotated_kids[@]}"
  wait_sandbox_keys "${rotated_kids[@]}"
  log "the runtime API and the core accept the new key(s)"
fi
unset new_workload_jwks new_user_jwks live_jwks live_workload_jwks live_user_jwks signing_workload_jwks signing_user_jwks
# The gateway: its DSN and the user-token key (an Ed25519 seed, base64url; a file in the pod).
hold_rotation_lock
printf 'database-url=postgres://ruum_gateway:%s@pg-rw.data.svc.cluster.local:5432/ruum?sslmode=verify-full&sslrootcert=/pg-ca/ca.crt\ntoken-key=%s\n' \
  "$STG_PG_RUUM_GATEWAY_PASSWORD" "$STG_GATEWAY_TOKEN_KEY" | secret ruum ruum-gateway
# The gateway's credential for the core's internal browser-telemetry and report routes (card
# REPORT-5, backlog O-65): one file in the gateway pods (RUUM_GATEWAY_TELEMETRY_TOKEN_FILE) and the
# same file in the server pods (the server's RUUM_GATEWAY_TELEMETRY_TOKEN_FILE checks it). Without
# it the gateway's report calls fail closed ("no gateway credential for reports"). It does not
# turn the report widget on: that is reports.widgetEnabled of charts/ruum (decision P-204). The
# value came on fd 4 (gwt_in, above); printf is a builtin, so it is in no argument list.
[[ -n "$gwt_in" ]] ||
  die "STG_GATEWAY_TELEMETRY_TOKEN did not come on file descriptor 4 (deploy/staging/secrets-init.sh makes it; secrets-push.sh platform sends it)"
[[ "$gwt_in" =~ ^[A-Za-z0-9]{32,128}$ ]] ||
  die "STG_GATEWAY_TELEMETRY_TOKEN is not 32 to 128 letters and digits (deploy/staging/secrets-init.sh makes it)"
printf 'token=%s\n' "$gwt_in" | secret ruum ruum-gateway-telemetry
unset gwt_in
# The credential of the job scheduler (card JOBS-1, backlog O-83): one file in the server and in the
# runtime API pods (RUUM_RUNTIME_JOBS_TOKEN_FILE in both). It turns nothing on: that is jobs.enabled of
# charts/ruum. The value came on fd 5 (jobs_in, above).
[[ -n "$jobs_in" ]] ||
  die "STG_RUNTIME_JOBS_TOKEN did not come on file descriptor 5 (deploy/staging/secrets-init.sh makes it; secrets-push.sh platform sends it)"
[[ "$jobs_in" =~ ^[A-Za-z0-9]{32,128}$ ]] ||
  die "STG_RUNTIME_JOBS_TOKEN is not 32 to 128 letters and digits (deploy/staging/secrets-init.sh makes it)"
printf 'token=%s\n' "$jobs_in" | secret ruum ruum-runtime-jobs
unset jobs_in
# The gateway holds no object store key (decision 0008-4): the core signs short-lived links to
# static files. A Secret ruum/ruum-gateway-s3 of an earlier release goes.
k -n ruum delete secret ruum-gateway-s3 --ignore-not-found >/dev/null
# The egress proxy: the control token (a file in the pod) and EGRESS_DENY (not secret).
printf 'control-token=%s\n' "$STG_EGRESS_CONTROL_TOKEN" | secret ruum ruum-egress
# The record key of the Kubernetes runtime driver (backlog S-89; a file in the server pods, only
# with runtime.kubernetes on). Optional until the driver is turned on (secrets-init.sh makes it).
if [[ -n "${STG_RUUM_RUNTIME_RECORD_KEY:-}" ]]; then
  [[ "$STG_RUUM_RUNTIME_RECORD_KEY" =~ ^[0-9a-f]{64}$ ]] || die "STG_RUUM_RUNTIME_RECORD_KEY is not 64 lowercase hexadecimal characters"
  printf 'record-key=%s\n' "$STG_RUUM_RUNTIME_RECORD_KEY" | secret ruum ruum-runtime-record-key
fi
# The runtime API (card RT-DEPLOY, backlog T-253): the workload token key of ruum-server (an
# Ed25519 seed, base64url; a file in the server pods only, RUUM_WORKLOAD_TOKEN_KEY_FILE). Its
# public key set went to the ConfigMap ruum/ruum-runtime-api-jwks above (step 1 and 2 of a key
# rotation). The core signs the Ruum-User of internal calls with the gateway's key
# (RUUM_APP_USER_TOKEN_KEY_FILE: the token-key of Secret ruum/ruum-gateway).
hold_rotation_lock
printf 'token-key=%s\n' "$STG_RUUM_WORKLOAD_TOKEN_KEY" | secret ruum ruum-workload-token-key
# Step 3 of a key rotation (card RT-SEC, backlog T-276): the signers read their key at start, so
# they restart now, after the runtime API accepts the new key (no hand restart).
# Without a rotation the check before step 1 did what was open.
if [[ ${#rotated_kids[@]} -gt 0 ]]; then
  restart_signers "w:$(jq -r '.kid' <<<"$workload_rot") u:$(jq -r '.kid' <<<"$user_rot")" "u:$(jq -r '.kid' <<<"$user_rot")"
fi
rotation_lock ruum_lock_release "$rotation_holder"
trap - EXIT
unset workload_rot user_rot rotated_kids rotation_holder
# The KEK of the tenant keys (a file in the server pods: RUUM_LOCAL_KEK_FILE). Required: the
# server does not start with Postgres but without one. kek_in (base64 of 32 bytes) came on fd 3;
# it is in no environment, argument list or log line. The Secret is created once, immutable, and
# never replaced: the tenant keys it wraps would become unreadable (README "Secrets"; backlog
# KEK-1). Fail closed: any read error other than "not found" stops the step before a write, and
# the write is create-only (`kubectl create`, never `apply`), so a run that lost a race stops too.
[[ -n "$kek_in" ]] || die "the KEK (STG_RUUM_LOCAL_KEK) did not come on file descriptor 3 (deploy/staging/secrets-init.sh makes it, then secrets-push.sh platform)"
[[ "$kek_in" =~ ^[A-Za-z0-9+/]{43}=$ ]] || die "STG_RUUM_LOCAL_KEK is not the base64 of 32 bytes"
[[ "$(printf '%s' "$kek_in" | base64 -d 2>/dev/null | wc -c | tr -d ' ')" == 32 ]] || die "STG_RUUM_LOCAL_KEK does not decode to 32 bytes"
kek_now="$(k -n ruum get secret ruum-local-kek --ignore-not-found -o 'jsonpath={.metadata.name}:{.data.kek}')" ||
  die "cannot read the Secret ruum/ruum-local-kek; refusing to write a KEK without knowing the one in the cluster"
case "$kek_now" in
  "")
    printf 'apiVersion: v1\nkind: Secret\nmetadata:\n  name: ruum-local-kek\n  namespace: ruum\ntype: Opaque\nimmutable: true\ndata:\n  kek: %s\n' "$kek_in" |
      k create -f - >/dev/null ||
      die "could not create the Secret ruum/ruum-local-kek (did another run create it? run the step again: it compares then)"
    log "secret ruum/ruum-local-kek (new, immutable)"
    ;;
  "ruum-local-kek:$kek_in") log "secret ruum/ruum-local-kek (unchanged)" ;;
  "ruum-local-kek:") die "the Secret ruum/ruum-local-kek has no key 'kek'; refusing to change it (delete it only if no tenant key is wrapped by it)" ;;
  *) die "the Secret ruum/ruum-local-kek holds another KEK than STG_RUUM_LOCAL_KEK; refusing to replace it (the stored tenant keys would become unreadable)" ;;
esac
unset kek_now kek_in
# The cluster registry (card I6-13): three users, pull for the nodes (Talos RegistryAuthConfig),
# push for the builder and sweep for the platform's sweep of app images (card REG-CAP: read and
# delete of app images only); no anonymous access. The registry reads bcrypt hashes (htpasswd of
# the tools image); the builder and the sweep read their passwords from files in the server
# pods. Optional until the registry is turned on (secrets-init.sh makes all three). Without the
# sweep password the server keeps node22 deployments off (the quota and the sweep need it).
if [[ -n "${STG_REGISTRY_PULL_PASSWORD:-}" && -n "${STG_REGISTRY_PUSH_PASSWORD:-}" ]]; then
  [[ "$STG_REGISTRY_PULL_PASSWORD" =~ ^[A-Za-z0-9]{32,}$ && "$STG_REGISTRY_PUSH_PASSWORD" =~ ^[A-Za-z0-9]{32,}$ ]] ||
    die "STG_REGISTRY_PULL_PASSWORD and STG_REGISTRY_PUSH_PASSWORD must be 32 or more letters and digits"
  [[ -z "${STG_REGISTRY_SWEEP_PASSWORD:-}" || "$STG_REGISTRY_SWEEP_PASSWORD" =~ ^[A-Za-z0-9]{32,}$ ]] ||
    die "STG_REGISTRY_SWEEP_PASSWORD must be 32 or more letters and digits"
  # registry_user NAME PASSWORD: its line of the htpasswd file. The password goes in on stdin (-i): the
  # arguments of a process are open to every other process of the machine.
  registry_user() { printf '%s\n' "$2" | htpasswd -niB -C 10 "$1" | head -1; }
  # bcrypt salts are random: the Secret is made once (delete it to rotate the passwords), and
  # made again when it lacks the sweep user (card REG-CAP) and its password is given.
  htpasswd_now="$(k -n ruum-registry get secret ruum-registry-auth -o jsonpath='{.data.htpasswd}' 2>/dev/null |
    base64 -d 2>/dev/null || true)"
  if [[ -z "$htpasswd_now" ]] ||
    { [[ -n "${STG_REGISTRY_SWEEP_PASSWORD:-}" ]] && ! grep -q '^ruum-sweep:' <<<"$htpasswd_now"; }; then
    {
      registry_user ruum-pull "$STG_REGISTRY_PULL_PASSWORD"
      registry_user ruum-push "$STG_REGISTRY_PUSH_PASSWORD"
      if [[ -n "${STG_REGISTRY_SWEEP_PASSWORD:-}" ]]; then
        registry_user ruum-sweep "$STG_REGISTRY_SWEEP_PASSWORD"
      fi
    } | k create secret generic ruum-registry-auth -n ruum-registry --from-file=htpasswd=/dev/stdin \
      --dry-run=client -o yaml | k apply -f - >/dev/null
    log "secret ruum-registry/ruum-registry-auth"
    # zot reads the htpasswd file at its start: ruum_restart_secret_readers (below) gives a
    # running registry a new pod, also when the Secret was deleted to rotate the passwords (OPS-4).
  fi
  unset htpasswd_now
  printf 'push-password=%s\n' "$STG_REGISTRY_PUSH_PASSWORD" | secret ruum ruum-registry-push
  if [[ -n "${STG_REGISTRY_SWEEP_PASSWORD:-}" ]]; then
    printf 'sweep-password=%s\n' "$STG_REGISTRY_SWEEP_PASSWORD" | secret ruum ruum-registry-sweep
  else
    log "STG_REGISTRY_SWEEP_PASSWORD is missing: node22 deployments stay off (run deploy/staging/secrets-init.sh and secrets-push.sh, card REG-CAP)"
  fi
fi
# The certificates of the egress control port (card EGRESS-1; secrets-init.sh made all three from
# one authority): the proxy pods get the proxy's key, the server pods the server's, both the
# authority. Each value is the base64 of a PEM file, so it goes into `data` as it is, on stdin.
for n in STG_EGRESS_CONTROL_CA STG_EGRESS_CONTROL_PROXY STG_EGRESS_CONTROL_CLIENT; do
  [[ "${!n}" =~ ^[A-Za-z0-9+/]+=*$ ]] && base64 -d <<<"${!n}" 2>/dev/null | grep -q -- '-----BEGIN CERTIFICATE-----' ||
    die "$n is not the base64 of a PEM certificate (deploy/staging/secrets-init.sh makes it)"
done
egress_ca_before="$(k -n ruum get secret ruum-egress-control --ignore-not-found -o 'jsonpath={.data.ca\.pem}')" ||
  die "cannot read the Secret ruum/ruum-egress-control"
egress_secret() { printf 'apiVersion: v1\nkind: Secret\nmetadata:\n  name: %s\n  namespace: ruum\ntype: Opaque\ndata:\n' "$1"; }
{ egress_secret ruum-egress-control
  printf '  ca.pem: %s\n  proxy.pem: %s\n' "$STG_EGRESS_CONTROL_CA" "$STG_EGRESS_CONTROL_PROXY"
} | k apply -f - >/dev/null
{ egress_secret ruum-egress-client
  printf '  ca.pem: %s\n  client.pem: %s\n  control-token: %s\n' "$STG_EGRESS_CONTROL_CA" "$STG_EGRESS_CONTROL_CLIENT" \
    "$(printf '%s' "$STG_EGRESS_CONTROL_TOKEN" | base64 | tr -d '\n')"
} | k apply -f - >/dev/null
log "secrets ruum/ruum-egress-control and ruum/ruum-egress-client"
# Both sides read their files at start.
if [[ -n "$egress_ca_before" && "$egress_ca_before" != "$STG_EGRESS_CONTROL_CA" ]]; then
  log "the egress control authority changed: no app and no build starts until both sides have it. Restart them: deploy/staging/tool.sh kubectl -n ruum rollout restart deployment/ruum-egress deployment/ruum-server (the deploy of this release does it too)"
fi
unset egress_ca_before
deny_before="$(k -n ruum get configmap ruum-egress-deny -o jsonpath='{.data.deny}' 2>/dev/null || true)"
k -n ruum create configmap ruum-egress-deny --from-literal="deny=$STG_EGRESS_DENY" --dry-run=client -o yaml |
  k apply -f - >/dev/null
log "configmap ruum/ruum-egress-deny ($(tr ',' '\n' <<<"$STG_EGRESS_DENY" | wc -l | tr -d ' ') entries)"
# The proxy reads EGRESS_DENY once, at start (an env value): a changed list needs new pods
# (review of I-6, Kimi 4). The Deployment exists after the first deploy of the app runtime.
if [[ "$deny_before" != "$STG_EGRESS_DENY" ]] && k -n ruum get deployment ruum-egress >/dev/null 2>&1; then
  log "EGRESS_DENY changed: restarting the egress proxy"
  k -n ruum rollout restart deployment/ruum-egress >/dev/null
  k -n ruum rollout status deployment/ruum-egress --timeout=5m >/dev/null ||
    die "the egress proxy did not restart with the new EGRESS_DENY (deploy/staging/tool.sh kubectl -n ruum describe pods -l app=ruum-egress)"
fi

# The data cluster of customers (card DATA-STG). Its failure does not stop the rest of the platform: the
# step fails at its end. The subshell keeps `set -e` (it is no part of a condition).
set +e
(set -e; data_cluster_setup)
data_cluster_status=$?
set -e

# What reads a changed Secret or CA at its start gets new pods now (card OPS-9; the record is in
# ops/secret-readers.sh). After every Secret above is written, before the charts: a chart that waits
# for its pods must not wait for pods with an old password.
log "deployments that read a changed Secret or CA (ops/secret-readers.sh)"
ruum_restart_secret_readers

# Only what the first pass left out: the other releases have the same values as some minutes ago, and
# their second sync took 40 seconds of every release for nothing (card OPS-12). A new release of the
# helmfile must be named in one of the passes (tests/ops9.sh).
helmfile --file "$HERE/helmfile.yaml.gotmpl" --selector name=zitadel sync

# Zitadel's only administrator is a machine user whose token ends after 90 days (OPS-3): a new one
# while the old one is valid. A failure does not stop the platform: status.sh --checks fails with
# less than 30 days left.
log "the token of Zitadel's administrator (ops/zitadel-bootstrap.sh renew-if-due)"
bash "$STG/ops/zitadel-bootstrap.sh" renew-if-due ||
  log "WARNING: the token of Zitadel's administrator was not checked or renewed (above); run zitadel-bootstrap.sh renew"

log "deploy controller (namespace ruum-deploy, backlog O-34)"
k -n ruum-deploy rollout status deployment/deploy-controller --timeout=5m >/dev/null ||
  die "the deploy controller did not start (deploy/staging/tool.sh kubectl -n ruum-deploy describe pods)"
log "the deployer may only write release requests (ops/rbac-check.sh live)"
bash "$STG/ops/rbac-check.sh" live || die "the deployer, observer, deploy controller or runtime driver has other rights than it should (above)"
log "gVisor: a pod of the runtime class gvisor on every node, a control pod in ops, the admission rule (ops/gvisor-check.sh)"
# --from-release: step 7 (the supervisor under gVisor) with the live release's supervisor image
# when it runs the driver, SKIP when the driver is off (Kimi, run 17, finding 4).
bash "$STG/ops/gvisor-check.sh" --from-release >&2 || die "the gVisor check failed (above)"
log "deployer kubeconfig (namespaced, review 2 O-1)"
bash "$STG/ops/deployer-kubeconfig.sh"
log "observer kubeconfig (read-only troubleshooting, O-51)"
bash "$STG/ops/deployer-kubeconfig.sh" observer
[[ $data_cluster_status == 0 ]] || die "the platform is up, but the data cluster is not (above): fix it and run the platform step again"
log "platform is up (generation $generation${restore_from:+, restored from $restore_from})"

#!/usr/bin/env bash
# Sends the cluster secrets from the Mac's secrets file to the tools container, on its stdin, for one target
# (review 1 S-3). Each target has a fixed list of names; nothing else is ever sent, and the
# Hetzner token and the Stripe keys are never sent to the cluster (tests/run.sh checks the lists).
#
#   deploy/staging/secrets-push.sh platform [--restore-from GENERATION] [--ignore-running-deploy]
#
# In the container, k8s/apply.sh splits them into one Kubernetes Secret per consumer and
# namespace (README "Secrets"). The platform step also installs the deploy controller (backlog
# O-34) from the image of this checkout's commit, which must be on origin/main (images.yml
# publishes it there); RUUM_DEPLOY_CONTROLLER_COMMIT=<sha of main> picks another commit.
set -euo pipefail
# shellcheck source=lib.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

# The platform target. Keep in sync with CLUSTER_SECRET_NAMES in steps.sh (tests/run.sh).
PLATFORM_NAMES=(SCW_BACKUP_ACCESS_KEY SCW_BACKUP_SECRET_KEY HETZNER_S3_ACCESS_KEY HETZNER_S3_SECRET_KEY
  GOOGLE_OAUTH_CLIENT_ID GOOGLE_OAUTH_CLIENT_SECRET MS_OAUTH_CLIENT_ID MS_OAUTH_CLIENT_SECRET
  STG_ZITADEL_MASTERKEY STG_PG_RUUM_PASSWORD STG_PG_RUUM_APP_PASSWORD STG_PG_ZITADEL_PASSWORD STG_PG_SPICEDB_PASSWORD
  STG_SPICEDB_PRESHARED_KEY STG_RUUM_TOKEN_SIGNING_KEY STG_RUUM_CONTENT_SIGNING_KEY STG_RCLONE_CRYPT_PASSWORD STG_RCLONE_CRYPT_SALT
  STG_ALLOWED_EMAILS STG_ALLOWED_UNVERIFIED_EMAILS STG_PLATFORM_ADMINS STG_ACME_EMAIL
  SCW_DEFAULT_PROJECT_ID SCW_SMTP_SECRET_KEY
  STG_PG_RUUM_GATEWAY_PASSWORD STG_GATEWAY_TOKEN_KEY STG_EGRESS_CONTROL_TOKEN STG_EGRESS_CONTROL_CA STG_EGRESS_CONTROL_PROXY STG_EGRESS_CONTROL_CLIENT STG_RUUM_RUNTIME_RECORD_KEY STG_REGISTRY_PULL_PASSWORD STG_REGISTRY_PUSH_PASSWORD STG_REGISTRY_SWEEP_PASSWORD
  STG_RUUM_LOCAL_KEK STG_RUUM_WORKLOAD_TOKEN_KEY STG_GATEWAY_TELEMETRY_TOKEN STG_RUNTIME_JOBS_TOKEN STG_PG_DATA_DBHOST_PASSWORD STG_PG_DATA_POOLER_PASSWORD)
# Names that never go to the cluster, whatever a list says.
FORBIDDEN_RE='^(HCLOUD_TOKEN|HETZNER_DNS_TOKEN|STRIPE_.*|SCW_ACCESS_KEY|SCW_SECRET_KEY|TOFU_STATE_PASSPHRASE)$'

target="${1:-}"
shift || true
case "$target" in
  platform) names=("${PLATFORM_NAMES[@]}") ;;
  --list) printf '%s\n' "${PLATFORM_NAMES[@]}"; exit 0 ;;
  *) stg_die "usage: secrets-push.sh platform [--restore-from GENERATION] [--ignore-running-deploy]" ;;
esac
for n in "${names[@]}"; do
  [[ ! "$n" =~ $FORBIDDEN_RE ]] || stg_die "refusing to send $n to the cluster"
done
required=(SCW_BACKUP_ACCESS_KEY SCW_BACKUP_SECRET_KEY HETZNER_S3_ACCESS_KEY HETZNER_S3_SECRET_KEY
  GOOGLE_OAUTH_CLIENT_ID GOOGLE_OAUTH_CLIENT_SECRET MS_OAUTH_CLIENT_ID MS_OAUTH_CLIENT_SECRET
  STG_ZITADEL_MASTERKEY STG_PG_RUUM_PASSWORD STG_PG_RUUM_APP_PASSWORD STG_PG_ZITADEL_PASSWORD STG_PG_SPICEDB_PASSWORD
  STG_SPICEDB_PRESHARED_KEY STG_RUUM_TOKEN_SIGNING_KEY STG_RUUM_CONTENT_SIGNING_KEY STG_RCLONE_CRYPT_PASSWORD STG_RCLONE_CRYPT_SALT
  STG_ALLOWED_EMAILS SCW_DEFAULT_PROJECT_ID SCW_SMTP_SECRET_KEY
  STG_PG_RUUM_GATEWAY_PASSWORD STG_GATEWAY_TOKEN_KEY STG_EGRESS_CONTROL_TOKEN STG_EGRESS_CONTROL_CA STG_EGRESS_CONTROL_PROXY STG_EGRESS_CONTROL_CLIENT STG_RUUM_LOCAL_KEK STG_RUUM_WORKLOAD_TOKEN_KEY
  STG_GATEWAY_TELEMETRY_TOKEN STG_RUNTIME_JOBS_TOKEN)
missing="$(stg_missing "${required[@]}")"
[[ -z "$missing" ]] || stg_die "missing in secrets.env: $(echo $missing) (secrets-init.sh generates the STG_* ones; the person adds SCW_BACKUP_*, SCW_SMTP_SECRET_KEY and STG_ALLOWED_EMAILS, docs/setup/ACCOUNTS.md)"
# The deploy controller of this checkout's commit (or RUUM_DEPLOY_CONTROLLER_COMMIT), on main.
git -C "$STG_ROOT" fetch -q origin main
controller="$(git -C "$STG_ROOT" rev-parse --verify "${RUUM_DEPLOY_CONTROLLER_COMMIT:-HEAD}^{commit}")" ||
  stg_die "RUUM_DEPLOY_CONTROLLER_COMMIT is not a commit"
git -C "$STG_ROOT" merge-base --is-ancestor "$controller" origin/main ||
  stg_die "the deploy controller comes from $controller, which is not on origin/main (images.yml publishes only main); check out main or set RUUM_DEPLOY_CONTROLLER_COMMIT"
stg_tunnel_up
stg_log "sending ${#names[@]} names to the tools container (values on stdin, never printed); deploy controller of $controller"
# The tofu names too: apply.sh reads the generation from the encrypted state.
stg_secret_stream "${names[@]}" "${STG_NAMES_TOFU[@]}" | stg_run rw platform --controller "$controller" "$@"

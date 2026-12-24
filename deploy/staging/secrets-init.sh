#!/usr/bin/env bash
# Generates the staging secrets that nobody has to type, once, into the secrets file (on the Mac).
# A name that is present is never changed. Values are never printed; the script prints names.
#
# Why in the secrets file and not only in the cluster (review 1 S-6): a restore after the loss of
# the whole cluster needs the Zitadel master key, the database passwords and the token key.
# The person keeps a copy of the file (or at least TOFU_STATE_PASSPHRASE) in the password
# manager (review 2 D-4): without the passphrase the state cannot be read and destroy.sh must
# fall back to --sweep.
set -euo pipefail
FILE="${RUUM_SECRETS_FILE:-$HOME/.config/ruum/secrets.env}"
[[ -f "$FILE" ]] || { echo "secrets-init: $FILE does not exist" >&2; exit 1; }
chmod 600 "$FILE"

# A random value of N bytes, base64url without padding, or alphanumeric of length N.
rand_b64url() { openssl rand -base64 "$1" | tr -d '\n=' | tr '+/' '-_'; }
rand_alnum() { LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom | head -c "$1"; }

add() {
  # +x: a local inherits the export of a caller's variable of the same name, and grep and tail
  # below are child processes (Kimi re-check of fix/kek-hsts, finding 1).
  local +x name="$1" value="$2"
  if grep -qE "^(export +)?$name=." "$FILE"; then
    return
  fi
  # Start on a new line even when the file does not end with one.
  [[ -s "$FILE" && "$(tail -c 1 "$FILE")" != "" ]] && printf '\n' >>"$FILE"
  printf '%s=%s\n' "$name" "$value" >>"$FILE"
  echo "secrets-init: added $name"
}

add TOFU_STATE_PASSPHRASE "$(rand_alnum 48)"
# Zitadel's master key: exactly 32 printable bytes.
add STG_ZITADEL_MASTERKEY "$(rand_alnum 32)"
add STG_PG_RUUM_PASSWORD "$(rand_alnum 40)"
# The runtime role of ruum-server (no DDL, no write on _sqlx_migrations; Kimi review of O-25).
add STG_PG_RUUM_APP_PASSWORD "$(rand_alnum 40)"
add STG_PG_ZITADEL_PASSWORD "$(rand_alnum 40)"
add STG_PG_SPICEDB_PASSWORD "$(rand_alnum 40)"
# The data cluster (card DATA-STG): the engine's role ruum_dbhost, and the pooler's role ruum_pooler (it may
# only ask for the login data of app roles).
add STG_PG_DATA_DBHOST_PASSWORD "$(rand_alnum 40)"
add STG_PG_DATA_POOLER_PASSWORD "$(rand_alnum 40)"
add STG_SPICEDB_PRESHARED_KEY "$(rand_alnum 48)"
# The Ed25519 seed of Ruum's token key: 32 bytes, base64url.
add STG_RUUM_TOKEN_SIGNING_KEY "$(rand_b64url 32)"
# The key of signed content URLs: base64 of 32 bytes, the same on every server replica.
add STG_RUUM_CONTENT_SIGNING_KEY "$(openssl rand -base64 32 | tr -d '\n')"
# rclone crypt of the blob copy at Scaleway (review 1 S-5).
add STG_RCLONE_CRYPT_PASSWORD "$(rand_alnum 48)"
add STG_RCLONE_CRYPT_SALT "$(rand_alnum 48)"
# The app runtime (card I-6): the gateway's database role (it may only execute
# ruum_app_host_lookup), the gateway's user-token key (an Ed25519 seed: 32 bytes, base64url) and
# the egress proxy's control token (at least 32 bytes).
add STG_PG_RUUM_GATEWAY_PASSWORD "$(rand_alnum 40)"
add STG_GATEWAY_TOKEN_KEY "$(rand_b64url 32)"
add STG_EGRESS_CONTROL_TOKEN "$(rand_alnum 48)"
# The record key of the Kubernetes runtime driver (backlog S-89): 32 bytes, hexadecimal. It seals
# the values in the sandbox records; only the server pods mount it (Secret ruum-runtime-record-key).
add STG_RUUM_RUNTIME_RECORD_KEY "$(openssl rand -hex 32)"
# The key-encryption key (KEK) of the tenant keys (table tenant_keys): 32 random bytes, base64.
# ruum-server does not start with Postgres but without a KEK (wiring.rs choose_kek). k8s/apply.sh
# decodes it into the Secret ruum/ruum-local-kek (the raw 32 bytes the server reads from
# RUUM_LOCAL_KEK_FILE), mounted read-only into the server pods only. Never change it: every
# tenant key it wraps would be lost. Backlog KEK-1 moves it to OpenBao.
add STG_RUUM_LOCAL_KEK "$(openssl rand -base64 32 | tr -d '\n')"
# The cluster registry (card I6-13): the nodes' pull and the builder's push password, and the
# password of the platform's sweep of app images (card REG-CAP; read and delete of app images).
add STG_REGISTRY_PULL_PASSWORD "$(rand_alnum 40)"
add STG_REGISTRY_PUSH_PASSWORD "$(rand_alnum 40)"
add STG_REGISTRY_SWEEP_PASSWORD "$(rand_alnum 40)"
# The workload token key of ruum-server (card RT-DEPLOY): an Ed25519 seed, 32 bytes, base64url.
# The runtime API checks workload and delegated tokens with its public key (k8s/apply.sh).
add STG_RUUM_WORKLOAD_TOKEN_KEY "$(rand_b64url 32)"
# The gateway's credential for the core's internal browser-telemetry and report routes (card
# REPORT-5, backlog O-65): 48 random letters and digits, the same file in the gateway and the
# server pods (Secret ruum/ruum-gateway-telemetry, k8s/apply.sh). It does not turn the report
# widget on (reports.widgetEnabled of charts/ruum, decision P-204).
add STG_GATEWAY_TELEMETRY_TOKEN "$(rand_alnum 48)"
# The certificates of the egress proxy's control port (card EGRESS-1; egress-control-certs.sh): the
# authority's certificate, the proxy's and ruum-server's (each with its key), base64 of the PEM.
# The three belong together: all are made, or none. New ones: delete the three lines, run this
# script and secrets-push.sh, then restart both sides (README "Internet for apps and builds").
have="$(grep -cE '^(export +)?STG_EGRESS_CONTROL_(CA|PROXY|CLIENT)=.' "$FILE" || true)"
if [[ "$have" == 0 ]]; then
  certs="$(mktemp -d)"
  trap 'rm -rf "$certs"' EXIT
  bash "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/egress-control-certs.sh" "$certs"
  for n in ca proxy client; do
    [[ -s "$certs/$n.pem" ]] || { echo "secrets-init: egress-control-certs.sh made no $n.pem" >&2; exit 1; }
  done
  add STG_EGRESS_CONTROL_CA "$(openssl base64 -A -in "$certs/ca.pem")"
  add STG_EGRESS_CONTROL_PROXY "$(openssl base64 -A -in "$certs/proxy.pem")"
  add STG_EGRESS_CONTROL_CLIENT "$(openssl base64 -A -in "$certs/client.pem")"
elif [[ "$have" != 3 ]]; then
  echo "secrets-init: $FILE has only $have of STG_EGRESS_CONTROL_CA, _PROXY and _CLIENT, which belong together: delete them and run this again" >&2
  exit 1
fi
# The credential of the job scheduler (card JOBS-1, backlog O-83): the runtime API starts the
# scheduled jobs of apps at the core with it. The same file in the server and the runtime API pods
# (Secret ruum/ruum-runtime-jobs, k8s/apply.sh); charts/ruum jobs.enabled turns both sides on.
add STG_RUNTIME_JOBS_TOKEN "$(rand_alnum 48)"
echo "secrets-init: done (names only above; keep a copy of TOFU_STATE_PASSPHRASE in the password manager)"

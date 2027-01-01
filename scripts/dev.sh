#!/usr/bin/env bash
# The Ruum laptop stack (docs/DESIGN.md section 12.2, docs/DEVSTACK.md).
#
#   scripts/dev.sh up [--step4] [--sso-mock] [--apps]
#                                 create .env on the first run, start, wait until healthy, init
#                                 (--sso-mock: also the mock OIDC provider for sign-in tests;
#                                 --apps: also the step 3 services, the telemetry stack first)
#   scripts/dev.sh down           stop the stack (keeps the data)
#   scripts/dev.sh clean          stop the stack and delete all its data (the local KEK file and
#                                 the local SQLite files too)
#   scripts/dev.sh logs [svc]     follow the logs
#   scripts/dev.sh status         show the services and their health
#   scripts/dev.sh psql [db]      open psql as the ruum role (default database: ruum)
#   scripts/dev.sh seed           create missing databases and roles; later also tenants, users and files
#   scripts/dev.sh env            print the settings for the Ruum server (eval "$(scripts/dev.sh env)")
#   scripts/dev.sh ca             copy Caddy's local root certificate to deploy/dev/.state/caddy-root.crt
#   scripts/dev.sh idps [check]   configure the sign-in providers of Zitadel again; check: test each flow
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEV="$ROOT/deploy/dev"
ENV_FILE="$DEV/.env"
STATE="$DEV/.state"
# The local key-encryption key of the tenant pseudonym keys (decision 0004-16, docs/DEVSTACK.md).
# It lives and dies with the platform database volume: `up` makes it, `clean` deletes it.
KEK_FILE="$STATE/tenant-keys.kek"
# The write token of the telemetry Collector (card O-1b): only the processor role of ruum-server
# (RUUM_TELEMETRY_COLLECTOR_TOKEN_FILE) writes to the Collector. deploy/dev/otel/compose.yaml
# mounts it into the Collector; `up` makes it, `clean` deletes it.
COLLECTOR_TOKEN_FILE="$STATE/otel/collector-token"
# The SQLite files of the db host (docs/STEP2.md "Infrastructure work" 4): one directory per
# tenant, one file per database. The litestream service replicates them to SQLITE_BUCKET.
SQLITE_DIR="$DEV/data/sqlite"
SQLITE_BUCKET=ruum-sqlite
# Static app files in a bucket of their own (decision 0008-4); only ruum-server writes to it.
STATIC_BUCKET=ruum-static
ZITADEL_URL="http://localhost:8180"

# No provenance attestation: it carries a build time, so every `up --build` would give the postgres
# image a new ID and recreate the container (seen with buildx and the containerd image store).
# deploy/dev/otel/compose.yaml adds the Collector's token mount (card O-1b).
compose() { BUILDX_NO_DEFAULT_ATTESTATIONS=1 docker compose --project-directory "$DEV" -f "$DEV/docker-compose.yml" -f "$DEV/otel/compose.yaml" --env-file "$ENV_FILE" "$@"; }
# Every profile, so that down, clean and status reach the services of each one.
ALL_PROFILES=(--profile step4 --profile sso-mock --profile apps)
log() { printf '\033[1;34m==>\033[0m %s\n' "$*" >&2; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

need() { command -v "$1" >/dev/null 2>&1 || die "$1 is required"; }

# Replace each @random-hexN@ marker of a line with N random hex characters.
fill_random() {
  local line=$1 n
  while [[ "$line" =~ @random-hex([0-9]+)@ ]]; do
    n="${BASH_REMATCH[1]}"
    line="${line/"${BASH_REMATCH[0]}"/$(openssl rand -hex $(((n + 1) / 2)) | cut -c1-"$n")}"
  done
  printf '%s\n' "$line"
}

# Copy .env.example to .env with new random values. An existing .env gets the settings that
# .env.example has and it lacks (for example the passwords of a service added later).
ensure_env() {
  need openssl
  local tmp line key added=()
  if [[ ! -f "$ENV_FILE" ]]; then
    log "creating deploy/dev/.env with new random secrets"
    tmp="$(mktemp)"
    while IFS= read -r line || [[ -n "$line" ]]; do
      fill_random "$line" >>"$tmp"
    done <"$DEV/.env.example"
    mv "$tmp" "$ENV_FILE"
    chmod 600 "$ENV_FILE"
    return
  fi
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ "$line" =~ ^([A-Z0-9_]+)= ]] || continue
    key="${BASH_REMATCH[1]}"
    grep -q "^$key=" "$ENV_FILE" && continue
    fill_random "$line" >>"$ENV_FILE"
    added+=("$key")
  done <"$DEV/.env.example"
  ((${#added[@]} == 0)) || log "added to deploy/dev/.env: ${added[*]}"
}

load_env() {
  [[ -f "$ENV_FILE" ]] || die "deploy/dev/.env is missing; run scripts/dev.sh up"
  set -a
  # shellcheck disable=SC1090
  source "$ENV_FILE"
  set +a
}

# Wait until every running service of the stack is healthy (services without a healthcheck count when running).
wait_healthy() {
  local deadline=$((SECONDS + ${1:-300})) bad
  while :; do
    bad="$(compose ps --format '{{.Service}} {{.State}} {{.Health}}' | awk '$2 != "running" || ($3 != "" && $3 != "healthy") {print $1 "(" $2 ($3 == "" ? "" : "," $3) ")"}')"
    [[ -z "$bad" ]] && return 0
    if ((SECONDS > deadline)); then
      compose ps >&2
      die "not healthy in time: $bad"
    fi
    sleep 3
  done
}

# Run a setup script in a Postgres service. A fresh volume runs the image's first-time setup on a
# temporary server and then restarts; a connection in that gap fails with "shutting down". Retry a
# few times instead of failing the whole start (seen on CI, where every run starts from scratch).
pg_exec_retry() {
  service="$1"; script="$2"; tries=0
  until compose exec -T -e PGOPTIONS="-c client_min_messages=warning" "$service" bash "$script" >/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -ge 20 ] && die "$service: $script failed 20 times"
    log "$service is not ready yet; retrying in 3 s"
    sleep 3
  done
}

ensure_databases() {
  log "creating missing roles, databases and extensions"
  pg_exec_retry postgres /docker-entrypoint-initdb.d/10-ruum.sh
}

# The data cluster: the role ruum_dbhost (password from .env) and the closed shared databases.
ensure_data_cluster() {
  log "data cluster: ruum_dbhost and the closed template1"
  pg_exec_retry postgres-data /docker-entrypoint-initdb.d/10-ruum-data.sh
}

# The local KEK: 32 random bytes, made once. Never overwritten: the wrapped tenant keys in the
# platform database are useless without it.
ensure_kek() {
  need openssl
  mkdir -p "$STATE"
  if [[ -e "$KEK_FILE" ]]; then
    [[ "$(wc -c <"$KEK_FILE" | tr -d ' ')" == 32 ]] || die "$KEK_FILE must hold exactly 32 bytes; it is kept as it is (run scripts/dev.sh clean to start over)"
    return
  fi
  if docker volume inspect ruum_postgres >/dev/null 2>&1; then
    log "warning: the platform database volume exists but $KEK_FILE does not; tenant keys made before cannot be unwrapped (scripts/dev.sh clean starts over)"
  fi
  log "creating the local key-encryption key deploy/dev/.state/tenant-keys.kek"
  local tmp
  tmp="$(umask 077 && mktemp "$STATE/.tenant-keys.kek.XXXXXX")"
  openssl rand 32 >"$tmp"
  chmod 600 "$tmp"
  # `ln` fails when the file appeared in the meantime, so an existing KEK is never replaced.
  ln "$tmp" "$KEK_FILE" 2>/dev/null || log "keeping the existing $KEK_FILE"
  rm -f "$tmp"
}

# The Collector's write token: 32 random bytes as hex, made once. Mode 644: the Collector runs as
# a non-root user in its container and reads it through a bind mount (a laptop secret only).
ensure_collector_token() {
  need openssl
  mkdir -p "$(dirname "$COLLECTOR_TOKEN_FILE")"
  [[ -s "$COLLECTOR_TOKEN_FILE" ]] && return
  log "creating the Collector write token deploy/dev/.state/otel/collector-token"
  local tmp
  tmp="$(umask 077 && mktemp "$(dirname "$COLLECTOR_TOKEN_FILE")/.collector-token.XXXXXX")"
  openssl rand -hex 32 >"$tmp"
  chmod 644 "$tmp"
  mv -f "$tmp" "$COLLECTOR_TOKEN_FILE"
}

# OpenBao transit with the key that wraps tenant keys in production (`ruum-tenant-keys`). Dev
# OpenBao is in memory, so this runs at every `up`; the laptop server uses the KEK file instead.
init_openbao() {
  load_env
  log "openbao: transit engine and the key ruum-tenant-keys"
  local bao="http://127.0.0.1:8200" auth=(-H "X-Vault-Token: $BAO_DEV_ROOT_TOKEN")
  if ! curl -fsS "${auth[@]}" "$bao/v1/sys/mounts/transit" >/dev/null 2>&1; then
    curl -fsS "${auth[@]}" -X POST -d '{"type":"transit"}' "$bao/v1/sys/mounts/transit" >/dev/null
  fi
  curl -fsS "${auth[@]}" -X POST -d '{"type":"aes256-gcm96"}' "$bao/v1/transit/keys/ruum-tenant-keys" >/dev/null
}

garage() { compose exec -T -e RUST_LOG=warn garage /garage "$@"; }

init_garage() {
  load_env
  log "garage: layout, access key and bucket"
  local node
  if ! garage layout show 2>/dev/null | grep -q 'Current cluster layout version: [1-9]'; then
    node="$(garage node id -q | cut -d@ -f1)"
    garage layout assign -z dc1 -c 2G "$node" >/dev/null
    garage layout apply --version 1 >/dev/null
  fi
  if ! garage key info "$S3_ACCESS_KEY_ID" >/dev/null 2>&1; then
    garage key import --yes -n ruum-dev "$S3_ACCESS_KEY_ID" "$S3_SECRET_ACCESS_KEY" >/dev/null
  fi
  if ! garage bucket info "$S3_BUCKET" >/dev/null 2>&1; then
    garage bucket create "$S3_BUCKET" >/dev/null
  fi
  garage bucket allow --read --write --owner "$S3_BUCKET" --key "$S3_ACCESS_KEY_ID" >/dev/null
  if ! garage bucket info "$SQLITE_BUCKET" >/dev/null 2>&1; then
    garage bucket create "$SQLITE_BUCKET" >/dev/null
  fi
  garage bucket allow --read --write "$SQLITE_BUCKET" --key "$S3_ACCESS_KEY_ID" >/dev/null
  if ! garage bucket info "$STATIC_BUCKET" >/dev/null 2>&1; then
    garage bucket create "$STATIC_BUCKET" >/dev/null
  fi
  garage bucket allow --read --write "$STATIC_BUCKET" --key "$S3_ACCESS_KEY_ID" >/dev/null
}

# Delete the local SQLite files. The litestream container writes as root, so on Linux a file can
# belong to root; then the pinned image deletes it.
clean_sqlite() {
  [[ -e "$SQLITE_DIR" ]] || return 0
  if ! rm -rf "$SQLITE_DIR" 2>/dev/null; then
    local image
    image="$(awk '/image: litestream\/litestream:/ {print $2; exit}' "$DEV/docker-compose.yml")"
    docker run --rm -v "$DEV/data:/d" --entrypoint rm "$image" -rf /d/sqlite
  fi
}

# Zitadel management API as the bootstrap service account.
zapi() {
  local method="$1" path="$2" body="${3:-}"
  curl -fsS -X "$method" "$ZITADEL_URL$path" \
    -H "Authorization: Bearer $(cat "$STATE/zitadel/bootstrap.pat")" \
    -H "Content-Type: application/json" ${body:+-d "$body"}
}

# Creates the project "Ruum" with two applications and writes their IDs to .state/zitadel/apps.env:
#   ruum-web: public OIDC client (authorization code + PKCE) for the web UI and the CLI
#   ruum-api: API client (basic auth) that the Ruum server uses to introspect tokens
init_zitadel() {
  need jq
  local out="$STATE/zitadel/apps.env"
  [[ -s "$out" ]] && return
  log "zitadel: project Ruum and OIDC applications"
  local i=0
  until [[ -s "$STATE/zitadel/bootstrap.pat" ]]; do
    ((i++ > 40)) && die "zitadel did not write the bootstrap token to $STATE/zitadel/bootstrap.pat"
    sleep 2
  done
  local project web api
  project="$(zapi POST /management/v1/projects/_search \
    '{"queries":[{"nameQuery":{"name":"Ruum","method":"TEXT_QUERY_METHOD_EQUALS"}}]}' | jq -r '.result[0].id // empty')"
  if [[ -z "$project" ]]; then
    project="$(zapi POST /management/v1/projects '{"name":"Ruum","projectRoleAssertion":true}' | jq -r .id)"
  fi
  web="$(zapi POST "/management/v1/projects/$project/apps/oidc" "$(jq -n '{
      name: "ruum-web",
      redirectUris: ["https://ruum.localhost/v1/auth/callback", "http://127.0.0.1:8490/v1/auth/callback", "https://ruum.localhost/auth/callback", "http://localhost:5173/auth/callback", "http://127.0.0.1:8976/callback"],
      postLogoutRedirectUris: ["https://ruum.localhost/", "http://localhost:5173/"],
      responseTypes: ["OIDC_RESPONSE_TYPE_CODE"],
      grantTypes: ["OIDC_GRANT_TYPE_AUTHORIZATION_CODE", "OIDC_GRANT_TYPE_REFRESH_TOKEN", "OIDC_GRANT_TYPE_DEVICE_CODE"],
      appType: "OIDC_APP_TYPE_USER_AGENT",
      authMethodType: "OIDC_AUTH_METHOD_TYPE_NONE",
      accessTokenType: "OIDC_TOKEN_TYPE_JWT",
      idTokenUserinfoAssertion: true,
      accessTokenRoleAssertion: true,
      devMode: true
    }')")"
  api="$(zapi POST "/management/v1/projects/$project/apps/api" \
    '{"name":"ruum-api","authMethodType":"API_AUTH_METHOD_TYPE_BASIC"}')"
  umask 077
  {
    echo "ZITADEL_PROJECT_ID=$project"
    echo "ZITADEL_WEB_CLIENT_ID=$(jq -r .clientId <<<"$web")"
    echo "ZITADEL_API_CLIENT_ID=$(jq -r .clientId <<<"$api")"
    echo "ZITADEL_API_CLIENT_SECRET=$(jq -r .clientSecret <<<"$api")"
  } >"$out"
}

# Google, Microsoft and the mock OIDC provider in Zitadel (docs/DEVSTACK.md "Sign-in providers").
# Each is added only when its keys are present (or the mock runs); without them nothing changes.
init_idps() {
  RUUM_DEV_ROOT="$ROOT" ZITADEL_URL="$ZITADEL_URL" "$ROOT/scripts/zitadel_idps.sh" "$@"
}

# NATS left the stack (card O-NATS): `up` removes the container that an older checkout started.
# Its volume ruum_nats stays until `clean` or a hand `docker volume rm ruum_nats`.
remove_nats() {
  local old
  old="$(docker ps -aq --filter label=com.docker.compose.project=ruum --filter label=com.docker.compose.service=nats)"
  [[ -n "$old" ]] || return 0
  # shellcheck disable=SC2086
  docker rm -f $old >/dev/null
  log "removed the NATS container of an older checkout (its volume stays: docker volume rm ruum_nats)"
}

cmd_up() {
  need docker
  ensure_env
  ensure_kek
  ensure_collector_token
  mkdir -p "$STATE/zitadel"
  # Made here, not by docker: a bind mount that docker creates belongs to root.
  mkdir -p "$SQLITE_DIR"
  local profile=() arg apps=0
  for arg in "$@"; do
    case "$arg" in
      --step4) profile+=(--profile step4) ;;
      --sso-mock) profile+=(--profile sso-mock) ;;
      --apps) profile+=(--profile apps); apps=1 ;;
      *) die "unknown option $arg (use --step4, --sso-mock or --apps)" ;;
    esac
  done
  log "building and starting postgres and postgres-data"
  compose up -d --build postgres postgres-data
  wait_healthy 120
  ensure_databases
  ensure_data_cluster
  remove_nats
  log "starting the stack"
  compose ${profile[@]+"${profile[@]}"} up -d
  wait_healthy 300
  ((apps == 0)) || wait_telemetry 180
  init_garage
  init_zitadel
  init_idps
  init_openbao
  if [[ "$(uname -s)" == Darwin ]]; then
    log "note: on macOS, litestream (in the Docker VM) must not replicate SQLite files that a process on the host writes; see docs/DEVSTACK.md \"SQLite storage\""
  fi
  log "all services are healthy"
  compose ${profile[@]+"${profile[@]}"} ps --format 'table {{.Service}}\t{{.Status}}'
}

# Ports of the telemetry stack (profile apps). A value in the environment wins over deploy/dev/.env,
# as in docker compose. The defaults are the ones of docker-compose.yml.
telemetry_ports() {
  local saved_otlp_grpc=${RUUM_OTLP_GRPC_PORT:-} saved_otlp_http=${RUUM_OTLP_HTTP_PORT:-}
  local saved_loki=${RUUM_LOKI_PORT:-} saved_mimir=${RUUM_MIMIR_PORT:-} saved_tempo=${RUUM_TEMPO_PORT:-}
  load_env
  OTLP_GRPC_PORT=${saved_otlp_grpc:-${RUUM_OTLP_GRPC_PORT:-4317}}
  OTLP_HTTP_PORT=${saved_otlp_http:-${RUUM_OTLP_HTTP_PORT:-4318}}
  LOKI_PORT=${saved_loki:-${RUUM_LOKI_PORT:-3100}}
  MIMIR_PORT=${saved_mimir:-${RUUM_MIMIR_PORT:-9009}}
  TEMPO_PORT=${saved_tempo:-${RUUM_TEMPO_PORT:-3200}}
}

# The telemetry images have no shell, so compose has no healthcheck for them. Wait until each
# store answers on /ready and the Collector's OTLP HTTP port answers.
wait_telemetry() {
  telemetry_ports
  local deadline=$((SECONDS + ${1:-180})) url pending
  log "waiting for the telemetry stack (Loki, Mimir, Tempo, the Collector)"
  while :; do
    pending=()
    for url in "http://127.0.0.1:$LOKI_PORT/ready" "http://127.0.0.1:$MIMIR_PORT/ready" "http://127.0.0.1:$TEMPO_PORT/ready"; do
      curl -fsS -m 3 -o /dev/null "$url" 2>/dev/null || pending+=("$url")
    done
    # Any HTTP answer (405 for a GET) means that the receiver listens.
    url="http://127.0.0.1:$OTLP_HTTP_PORT/v1/logs"
    [[ "$(curl -sS -m 3 -o /dev/null -w '%{http_code}' "$url" 2>/dev/null || true)" =~ ^[1-5][0-9][0-9]$ ]] || pending+=("$url")
    ((${#pending[@]} == 0)) && return 0
    if ((SECONDS > deadline)); then
      compose --profile apps logs --tail=30 loki mimir tempo otel-collector >&2 || true
      die "the telemetry stack is not ready in time: ${pending[*]}"
    fi
    sleep 3
  done
}

cmd_seed() {
  ensure_databases
  ensure_data_cluster
  # Later (section 12.2): two tenants, three users, an agent key and sample files,
  # created through the Ruum API (`ruum` CLI) once the core service exists.
  log "seed: databases are ready; tenant and user seed comes with the core service"
}

cmd_env() {
  telemetry_ports # loads .env
  local apps="$STATE/zitadel/apps.env"
  # shellcheck disable=SC1090
  [[ -f "$apps" ]] && source "$apps"
  local dav_upstream=${RUUM_DAV_UPSTREAM:-host.docker.internal:8492}
  # The server refuses a setting that is set but empty, and one half of the OIDC pair: both lines
  # come once `up` made the client.
  cat <<EOF
export DATABASE_URL=postgres://ruum:$RUUM_DB_PASSWORD@127.0.0.1:5434/ruum
export TEST_DATABASE_URL=postgres://ruum:$RUUM_DB_PASSWORD@127.0.0.1:5434/ruum_test
export RUUM_DBHOST_URL=postgres://ruum_dbhost:${RUUM_DBHOST_PASSWORD:-}@127.0.0.1:${POSTGRES_DATA_PORT:-5435}/postgres
export RUUM_DATA_APP_TENANT_SHARE=${RUUM_DATA_APP_TENANT_SHARE:-50}
export S3_ENDPOINT=http://127.0.0.1:3900
export S3_REGION=garage
export S3_BUCKET=$S3_BUCKET
export S3_ACCESS_KEY_ID=$S3_ACCESS_KEY_ID
export S3_SECRET_ACCESS_KEY=$S3_SECRET_ACCESS_KEY
export S3_FORCE_PATH_STYLE=true
export SPICEDB_ENDPOINT=http://127.0.0.1:50051
export SPICEDB_PRESHARED_KEY=$SPICEDB_PRESHARED_KEY
export ZITADEL_ISSUER=$ZITADEL_URL
export ZITADEL_PROJECT_ID=${ZITADEL_PROJECT_ID:-}
export ZITADEL_WEB_CLIENT_ID=${ZITADEL_WEB_CLIENT_ID:-}
export ZITADEL_API_CLIENT_ID=${ZITADEL_API_CLIENT_ID:-}
export ZITADEL_API_CLIENT_SECRET=${ZITADEL_API_CLIENT_SECRET:-}
export ZITADEL_SERVICE_PAT_FILE=$STATE/zitadel/bootstrap.pat
export BAO_ADDR=http://127.0.0.1:8200
export BAO_TOKEN=$BAO_DEV_ROOT_TOKEN
export RUUM_LOCAL_KEK_FILE=$KEK_FILE
export RUUM_SQLITE_DIR=$SQLITE_DIR
export RUUM_SQLITE_BUCKET=$SQLITE_BUCKET
export SMTP_URL=smtp://127.0.0.1:1025
export RUUM_PUBLIC_URL=https://ruum.localhost
export RUUM_APPS_DOMAIN=ruumapps.localhost
export RUUM_BIND=127.0.0.1:${RUUM_UPSTREAM##*:}
export RUUM_DAV_BIND=127.0.0.1:${dav_upstream##*:}
export RUUM_DAV_URL=https://dav.ruum.localhost/
export RUUM_CONTENT_URL=https://content.ruumapps.localhost
${ZITADEL_WEB_CLIENT_ID:+export RUUM_OIDC_ISSUER=$ZITADEL_URL}
${ZITADEL_WEB_CLIENT_ID:+export RUUM_OIDC_CLIENT_ID=$ZITADEL_WEB_CLIENT_ID}
export RUUM_S3_ENDPOINT=http://127.0.0.1:3900
export RUUM_S3_BUCKET=$S3_BUCKET
export RUUM_STATIC_S3_BUCKET=$STATIC_BUCKET
export RUUM_SPICEDB_ENDPOINT=http://127.0.0.1:50051
export RUUM_OTLP_ENDPOINT=http://127.0.0.1:$OTLP_HTTP_PORT
export RUUM_OTLP_GRPC_ENDPOINT=http://127.0.0.1:$OTLP_GRPC_PORT
export RUUM_LOKI_URL=http://127.0.0.1:$LOKI_PORT
export RUUM_MIMIR_URL=http://127.0.0.1:$MIMIR_PORT
export RUUM_TEMPO_URL=http://127.0.0.1:$TEMPO_PORT
export RUUM_TELEMETRY_COLLECTOR_URL=http://127.0.0.1:$OTLP_HTTP_PORT
export RUUM_TELEMETRY_COLLECTOR_TOKEN_FILE=$COLLECTOR_TOKEN_FILE
EOF
}

cmd_ca() {
  mkdir -p "$STATE"
  compose cp caddy:/data/caddy/pki/authorities/local/root.crt "$STATE/caddy-root.crt" >/dev/null 2>&1
  echo "$STATE/caddy-root.crt"
}

main() {
  local cmd="${1:-}"
  shift || true
  case "$cmd" in
    up) cmd_up "$@" ;;
    down) ensure_env; compose "${ALL_PROFILES[@]}" down ;;
    clean)
      ensure_env
      compose "${ALL_PROFILES[@]}" down -v --remove-orphans
      docker volume rm -f ruum_nats >/dev/null 2>&1 || true # of a checkout before card O-NATS
      rm -rf "$STATE"
      clean_sqlite
      log "volumes, deploy/dev/.state (with the local KEK file) and deploy/dev/data/sqlite deleted (deploy/dev/.env is kept)"
      ;;
    logs) compose "${ALL_PROFILES[@]}" logs -f --tail=200 "$@" ;;
    status) compose "${ALL_PROFILES[@]}" ps --format 'table {{.Service}}\t{{.Status}}\t{{.Ports}}' ;;
    psql)
      load_env
      local tty=()
      [[ -t 0 ]] || tty=(-T)
      compose exec ${tty[@]+"${tty[@]}"} -e PGPASSWORD="$RUUM_DB_PASSWORD" postgres psql -h 127.0.0.1 -U ruum "${1:-ruum}"
      ;;
    seed) cmd_seed ;;
    env) cmd_env ;;
    ca) cmd_ca ;;
    idps) init_idps "$@" ;;
    *) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; [[ -z "$cmd" ]] || exit 1 ;;
  esac
}

main "$@"

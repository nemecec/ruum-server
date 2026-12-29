# shellcheck shell=bash
# The data cluster in the platform step (card DATA-STG, README "The data cluster"). Sourced by
# k8s/apply.sh, which defines k, log, die and secret and has the settings of versions.env in the
# environment. DATA_CLUSTER is the one switch:
#   on:  the cluster and the pooler (charts/platform templates/data-cluster.yaml), their roles, and the
#        two Secrets that turn the databases of ruum-server on: ruum/ruum-data-cluster and ruum/data-ca
#        (charts/ruum reads them as optional, so no second switch).
#   off: the two Secrets go, so ruum-server has no database cluster; nothing that holds data is deleted.
# ops/secret-readers.sh restarts ruum-server when one of them comes, changes or goes.

RUUM_DATA_NS=ruum-data
# The name that a sandbox has for the pooler (POOLER_ALIAS in crates/ruum-core/src/runtime/mod.rs) and
# that the pooler's certificate names.
RUUM_DATA_APP_NAME=db.ruum.internal

# data_cluster_on: whether the switch is on. Any other value than on or off stops the step.
data_cluster_on() {
  case "${DATA_CLUSTER:-}" in
    on) return 0 ;;
    off) return 1 ;;
    *) die "DATA_CLUSTER in versions.env must be on or off" ;;
  esac
}

# data_cluster_check: before anything changes: the settings, the secrets, the image, the disk.
data_cluster_check() {
  local n ip vol
  data_cluster_on || return 0
  [[ "${DATA_POSTGRES_IMAGE:-}" =~ $RUUM_DATA_IMAGE_RE ]] ||
    die "DATA_CLUSTER is on, but DATA_POSTGRES_IMAGE of versions.env is no image of images.yml by digest (README \"The data cluster\")"
  cosign_verify_provenance "$DATA_POSTGRES_IMAGE" ||
    die "no valid provenance attestation (images.yml on refs/heads/main) for $DATA_POSTGRES_IMAGE"
  for n in STG_PG_DATA_DBHOST_PASSWORD STG_PG_DATA_POOLER_PASSWORD; do
    [[ "${!n:-}" =~ ^[A-Za-z0-9]{32,}$ ]] || die "$n is missing or no 32 letters and digits (deploy/staging/secrets-init.sh makes it, secrets-push.sh sends it)"
  done
  data_cluster_releases
  # The volume of its own: without it the path would be on the disk of the platform, or missing.
  ip="$(k get node "$DATA_NODE" -o 'jsonpath={.status.addresses[?(@.type=="InternalIP")].address}')" || die "cannot read the node $DATA_NODE (DATA_NODE of versions.env)"
  vol="$(talosctl -n "$ip" get volumestatus u-ruum-data -o json </dev/null 2>/dev/null | jq -r '"\(.spec.phase) \(.spec.location)"')" || vol=""
  [[ "$vol" =~ ^ready\ /dev/[a-z0-9]+$ && "$vol" != *" /dev/sda"* ]] ||
    die "the node $DATA_NODE has no volume of its own for the data cluster (Talos: '${vol:-nothing}'): up.sh --apply makes it when DATA_CLUSTER is on (README \"The data cluster\")"
  log "data cluster: $DATA_POSTGRES_IMAGE (provenance checked) on the volume of $DATA_NODE"
}

# data_cluster_releases: the live release and the one before it, where a rollback goes (design 12.7), know
# the data cluster as it is now: an older server starts no app that has a database, or takes the roles of
# apps by rules that no longer hold (backlog DBR-6). The image says it (the label of
# deploy/images/ruum-server.Dockerfile), because the chart can be newer than the image. A new cluster has no
# release yet.
data_cluster_releases() {
  local rel image previous label
  rel="$(k -n ruum get configmap ruum-release --ignore-not-found -o json)" || die "cannot read the live release (configmap ruum/ruum-release)"
  [[ -n "$rel" ]] || return 0
  image="$(printf '%s' "$rel" | jq -r '.data.server // ""')" && previous="$(printf '%s' "$rel" | jq -r '.data.previous // ""')" || die "cannot read the live release (configmap ruum/ruum-release)"
  set -- "$image"
  if [[ -n "$previous" ]]; then
    [[ "$previous" =~ $RUUM_COMMIT_RE ]] || die "the release before the live one is not a commit"
    set -- "$@" "ghcr.io/nemecec/ruum-server@$(ghcr_digest nemecec/ruum-server "$previous" || true)"
  fi
  for image in "$@"; do
    [[ "$image" =~ $RUUM_IMAGE_RE ]] || die "cannot tell the server image of the live release or of the one before it"
    label="$(ghcr_label "$image" space.ruum.data-cluster)" || die "cannot read the labels of $image (a registry or network error)"
    [[ "$label" == pooler-2 ]] ||
      die "$image is from before card DB-GATE-2, and it is live or the target of a rollback: make two releases with that code and DATA_CLUSTER=off first (README \"The data cluster\")"
  done
}

# data_cluster_secrets: before the charts: the namespace and what its pods read.
data_cluster_secrets() {
  data_cluster_on || return 0
  k apply -f "$HERE/manifests/data-cluster-namespace.yaml" >/dev/null
  # The backup writer key of the platform's cluster: write and read, no delete (backlog DS-3).
  printf 'ACCESS_KEY_ID=%s\nACCESS_SECRET_KEY=%s\n' "$SCW_BACKUP_ACCESS_KEY" "$SCW_BACKUP_SECRET_KEY" | secret "$RUUM_DATA_NS" pg-backup-s3
  printf 'username=ruum_dbhost\npassword=%s\n' "$STG_PG_DATA_DBHOST_PASSWORD" |
    k create secret generic data-dbhost -n "$RUUM_DATA_NS" --type=kubernetes.io/basic-auth --from-env-file=/dev/stdin --dry-run=client -o yaml |
    k label --local -f - cnpg.io/reload=true -o yaml | k apply -f - >/dev/null
  log "secret $RUUM_DATA_NS/data-dbhost"
  printf '"ruum_pooler" "%s"\n' "$STG_PG_DATA_POOLER_PASSWORD" |
    k create secret generic data-pooler-auth -n "$RUUM_DATA_NS" --from-file=userlist.txt=/dev/stdin --dry-run=client -o yaml |
    k apply -f - >/dev/null
  log "secret $RUUM_DATA_NS/data-pooler-auth"
}

# data_cluster_setup: after the platform chart: the roles, then the Secrets of ruum-server.
data_cluster_setup() {
  local primary ca
  if ! data_cluster_on; then
    k -n ruum delete secret ruum-data-cluster data-ca --ignore-not-found >/dev/null || die "cannot remove the Secrets of the data cluster from the namespace ruum"
    log "data cluster: off (DATA_CLUSTER of versions.env)"
    return 0
  fi
  log "waiting for the data cluster"
  k -n "$RUUM_DATA_NS" wait --for=condition=Ready cluster/data --timeout=20m >/dev/null || die "the data cluster is not Ready"
  primary="$(k -n "$RUUM_DATA_NS" get cluster data -o jsonpath='{.status.currentPrimary}')"
  [[ "$primary" =~ ^data-[0-9]+$ ]] || die "no primary of the data cluster (got '$primary')"
  # The set-up script of the laptop stack, as the superuser over the local socket, at every step
  # (idempotent). The passwords come on stdin, so no process list and no audit log of the API holds them.
  log "data cluster: roles, closed databases, SET on temp_file_limit (deploy/dev/postgres-data/initdb/10-ruum-data.sh)"
  {
    printf '%s\n%s\n' "$STG_PG_DATA_DBHOST_PASSWORD" "$STG_PG_DATA_POOLER_PASSWORD"
    cat "$STG/../dev/postgres-data/initdb/10-ruum-data.sh"
  } | k -n "$RUUM_DATA_NS" exec -i "$primary" -c postgres -- bash -c '
      IFS= read -r RUUM_DBHOST_PASSWORD; IFS= read -r RUUM_DATA_POOLER_PASSWORD
      export RUUM_DBHOST_PASSWORD RUUM_DATA_POOLER_PASSWORD RUUM_DATA_SKIP_CLOSED=1
      script="$(cat)"; exec bash -c "$script" </dev/null' >/dev/null ||
    die "the set-up of the data cluster failed (10-ruum-data.sh)"
  k -n "$RUUM_DATA_NS" exec -i "$primary" -c postgres -- psql -XAtq -d postgres -v ON_ERROR_STOP=1 -f - <"$HERE/sql/ruum-data-check.sql" >/dev/null ||
    die "the data cluster is not closed as it must be (k8s/sql/ruum-data-check.sql)"
  k -n "$RUUM_DATA_NS" rollout status deployment/data-pooler --timeout=5m >/dev/null || die "the database pooler did not start"
  CHECK_BACKUP_CLUSTER="$RUUM_DATA_NS/data" bash "$STG/ops/check-backup.sh" --wal-only || die "the data cluster does not archive its WAL: no customer data without a backup"
  ca="$(k -n "$RUUM_DATA_NS" get secret data-server-tls -o 'jsonpath={.data.ca\.crt}' | base64 -d)" || ca=""
  openssl x509 -noout -checkend 31536000 <<<"$ca" >/dev/null 2>&1 || die "the CA of the data cluster cannot be read, or it ends within a year"
  printf '%s\n' "$ca" | k create secret generic data-ca -n ruum --from-file=ca.crt=/dev/stdin --dry-run=client -o yaml | k apply -f - >/dev/null
  log "secret ruum/data-ca (the CA of the data cluster and the pooler)"
  {
    printf 'RUUM_DBHOST_URL=postgres://ruum_dbhost:%s@data-rw.%s.svc.cluster.local:5432/postgres?sslmode=verify-full&sslrootcert=/data-ca/ca.crt\n' "$STG_PG_DATA_DBHOST_PASSWORD" "$RUUM_DATA_NS"
    # In the platform's rows of every database (databases.cluster): never change it.
    printf 'RUUM_DATA_CLUSTER=staging\n'
    printf 'RUUM_DATA_APP_HOST=%s\nRUUM_DATA_APP_PORT=5432\n' "$RUUM_DATA_APP_NAME"
    # Four app roles of five connections: one app with two databases, live and in two previews
    # (backlog B1D-10; provisional, README "The data cluster").
    printf 'RUUM_DATA_APP_TENANT_SHARE=20\n'
    printf 'RUUM_APP_DB_SSLMODE=verify-full\n'
    printf 'RUUM_KUBE_POOLER=data-pooler.%s.svc.cluster.local:5432\nRUUM_KUBE_POOLER_CA_FILE=/data-ca/ca.crt\n' "$RUUM_DATA_NS"
  } | secret ruum ruum-data-cluster
}

# shellcheck shell=bash
# Restart what reads a changed Secret or CA (card OPS-9: OPS-1, OPS-4). Sourced by k8s/apply.sh
# (restart) and ops/status-steps.sh (check). The caller defines k() (kubectl), log and die.
#
# A pod reads a Secret once: an environment value, or a file that its program opens at start (the
# Postgres drivers of SpiceDB and Zitadel read the CA when they make their pool). So a new
# password, key or CA reaches a running pod only through a restart.
#
# Each Deployment records which Secrets its pods started with: the annotation
# ruum.space/read-secrets on the Deployment (not on the pod template), "name=<uid>/<resource
# version>" per Secret that its pod template names. The resource version changes only when the
# Secret changes (`kubectl apply` of the same content writes nothing), and it says nothing about the
# value. The record is written only after the restart finished, so a step that stopped in between
# restarts again at the next run. No record (the first run with this file): one restart.
# A Secret that Helm manages is left out: the chart that owns it rolls its own pods.
# A Deployment that names no Secret (ruum-runtime-api today: public keys in a ConfigMap) needs no
# record. NATS is not in the list: it is a StatefulSet, and nothing uses it yet (README).

RUUM_READ_SECRETS=ruum.space/read-secrets
# namespace/deployment, in the order of the restarts: SpiceDB right before ruum-server, so a new
# preshared key leaves the two with different keys for as short as possible.
RUUM_SECRET_READERS=(ruum-registry/ruum-registry auth/zitadel authz/spicedb ruum/ruum-server ruum/ruum-gateway
  ruum/ruum-runtime-api ruum/ruum-egress)

# ruum_secret_version <namespace> <secret>: "<uid>/<resource version>", "absent", or "helm" for a
# Secret that Helm manages. Metadata only: the values are not read. Returns 1 on a read error.
ruum_secret_version() {
  local v
  v="$(k -n "$1" get secret "$2" --ignore-not-found \
    -o 'jsonpath={.metadata.uid}/{.metadata.resourceVersion}|{.metadata.labels.app\.kubernetes\.io/managed-by}')" || return 1
  case "$v" in
    "") printf absent ;;
    *"|Helm") printf helm ;;
    *) printf '%s' "${v%%|*}" ;;
  esac
}

# ruum_named_secrets: the Secrets that the pod template of a Deployment (JSON on stdin) names, one
# per line. Fails when the JSON has no pod template.
ruum_named_secrets() {
  jq -r '.spec.template.spec
    | if type != "object" then error("no pod template") else . end
    | [ .. | objects | (.secretKeyRef?.name?, .secretRef?.name?, .secret?.secretName?, .secret?.name?) | strings | select(. != "") ]
    | unique | .[]'
}

# ruum_secret_record <namespace>: the record for a Deployment (JSON on stdin).
ruum_secret_record() {
  local ns="$1" names s v out=""
  names="$(ruum_named_secrets)" || return 1
  for s in $names; do
    v="$(ruum_secret_version "$ns" "$s")" || return 1
    [[ "$v" == helm ]] || out+="${out:+ }$s=$v"
  done
  printf '%s' "$out"
}

# ruum_restart_secret_readers: restarts every Deployment of the list whose record differs, one
# after the other, and waits for each. A Deployment that does not exist reads the Secrets at its
# first start.
ruum_restart_secret_readers() {
  local entry ns d doc want have
  for entry in "${RUUM_SECRET_READERS[@]}"; do
    ns="${entry%%/*}" d="${entry#*/}"
    doc="$(k -n "$ns" get deployment "$d" --ignore-not-found -o json)" || die "cannot read deployment $entry; run the platform step again"
    [[ -n "$doc" ]] || continue
    # The versions before the restart: a Secret that changes during it restarts the next time.
    want="$(printf '%s' "$doc" | ruum_secret_record "$ns")" || die "cannot read the Secrets of deployment $entry; run the platform step again"
    have="$(printf '%s' "$doc" | jq -r --arg a "$RUUM_READ_SECRETS" '.metadata.annotations[$a] // ""')" || die "cannot read deployment $entry"
    [[ "$have" != "$want" ]] || continue
    log "deployment $entry: a Secret that it reads changed (or no record yet): restarting it"
    k -n "$ns" rollout restart "deployment/$d" >/dev/null || die "cannot restart deployment $entry; run the platform step again"
    k -n "$ns" rollout status "deployment/$d" --timeout=10m >/dev/null ||
      die "deployment $entry did not finish its restart with the changed Secret in 10 minutes; look at its pods, then run the platform step again"
    k -n "$ns" annotate "deployment/$d" --overwrite "$RUUM_READ_SECRETS=$want" >/dev/null ||
      die "cannot record the Secrets of deployment $entry; run the platform step again"
  done
}

# ruum_check_secret_readers: prints one FAIL or PASS line. Only the recorded Secrets count: a
# deploy after the platform step may add a Secret to a pod template, and its new pods read it.
# No record is a NOTE, not a FAIL: a chart made the Deployment after the last platform step looked
# (a new cluster, the first deploy of a new part), so its pods started with the Secrets of that
# step. A FAIL would stop the first release of every new Deployment.
ruum_check_secret_readers() {
  local entry ns d doc names have pair s v bad=0
  for entry in "${RUUM_SECRET_READERS[@]}"; do
    ns="${entry%%/*}" d="${entry#*/}"
    doc="$(k -n "$ns" get deployment "$d" --ignore-not-found -o json 2>/dev/null)" || { echo "FAIL: cannot read deployment $entry"; bad=1; continue; }
    [[ -n "$doc" ]] || continue
    have="$(printf '%s' "$doc" | jq -r --arg a "$RUUM_READ_SECRETS" '.metadata.annotations[$a] // ""' 2>/dev/null)" &&
      names="$(printf '%s' "$doc" | ruum_named_secrets 2>/dev/null)" || { echo "FAIL: cannot read deployment $entry"; bad=1; continue; }
    [[ -n "$have" || -z "$names" ]] || { echo "NOTE: deployment $entry has no record of its Secrets yet: the next platform step restarts it once and writes it"; continue; }
    for pair in $have; do
      s="${pair%%=*}"
      v="$(ruum_secret_version "$ns" "$s" 2>/dev/null)" || { echo "FAIL: cannot read the metadata of Secret $ns/$s"; bad=1; continue; }
      [[ "$v" == "${pair#*=}" ]] || { echo "FAIL: deployment $entry runs with an older Secret $ns/$s: run the platform step (secrets-push.sh platform)"; bad=1; }
    done
  done
  [[ $bad == 0 ]] && echo "PASS: every deployment with a record runs with the Secrets of now"
  return "$bad"
}

# ruum_check_pg_ca [days]: the CA of the Postgres cluster and its copies. FAIL when one ends within
# the days (default 14), when a copy differs from data/pg-ca, or when one cannot be read. The
# operator renews the CA 30 days before its end (k8s/values/cnpg.yaml).
ruum_check_pg_ca() {
  local days="${1:-14}" ns src="" crt end bad=0
  for ns in data authz auth ruum; do
    crt="$(k -n "$ns" get secret pg-ca -o 'jsonpath={.data.ca\.crt}' 2>/dev/null | base64 -d 2>/dev/null)" || crt=""
    end="$(openssl x509 -noout -enddate <<<"$crt" 2>/dev/null)" || end=""
    if [[ -z "$crt" || -z "$end" ]]; then echo "FAIL: cannot read the CA in Secret $ns/pg-ca"; bad=1; continue; fi
    end="${end#notAfter=}"
    openssl x509 -noout -checkend "$((days * 86400))" <<<"$crt" >/dev/null 2>&1 ||
      { echo "FAIL: the Postgres CA in $ns/pg-ca ends $end, in less than $days days (README \"The Postgres CA\")"; bad=1; }
    if [[ "$ns" == data ]]; then src="$crt"
    elif [[ "$crt" != "$src" ]]; then echo "FAIL: $ns/pg-ca is not the CA of data/pg-ca: run the platform step (secrets-push.sh platform)"; bad=1; fi
  done
  crt="$(k -n data get secret pg-server -o 'jsonpath={.data.tls\.crt}' 2>/dev/null | base64 -d 2>/dev/null)" || crt=""
  openssl x509 -noout -checkend "$((days * 86400))" <<<"$crt" >/dev/null 2>&1 ||
    { echo "FAIL: the Postgres server certificate data/pg-server ends in less than $days days, or cannot be read"; bad=1; }
  [[ $bad == 0 ]] && echo "PASS: the Postgres CA is the same in every namespace and ends $end"
  return "$bad"
}

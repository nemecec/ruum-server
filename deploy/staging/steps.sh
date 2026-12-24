#!/usr/bin/env bash
# The container half of the staging scripts. The Mac scripts (up.sh, deploy.sh, status.sh,
# destroy.sh, secrets-push.sh) run it in the tools container (lib.sh stg_run, tools-image.sh)
# and send the secrets on stdin as NAME=value lines that end with a line "__END__". Only the
# names of the step's allow-list are taken; nothing is printed.
#
# Steps (read-only unless marked rw):
#   admin-cidrs          print the firewall's admin source: the build server's public IPv4 as a
#                        /32 (Hetzner API, server ruum-buildbox)
#   ipv4-check ADDRESS   print ADDRESS/32 when it is a public IPv4 address (tests)
#   tunnel-targets       print the build server and the nodes for the admin tunnel (tunnel.sh)
#   plan                 tofu plan of both roots, check-plan, price
#   talos-access         how the last plan reaches the Talos API: create, bootstrap, setup, tunnel
#                        or none (talos-access.sh kind; up.sh --apply picks its phases by it)
#   apply [servers](rw)  image upload if missing, plan, check-plan, price, lb-guard.sh (no load
#                        balancer port to a NodePort without an edge Service), apply the exact
#                        plan, user_data check, talosconfig; needs RUUM_STAGING_APPLY=yes. Talos
#                        changes need the admin tunnel open (backlog O-21). "servers": only the
#                        servers and what they need (a targeted plan), for a fresh create before
#                        ops/tunnel-setup.sh
#   talosconfig    (rw)  write the talosconfig from the state, then the kubeconfig (0600; both
#                        through the admin tunnel, which the Mac opens first)
#   kubeconfig     (rw)  write the kubeconfig with talosctl through the admin tunnel (0600)
#   platform --controller COMMIT [--restore-from GENERATION] [--ignore-running-deploy] (rw)
#                        helmfile sync of the platform with the deploy controller of COMMIT
#                        (needs the cluster secrets on stdin); needs RUUM_STAGING_APPLY=yes
#   zitadel-bootstrap (rw) OIDC app, Google and Microsoft, login policy, SMTP provider; `check`
#                        reports drift
#   check-backup   (rw)  WAL push and a base backup into the locked bucket work (bring-up check)
#   deploy <commit> <server-ref> <edge-ref> --expect-deployed <commit|none> [--rollback | --rollback-older]
#          [--acme ISSUER --acme-email EMAIL] (rw)
#                        a release request for the deploy controller, with the deployer
#                        kubeconfig, and its outcome (ops/release-request.sh, backlog O-34)
#   status               what exists: state, hcloud by label, nodes, pods, backups
#   destroy-plan         three lists: removed, kept on purpose, never touched; state vs labels
#   destroy        (rw)  tofu destroy of the cluster root, snapshot, checks
#   sweep          (rw)  delete by label when the state is lost (review 2 D-2)
#
# The work folder (RUUM_STAGING_WORK, lib.sh) is the person's ~/.config/ruum/staging on the Mac,
# mounted into the container; it holds the kubeconfig, the talosconfig and the plans. The copies
# of the OpenTofu roots and their providers live in the container's /tmp and go with it.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=versions.env
. "$HERE/versions.env"
# shellcheck source=tunnel.sh
. "$HERE/tunnel.sh"

STEP="${1:-}"
shift || true

log() { printf '==> %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

WORK="${RUUM_STAGING_WORK:?RUUM_STAGING_WORK is not set; run the staging scripts on the Mac (lib.sh starts this in the tools container)}"
umask 077
[[ -d "$WORK" && -w "$WORK" ]] || die "the work folder $WORK is missing or not writable"
KUBECONFIG_FILE="$WORK/kubeconfig"
TALOSCONFIG_FILE="$WORK/talosconfig"
TREE="${TMPDIR:-/tmp}/ruum-staging-tree"
# Extra arguments of the cluster plan: -target for the servers phase of a fresh create.
CLUSTER_TARGETS=()

# The steps that create or change cloud resources run only when the person or the orchestrator
# has set RUUM_STAGING_APPLY=yes on the Mac (lib.sh passes it only to rw steps).
require_apply() {
  [[ "${RUUM_STAGING_APPLY:-}" == yes ]] || die "step '$STEP' creates or changes staging; it needs RUUM_STAGING_APPLY=yes"
}

# Names whose value never goes into an environment: read_secrets keeps them in a shell variable
# that is not exported, and the step hands the value to its script on file descriptor 3. An
# exported value would reach every child process (tofu, kubectl, helm, cosign) and
# /proc/<pid>/environ. The KEK of the tenant keys is one (Kimi review of fix/kek-hsts, finding 1);
# the gateway's telemetry credential is another, on file descriptor 4 (Kimi review of REPORT-5), and
# the job scheduler's credential on 5 (card JOBS-1).
UNEXPORTED_SECRET_NAMES="STG_RUUM_LOCAL_KEK STG_GATEWAY_TELEMETRY_TOKEN STG_RUNTIME_JOBS_TOKEN"

# Read NAME=value lines from stdin until __END__. Only names in the allow-list are kept; they are
# exported, except UNEXPORTED_SECRET_NAMES.
read_secrets() {
  # +x: a local inherits the export of a caller's variable of the same name; line holds secrets.
  local +x allowed=" $* " line name
  while IFS= read -r line; do
    [[ "$line" == __END__ ]] && break
    name="${line%%=*}"
    [[ "$name" =~ ^[A-Z0-9_]+$ ]] || continue
    if [[ "$allowed" == *" $name "* ]]; then
      if [[ " $UNEXPORTED_SECRET_NAMES " == *" $name "* ]]; then
        unset "$name"
        printf -v "$name" '%s' "${line#*=}"
      else
        export "$name=${line#*=}"
      fi
    fi
  done
}

TOFU_NAMES="RUUM_STAGING_DESTROY HCLOUD_TOKEN HETZNER_S3_ACCESS_KEY HETZNER_S3_SECRET_KEY SCW_ACCESS_KEY SCW_SECRET_KEY SCW_DEFAULT_PROJECT_ID SCW_DEFAULT_ORGANIZATION_ID TOFU_STATE_PASSPHRASE STG_REGISTRY_PULL_PASSWORD"

tofu_env() {
  [[ -n "${TOFU_STATE_PASSPHRASE:-}" ]] || die "TOFU_STATE_PASSPHRASE is missing (secrets.env); OpenTofu state is never written unencrypted"
  [[ -n "${HCLOUD_TOKEN:-}" ]] || die "HCLOUD_TOKEN is missing"
  export TF_VAR_state_passphrase="$TOFU_STATE_PASSPHRASE"
  # The registry pull password goes into every node's containerd mirror (card I6-13); sensitive
  # in tofu/cluster, never on a command line.
  [[ -n "${STG_REGISTRY_PULL_PASSWORD:-}" ]] || die "STG_REGISTRY_PULL_PASSWORD is missing (run deploy/staging/secrets-init.sh)"
  export TF_VAR_registry_pull_password="$STG_REGISTRY_PULL_PASSWORD"
  export AWS_ACCESS_KEY_ID="${SCW_ACCESS_KEY:-}" AWS_SECRET_ACCESS_KEY="${SCW_SECRET_KEY:-}"
  export MINIO_USER="${HETZNER_S3_ACCESS_KEY:-}" MINIO_PASSWORD="${HETZNER_S3_SECRET_KEY:-}"
  export TF_IN_AUTOMATION=1 TF_INPUT=0
  export TF_VAR_location="$HCLOUD_LOCATION" TF_VAR_server_type="$HCLOUD_SERVER_TYPE"
  export TF_VAR_node_count="$NODE_COUNT" TF_VAR_lb_type="$HCLOUD_LB_TYPE"
  # The volume of the data cluster (card DATA-STG) only with the switch on.
  case "${DATA_CLUSTER:-}" in
    on) export TF_VAR_data_volume_gb="$DATA_VOLUME_GB" ;;
    off) export TF_VAR_data_volume_gb=0 ;;
    *) die "DATA_CLUSTER in versions.env must be on or off" ;;
  esac
  export TF_VAR_data_node="$DATA_NODE"
  export TF_VAR_talos_version="$TALOS_VERSION" TF_VAR_kubernetes_version="${KUBERNETES_VERSION#v}"
  export TF_VAR_talos_installer_image="$TALOS_INSTALLER_IMAGE"
  export TF_VAR_retention_days="$BACKUP_LOCK_DAYS"
}

# GET on the Hetzner API; the token goes to curl on stdin (-K -), never on the command line.
hapi() {
  printf 'header = "Authorization: Bearer %s"\n' "$HCLOUD_TOKEN" |
    curl -fsS -K - "https://api.hetzner.cloud/v1/$1"
}

# The only admin source of the firewall (decision of the person, 2026-11-11): the build server's
# fixed public IPv4 address, as one /32, read from the Hetzner API by the server name. The Talos
# API (50000), the Kubernetes API (6443) and ICMP are open to this address only; the Mac reaches
# the APIs through the SSH tunnel over the build server (lib.sh stg_tunnel_up).
buildbox_ipv4() {
  [[ -n "${HCLOUD_TOKEN:-}" ]] || die "HCLOUD_TOKEN is missing (the build server's address comes from the Hetzner API)"
  hapi "servers?name=ruum-buildbox" | jq -r '.servers[0].public_net.ipv4.ip // empty'
}

admin_cidr_of() {
  ipv4_public "$1" || die "the admin address '$1' is not a public IPv4 address"
  printf '["%s/32"]' "$1"
}

admin_cidrs() {
  local ip
  ip="$(buildbox_ipv4)"
  [[ -n "$ip" ]] || die "the build server ruum-buildbox has no public IPv4 address in the Hetzner API"
  admin_cidr_of "$ip"
}

# The targets of the admin tunnel (tunnel.sh tunnel_parse reads them): the build server, and each
# staging node with its public and private IPv4 address, from the Hetzner API.
tunnel_targets() {
  local ip lines
  ip="$(buildbox_ipv4)"
  [[ -n "$ip" ]] || die "the build server ruum-buildbox has no public IPv4 address in the Hetzner API"
  lines="$(printf 'bastion %s\n' "$ip"
    hapi "servers?label_selector=env%3Dstaging%2Crole%3Dnode" |
      jq -r '.servers | sort_by(.name)[] | "node \(.name) \(.public_net.ipv4.ip // "-") \(.private_net[0].ip // "-")"')"
  tunnel_parse "$lines" >&2 || die "unexpected tunnel targets from the Hetzner API"
  printf '%s\n' "$lines"
}

# EGRESS_DENY of the egress proxy (card I-6; crates/ruum-egress README "Address rules"): the
# private network, the pod and service ranges of the cluster, and every public address of
# staging and of the build server (nodes, load balancer, the build server's IPv4 and its IPv6
# /64), from the Hetzner API. The proxy refuses private ranges by itself; the public addresses are
# what only this list denies (a name such as <node IP>.nip.io resolves to one). Comma-separated.
# Each API answer is read on its own and checked (review of I-6, Kimi 4): a failed request, a
# node count other than NODE_COUNT, a node or the build server without its public IPv4 (nodes
# have no IPv6: tofu ipv6_enabled = false; an IPv6 network is added when there is one), a load
# balancer without its IPv4 and IPv6 address, or a build server that is not exactly one stops the
# step, so the list is never silently short.
egress_deny() {
  local nodes lbs bb
  nodes="$(hapi "servers?label_selector=env%3Dstaging%2Crole%3Dnode")" || die "EGRESS_DENY: the Hetzner API did not list the nodes"
  lbs="$(hapi "load_balancers?label_selector=env%3Dstaging")" || die "EGRESS_DENY: the Hetzner API did not list the load balancers"
  bb="$(hapi "servers?name=ruum-buildbox")" || die "EGRESS_DENY: the Hetzner API did not find the build server"
  egress_deny_from "$nodes" "$lbs" "$bb" "$NODE_COUNT"
}

# egress_deny_from NODES_JSON LBS_JSON BUILDBOX_JSON NODE_COUNT: the list from the three API
# answers (tests/run.sh calls it with fixtures).
egress_deny_from() {
  local nodes="$1" lbs="$2" bb="$3" count="$4" list
  jq -e --argjson n "$count" '(.servers | length) == $n and all(.servers[]; .public_net.ipv4.ip)' <<<"$nodes" >/dev/null 2>&1 ||
    die "EGRESS_DENY: the Hetzner API does not list $count staging nodes, each with a public IPv4 address"
  jq -e '(.load_balancers | length) >= 1 and all(.load_balancers[]; .public_net.ipv4.ip and .public_net.ipv6.ip)' <<<"$lbs" >/dev/null 2>&1 ||
    die "EGRESS_DENY: the Hetzner API lists no staging load balancer with a public IPv4 and IPv6 address"
  jq -e '(.servers | length) == 1 and (.servers[0].public_net.ipv4.ip)' <<<"$bb" >/dev/null 2>&1 ||
    die "EGRESS_DENY: the Hetzner API does not list exactly one build server (ruum-buildbox) with a public IPv4 address"
  list="$( {
    printf '%s\n' 10.20.0.0/16 10.244.0.0/16 10.96.0.0/12
    jq -r '.servers[].public_net | .ipv4.ip, (.ipv6.network // empty)' <<<"$nodes"
    jq -r '.load_balancers[].public_net | .ipv4.ip, .ipv6.ip' <<<"$lbs"
    jq -r '.servers[].public_net | .ipv4.ip, (.ipv6.network // empty)' <<<"$bb"
  } | LC_ALL=C sort -u)"
  grep -qvE '^[0-9a-fA-F.:/]+$' <<<"$list" && die "EGRESS_DENY: an entry is not an address or a prefix"
  paste -sd, - <<<"$list"
}

# The build server's Hetzner ID: check-plan.sh refuses any attachment or target that names it.
# Empty when it does not exist.
buildbox_id() {
  hapi "servers?name=ruum-buildbox" | jq -r '.servers[0].id // empty'
}

TALOS_PLACEHOLDER="pending-talos-snapshot"
# The snapshot of this Talos version and schematic (card I-6: the schematic with gVisor). A
# Hetzner label value has at most 63 characters, so the label holds the first 32 hex of the
# schematic ID. Running nodes never take a new snapshot (tofu ignore_changes = [image]).
TALOS_SCHEMATIC_LABEL="${TALOS_SCHEMATIC:0:32}"
talos_image_id() {
  hapi "images?type=snapshot&label_selector=os%3Dtalos%2Cversion%3D${TALOS_VERSION}%2Cschematic%3D${TALOS_SCHEMATIC_LABEL}%2Cenv%3Dstaging" |
    jq -r '[.images[] | select(.status == "available")] | sort_by(.created) | last | .id // empty'
}

# Does the state bucket exist? (HEAD with the Scaleway key on curl's stdin.)
state_bucket_exists() {
  local code
  code="$(printf 'user = "%s:%s"\n' "$SCW_ACCESS_KEY" "$SCW_SECRET_KEY" |
    curl -sS -o /dev/null -w '%{http_code}' -K - --aws-sigv4 "aws:amz:nl-ams:s3" -I \
      "https://s3.nl-ams.scw.cloud/ruum-staging-tfstate")"
  [[ "$code" == 200 ]]
}

# Prepare a root in a private copy of tofu/ and talos/ in the container's /tmp (so a
# local-backend override never lands in the checkout, and the patches stay at ../../talos).
# `tofu init` takes the providers from the image's mirror (tools-image.sh), checked against the
# lock file. Prints the root folder.
prepare_root() {
  local root="$1" backend="$2" dir
  mkdir -p "$TREE/tofu"
  rm -rf "${TREE:?}/tofu/${root:?}" "${TREE:?}/talos"
  cp -R "$HERE/tofu/$root" "$TREE/tofu/$root"
  cp -R "$HERE/talos" "$TREE/talos"
  dir="$TREE/tofu/$root"
  if [[ "$backend" == local ]]; then
    cat >"$dir/backend_override.tf" <<EOF
terraform {
  backend "local" {
    path = "$WORK/local-$root.tfstate"
  }
}
EOF
  fi
  (cd "$dir" && tofu init -input=false -no-color >"$WORK/init-$root.log" 2>&1) ||
    { tail -20 "$WORK/init-$root.log" >&2; die "tofu init failed for $root"; }
  printf '%s' "$dir"
}

# plan_all MODE: writes $WORK/{cluster,persistent}.tfplan (encrypted by OpenTofu), .json and .txt.
# The JSON goes through plan-scrub.jq in a pipe, so the unscrubbed JSON (the prior state with
# the Talos secrets after the first apply) never lands on disk (code review F-5).
plan_all() {
  local mode="$1" backend=s3 image cidrs dir root lock=()
  tofu_env
  # A plan only (no apply) takes no state lock, so it writes nothing to the state bucket.
  [[ "$mode" == plan ]] && lock=(-lock=false)
  if ! state_bucket_exists; then
    [[ "$mode" == plan ]] || die "the state bucket ruum-staging-tfstate does not exist; run deploy/staging/bootstrap-state.sh first (it creates it)"
    backend=local
    echo "NOTE: the state bucket ruum-staging-tfstate does not exist yet; this plan uses an empty local state (bootstrap-state.sh creates the bucket before --apply)."
  fi
  image="$(talos_image_id)"
  if [[ -z "$image" ]]; then
    [[ "$mode" == plan ]] || die "no Talos snapshot for $TALOS_VERSION"
    image="$TALOS_PLACEHOLDER"
  fi
  cidrs="$(admin_cidrs)"
  log "admin source of the firewall (Talos and Kubernetes API): the build server, $cidrs"
  export TF_VAR_talos_image="$image" TF_VAR_admin_cidrs="$cidrs"
  # check-plan.sh compares the firewall rules with this /32 (code review F-4): exactly the build
  # server's address, nothing wider.
  export STG_ADMIN_CIDRS="$cidrs"
  STG_BUILDBOX_ID="$(buildbox_id)"
  export STG_BUILDBOX_ID
  for root in persistent cluster; do
    dir="$(prepare_root "$root" "$backend")"
    if [[ "$root" == cluster ]]; then
      plan_cluster "$dir" ${lock[@]+"${lock[@]}"}
    else
      plan_root "$root" "$dir" ${lock[@]+"${lock[@]}"}
    fi
  done
  hapi pricing >"$WORK/pricing.json"
}

# plan_root ROOT DIR [TOFU PLAN ARGS...]: writes $WORK/ROOT.tfplan, the scrubbed .json and .txt.
plan_root() {
  local root="$1" dir="$2"
  shift 2
  (cd "$dir" && tofu plan -input=false -no-color -lock-timeout=60s "$@" -out="$WORK/$root.tfplan" >"$WORK/plan-$root.log" 2>&1) ||
    { tail -40 "$WORK/plan-$root.log" >&2; die "tofu plan failed for $root"; }
  (cd "$dir" && set -o pipefail && tofu show -json "$WORK/$root.tfplan" | jq -f "$HERE/plan-scrub.jq" >"$WORK/$root.json") ||
    { rm -f "$WORK/$root.json"; die "tofu show -json failed for $root"; }
  (cd "$dir" && tofu show -no-color "$WORK/$root.tfplan" >"$WORK/$root.txt")
}

# plan_cluster DIR [TOFU PLAN ARGS...] (backlog O-21): the Talos resources dial the nodes through
# the admin tunnel (127.0.0.1:1500N, the default of talos_endpoints in tofu/cluster). A Talos
# resource that the plan does not create or change keeps the endpoint of the state, so a plan
# without a Talos change shows no change. When the plan creates or changes one, the root is
# planned again with the tunnel endpoint for exactly those resources. The state JSON holds the
# cluster secrets: it goes from `tofu show -json` straight into talos-access.sh in a pipe, which
# prints only the endpoints; it never lands on disk.
plan_cluster() {
  local dir="$1" keep again
  shift
  keep="$(cd "$dir" && set -o pipefail && tofu show -json | bash "$HERE/talos-access.sh" state-endpoints)" ||
    die "cannot read the Talos endpoints of the cluster state"
  export TF_VAR_talos_endpoints="$keep"
  plan_root cluster "$dir" "$@" ${CLUSTER_TARGETS[@]+"${CLUSTER_TARGETS[@]}"}
  again="$(bash "$HERE/talos-access.sh" keep "$keep" "$WORK/cluster.json")"
  if [[ "$again" != "$keep" ]]; then
    log "the plan creates or changes Talos resources: planning again with the admin tunnel endpoint for them"
    export TF_VAR_talos_endpoints="$again"
    plan_root cluster "$dir" "$@" ${CLUSTER_TARGETS[@]+"${CLUSTER_TARGETS[@]}"}
    [[ "$(bash "$HERE/talos-access.sh" keep "$again" "$WORK/cluster.json")" == "$again" ]] ||
      die "the second plan changes other Talos resources than the first; nothing is applied"
  fi
  log "Talos endpoints kept from the state: $(jq -r 'keys | join(" ") | if . == "" then "none" else . end' <<<"$TF_VAR_talos_endpoints"); every other Talos resource uses the admin tunnel (127.0.0.1:1500N)"
}

report_plan() {
  local rc=0
  for root in persistent cluster; do
    echo "################ tofu plan: $root ################"
    cat "$WORK/$root.txt"
    echo
  done
  echo "################ check-plan ################"
  bash "$HERE/check-plan.sh" "$WORK/persistent.json" || rc=3
  bash "$HERE/check-plan.sh" "$WORK/cluster.json" || rc=3
  bash "$HERE/check-plan.sh" --repo || rc=3
  echo
  echo "################ price (EUR per month) ################"
  bash "$HERE/price.sh" "$WORK/pricing.json" "$WORK/cluster.json" "$WORK/persistent.json" || { [[ $rc -ne 0 ]] || rc=2; }
  return "$rc"
}

# Review 1 B-1: every stg-* server reports empty user data.
check_user_data() {
  local ids id ud
  ids="$(hapi "servers?label_selector=env%3Dstaging%2Crole%3Dnode" | jq -r '.servers[].id')"
  for id in $ids; do
    ud="$(HCLOUD_TOKEN="$HCLOUD_TOKEN" hcloud server describe "$id" -o json | jq -r '.user_data // empty' 2>/dev/null || true)"
    [[ -z "$ud" ]] || die "server $id has user_data; the Talos config must not be in the metadata service"
  done
  log "user_data is empty on every staging node"
}

# Review 2 R-4: the image upload leaves no temporary server or key.
check_no_image_builder() {
  local left
  left="$(hapi "servers?label_selector=apricote.de%2Fcreated-by%3Dhcloud-upload-image" | jq -r '.servers | length')"
  [[ "$left" == 0 ]] || die "hcloud-upload-image left $left temporary server(s); run: hcloud-upload-image cleanup"
}

upload_image() {
  [[ -n "$(talos_image_id)" ]] && return
  log "uploading the Talos $TALOS_VERSION snapshot of schematic $TALOS_SCHEMATIC_LABEL... (temporary $HCLOUD_SERVER_TYPE for about 10 minutes)"
  HCLOUD_TOKEN="$HCLOUD_TOKEN" hcloud-upload-image upload \
    --image-url "$TALOS_IMAGE_URL" --compression xz \
    --location "$HCLOUD_LOCATION" --server-type "$HCLOUD_SERVER_TYPE" \
    --description "talos $TALOS_VERSION schematic $TALOS_SCHEMATIC_LABEL staging" \
    --labels "env=staging,managed-by=up.sh,project=ruum,os=talos,version=$TALOS_VERSION,schematic=$TALOS_SCHEMATIC_LABEL,role=image"
  check_no_image_builder
  [[ -n "$(talos_image_id)" ]] || die "the snapshot upload did not produce an image"
}

# The talosconfig from the state, pointed at the admin tunnel: endpoints 127.0.0.1:1500N (one
# per node, through the build server), nodes by their private IPv4 (the endpoint's apid relays
# over the private network). No node is contacted.
write_talosconfig() {
  local dir tmp
  tofu_env
  tunnel_parse "$(tunnel_targets)" >&2 || die "unexpected tunnel targets"
  dir="$(prepare_root cluster s3)"
  tmp="$TALOSCONFIG_FILE.new"
  (cd "$dir" && tofu output -raw talosconfig) >"$tmp"
  # shellcheck disable=SC2046 # one word per endpoint and node
  talosctl --talosconfig "$tmp" config endpoint $(tunnel_talos_endpoints)
  # shellcheck disable=SC2046
  talosctl --talosconfig "$tmp" config node $(tunnel_talos_nodes)
  chmod 600 "$tmp"
  mv "$tmp" "$TALOSCONFIG_FILE"
  log "talosconfig in $WORK (0600; endpoints $(tunnel_talos_endpoints))"
}

# The kubeconfig from Talos, through the admin tunnel (the Mac opened it; tunnel-relay.sh relays
# it into this container): server https://127.0.0.1:16443, tls-server-name kubernetes (a name in
# the API server certificate).
write_kubeconfig() {
  local first tmp="$KUBECONFIG_FILE.new"
  [[ -n "${STG_TUNNEL_PORTS:-}" ]] || die "the kubeconfig step needs the admin tunnel (lib.sh stg_tunnel_up)"
  [[ -s "$TALOSCONFIG_FILE" ]] || die "no talosconfig in $WORK (step talosconfig)"
  first="$(talosctl --talosconfig "$TALOSCONFIG_FILE" config info -o json | jq -r '.nodes[0] // empty')"
  [[ "$first" =~ $TUNNEL_PRIVATE_RE ]] || die "the talosconfig has no private node address"
  rm -f "$tmp"
  talosctl --talosconfig "$TALOSCONFIG_FILE" -n "$first" kubeconfig --merge=false --force "$tmp" >/dev/null
  tunnel_kube_rewrite "$tmp"
  chmod 600 "$tmp"
  mv "$tmp" "$KUBECONFIG_FILE"
  log "kubeconfig in $WORK (0600; https://127.0.0.1:$TUNNEL_KUBE_PORT through the build server)"
}

# Backlog O-21: the Talos resources reach the nodes only through the admin tunnel, which the Mac
# opens before this step (up.sh --apply). The full phase refuses a plan that creates servers (the
# tunnel does not reach new addresses before ops/tunnel-setup.sh) and a Talos change on a node
# whose tunnel port is not open; the servers phase refuses any Talos change.
require_talos_access() {
  bash "$HERE/talos-access.sh" check "$1" "$WORK/cluster.json" || die "nothing was applied"
}

k() { kubectl --kubeconfig "$KUBECONFIG_FILE" "$@"; }

CLUSTER_SECRET_NAMES="SCW_BACKUP_ACCESS_KEY SCW_BACKUP_SECRET_KEY HETZNER_S3_ACCESS_KEY HETZNER_S3_SECRET_KEY GOOGLE_OAUTH_CLIENT_ID GOOGLE_OAUTH_CLIENT_SECRET MS_OAUTH_CLIENT_ID MS_OAUTH_CLIENT_SECRET STG_ZITADEL_MASTERKEY STG_PG_RUUM_PASSWORD STG_PG_RUUM_APP_PASSWORD STG_PG_ZITADEL_PASSWORD STG_PG_SPICEDB_PASSWORD STG_SPICEDB_PRESHARED_KEY STG_RUUM_TOKEN_SIGNING_KEY STG_RUUM_CONTENT_SIGNING_KEY STG_RCLONE_CRYPT_PASSWORD STG_RCLONE_CRYPT_SALT STG_ALLOWED_EMAILS STG_ALLOWED_UNVERIFIED_EMAILS STG_PLATFORM_ADMINS STG_ACME_EMAIL SCW_DEFAULT_PROJECT_ID SCW_SMTP_SECRET_KEY STG_PG_RUUM_GATEWAY_PASSWORD STG_GATEWAY_TOKEN_KEY STG_EGRESS_CONTROL_TOKEN STG_EGRESS_CONTROL_CA STG_EGRESS_CONTROL_PROXY STG_EGRESS_CONTROL_CLIENT STG_RUUM_RUNTIME_RECORD_KEY STG_REGISTRY_PULL_PASSWORD STG_REGISTRY_PUSH_PASSWORD STG_REGISTRY_SWEEP_PASSWORD STG_RUUM_LOCAL_KEK STG_RUUM_WORKLOAD_TOKEN_KEY STG_GATEWAY_TELEMETRY_TOKEN STG_RUNTIME_JOBS_TOKEN STG_PG_DATA_DBHOST_PASSWORD STG_PG_DATA_POOLER_PASSWORD"

case "$STEP" in
  admin-cidrs)
    read_secrets HCLOUD_TOKEN
    admin_cidrs
    echo
    ;;
  ipv4-check)
    admin_cidr_of "${1:-}"
    echo
    ;;
  tunnel-targets)
    read_secrets HCLOUD_TOKEN
    tunnel_targets
    ;;
  plan)
    read_secrets $TOFU_NAMES
    plan_all plan
    rc=0
    report_plan || rc=$?
    echo
    echo "################ Talos access (backlog O-21) ################"
    access="$(bash "$HERE/talos-access.sh" kind "$WORK/cluster.json")"
    touched="$(bash "$HERE/talos-access.sh" touched "$WORK/cluster.json" | tr '\n' ' ')"
    case "$access" in
      create) echo "the plan creates servers: up.sh --apply applies the servers first (a targeted apply), runs ops/tunnel-setup.sh for their addresses, then applies the rest with the Talos API through the admin tunnel (${touched% })" ;;
      bootstrap) echo "the plan bootstraps the cluster: up.sh --apply applies it through the admin tunnel (${touched% }) and waits for the Kubernetes API of stg-1" ;;
      setup) echo "the plan configures a node whose server exists: up.sh --apply runs ops/tunnel-setup.sh for its address, then applies through the admin tunnel (${touched% })" ;;
      tunnel) echo "the plan changes Talos resources: up.sh --apply applies them through the admin tunnel (${touched% })" ;;
      *) echo "no Talos resource is created or changed" ;;
    esac
    exit "$rc"
    ;;
  talos-access)
    read_secrets
    [[ -s "$WORK/cluster.json" ]] || die "no plan in $WORK (step plan)"
    bash "$HERE/talos-access.sh" kind "$WORK/cluster.json"
    ;;
  apply)
    require_apply
    phase=full
    case "${1:-}" in
      servers) phase=servers ;;
      "") ;;
      *) die "unknown apply argument $1 (servers, or nothing)" ;;
    esac
    read_secrets $TOFU_NAMES
    tofu_env
    upload_image
    # A fresh create applies the servers and what they need first, so that ops/tunnel-setup.sh can
    # let the tunnel reach their new addresses before the Talos resources dial them (O-21).
    [[ "$phase" == servers ]] && CLUSTER_TARGETS=(-target=hcloud_server.node)
    plan_all apply
    report_plan || die "the plan was refused (check-plan or budget); nothing was applied"
    require_talos_access "$phase"
    # Kimi re-check of O-53: never move a load balancer port to a NodePort that no edge Service has.
    KUBECONFIG="$KUBECONFIG_FILE" bash "$HERE/lb-guard.sh" check "$WORK/cluster.json" || die "nothing was applied"
    (cd "$TREE/tofu/persistent" && tofu apply -input=false -no-color -lock-timeout=60s "$WORK/persistent.tfplan")
    (cd "$TREE/tofu/cluster" && tofu apply -input=false -no-color -lock-timeout=60s "$WORK/cluster.tfplan")
    check_user_data
    [[ "$phase" == servers ]] || write_talosconfig
    ;;
  talosconfig)
    read_secrets $TOFU_NAMES
    write_talosconfig
    write_kubeconfig
    ;;
  kubeconfig)
    read_secrets
    write_kubeconfig
    ;;
  platform)
    require_apply
    read_secrets $CLUSTER_SECRET_NAMES $TOFU_NAMES
    tofu_env
    dir="$(prepare_root cluster s3)"
    generation="$(cd "$dir" && tofu output -raw pg_generation)"
    # platform --controller <commit> [--restore-from <generation>]: the deploy controller image of
    # that commit of main (backlog O-34; secrets-push.sh passes the checkout's commit), and
    # bootstrap pg from an older backup path (review 2 R-2).
    restore_from="" controller="" ignore_running=""
    while [[ $# -gt 0 ]]; do
      case "$1" in
        --restore-from)
          restore_from="${2:-}"
          [[ "$restore_from" =~ ^[0-9]{12}$ ]] || die "--restore-from needs a generation of 12 digits (YYYYMMDDHHMM)"
          shift 2 ;;
        --controller)
          controller="${2:-}"
          [[ "$controller" =~ ^[0-9a-f]{40}$ ]] || die "--controller needs a commit of 40 lowercase hex characters"
          shift 2 ;;
        # Admin only: run the step although a deploy runs (k8s/apply.sh refuses otherwise).
        --ignore-running-deploy) ignore_running=yes; shift ;;
        *) die "unknown platform argument $1" ;;
      esac
    done
    [[ -n "$controller" ]] || die "the platform step needs --controller <commit> (the deploy controller image; secrets-push.sh passes it)"
    STG_EGRESS_DENY="$(egress_deny)"
    export STG_EGRESS_DENY
    # The KEK goes on file descriptor 3, the gateway's telemetry credential on 4, the job
    # scheduler's on 5 (printf is a builtin: the values are in no argument list); none of them is
    # exported (UNEXPORTED_SECRET_NAMES).
    KUBECONFIG="$KUBECONFIG_FILE" DEPLOY_CONTROLLER_COMMIT="$controller" RUUM_APPLY_IGNORE_RUNNING_DEPLOY="$ignore_running" \
      bash "$HERE/k8s/apply.sh" "$generation" "$restore_from" 3< <(printf '%s\n' "${STG_RUUM_LOCAL_KEK:-}") \
      4< <(printf '%s\n' "${STG_GATEWAY_TELEMETRY_TOKEN:-}") \
      5< <(printf '%s\n' "${STG_RUNTIME_JOBS_TOKEN:-}")
    unset STG_RUUM_LOCAL_KEK STG_GATEWAY_TELEMETRY_TOKEN STG_RUNTIME_JOBS_TOKEN
    ;;
  zitadel-bootstrap)
    read_secrets GOOGLE_OAUTH_CLIENT_ID GOOGLE_OAUTH_CLIENT_SECRET MS_OAUTH_CLIENT_ID MS_OAUTH_CLIENT_SECRET
    KUBECONFIG="$KUBECONFIG_FILE" bash "$HERE/ops/zitadel-bootstrap.sh" "$@"
    ;;
  check-backup)
    # Code review F-7: WAL push and a base backup into the COMPLIANCE-locked bucket work.
    read_secrets
    KUBECONFIG="$KUBECONFIG_FILE" bash "$HERE/ops/check-backup.sh" "$@"
    ;;
  deploy)
    # The deployer may only write release requests (backlog O-34); the deploy controller in
    # ruum-deploy checks them and runs the migration step and the rollout.
    read_secrets
    KUBECONFIG="$WORK/deployer.kubeconfig" bash "$HERE/ops/release-request.sh" "$@"
    ;;
  status)
    read_secrets $TOFU_NAMES
    WORK="$WORK" KUBECONFIG_FILE="$KUBECONFIG_FILE" bash "$HERE/ops/status-steps.sh" "$@"
    ;;
  destroy-plan | destroy | sweep)
    read_secrets $TOFU_NAMES
    tofu_env
    STG_ADMIN_CIDRS="$(admin_cidrs)"
    STG_BUILDBOX_ID="$(buildbox_id)"
    export STG_ADMIN_CIDRS STG_BUILDBOX_ID
    # The destroy plan needs every root variable; the image does not matter for a destroy.
    TF_VAR_talos_image="$(talos_image_id)"
    export TF_VAR_admin_cidrs="$STG_ADMIN_CIDRS" TF_VAR_talos_image="${TF_VAR_talos_image:-$TALOS_PLACEHOLDER}"
    if state_bucket_exists; then
      prepare_root cluster s3 >/dev/null
      export STG_HAS_STATE=1
    else
      export STG_HAS_STATE=0
    fi
    export WORK HERE TREE
    bash "$HERE/ops/destroy-steps.sh" "$STEP" "$@"
    ;;
  *)
    die "unknown step '$STEP' (admin-cidrs, ipv4-check, tunnel-targets, plan, talos-access, kubeconfig, apply, talosconfig, platform, zitadel-bootstrap, check-backup, deploy, status, destroy-plan, destroy, sweep)"
    ;;
esac

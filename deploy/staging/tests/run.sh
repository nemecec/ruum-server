#!/usr/bin/env bash
# Tests of the staging code that need no cloud account and create nothing (CI job "staging",
# and on the Mac):
#
#   deploy/staging/tests/run.sh            all tests that the installed tools allow
#   deploy/staging/tests/run.sh --rbac-only  offline RBAC fixtures and fake kubectl only
#
# - check-plan.sh accepts a good plan and refuses each bad variant (zone resource, labels,
#   firewall, user_data, DNS names, build server, size, unknown type, variables in the JSON),
#   each mutation of code review F-4 (firewall rules, deletes and replaces, attachments,
#   load balancer targets, object lock, child modules) and of code review 2 G-1 (a foreign
#   firewall ID, apply_to without rules, unknown rules, primary IP assignee), only the build
#   server's /32 as the admin source, apply_to only unchanged on an existing firewall that is
#   updated in place, and (Kimi review) no firewall attachment and no in-place firewall_ids change;
# - plan-scrub.jq removes the prior state and every sensitive value (F-5);
# - the sweep deletes only the staging names (F-6);
# - deploy-chart.sh refuses bad arguments (F-3); the admin address must be a public IPv4;
# - the Mac-only layout: no Mac IP detection, ssh only for the admin tunnel, no build-server
#   address or agent credential path, the checkout read-only in the tools container, rw steps
#   refuse without RUUM_STAGING_APPLY=yes;
# - the admin tunnel: targets, ssh forwards and options, talosconfig endpoints, the kubeconfig
#   rewrite (with kubectl), the restricted key line and the sshd config of the build server;
#   (Kimi review) the control socket fingerprint, the forward checks, the rollback of
#   buildbox-tunnel-user.sh and the relay checks of tunnel-relay.sh;
# - price.sh prices the plan and refuses above the budget;
# - the secret lists: nothing forbidden goes to the cluster, the two lists agree;
# - one Zitadel and SpiceDB pin for the laptop and staging (review 2 U-5);
# - Zitadel's SMTP (backlog O-20): Scaleway on 587 with TLS, the login from auth/zitadel-smtp
#   (no password in the values), the verified sender domain, the same values in the bootstrap,
#   the SMTP key comes from the person (not secrets-init.sh) and up.sh stops without it; with
#   helm and the chart repository: the rendered Zitadel setup job and deployment read it;
# - check-plan.sh --repo; up.sh --apply refuses without RUUM_STAGING_APPLY=yes;
# - with helm: lint and render both charts, digests required, never production Let's Encrypt;
#   the ruum-server env of the chart and of ruum-server-env matches what the server reads
#   (tests/server-env.sh against crates/ruum-server/env-names.txt);
# - updates without downtime (backlog O-25, O-26): ruum-server two replicas, rolling update with
#   maxUnavailable 0, RUUM_MIGRATE=false, preStop pause, drain, disruption budget; the migration
#   Job (only when deploy-chart.sh asks for it; ruum-server migrate; not behind the Service; only
#   DATABASE_URL); the edge DaemonSet with surge, certificates in Kubernetes Secrets, the edge's
#   namespaced rights; the deploy controller runs the Jobs in ruum; deploy-chart.sh migrates first;
# - the Kimi review of O-25: the migration Job reads the owner's DSN from ruum-migrate-db and the
#   serving pods never do; ruum-server-env holds ruum_app's DSN, written after the grants; the
#   grants (with docker: against postgres:17) give ruum_app data rights only and no write on
#   _sqlx_migrations; --rollback goes only to the previous release (ruum-release `previous`);
#   the deploy lock (a fake kubectl) and its place around the read, the migration and helm;
# - the deploy controller (backlog O-34, decision 0008-2): the deployer may only write release
#   requests (ops/rbac-check.sh on the rendered manifests, and each way it could get more is
#   refused: a pod or Job in ruum, a Secret, pods/log, a ClusterRole, a wildcard...); the live
#   check with a fake kubectl; ops/release-request.sh writes the request and follows its outcome
#   (a fake kubectl); deploy-chart.sh runs only in the controller; the controller's chart and
#   rights; with go or docker: the controller's own tests (it refuses an unsigned digest, a commit
#   off main, an older commit without a rollback...);
# - with docker: the rendered Caddyfile adapts (caddy adapt --validate; without the storage
#   block, which only the edge image has);
# - with docker: the edge's init container wait-api-server runs in the edge's base image against
#   a stand-in API server with a private CA (review of O-53): it trusts the cluster CA, refuses
#   a certificate it cannot verify, and gives up on a closed port;
# - Talos through the admin tunnel (backlog O-21): talos-access.sh (the plan's kind, the touched
#   Talos resources, the endpoints kept from the state without printing another state value, the
#   checks of the servers and full phases), steps.sh and up.sh in the right order, the tunnel
#   waits (Talos API of new nodes, Kubernetes API after the bootstrap);
# - with tofu: fmt and validate of both roots; the Talos endpoints of tofu/cluster
#   (tests/talos-endpoints.sh); with tofu and talosctl: the machine config of
#   every node, rendered by the Talos provider, passes talosctl validate (tests/talos-validate.sh).
# - (card ERR-1) ops/error-log-check.sh: kinds of ERROR lines without values, counts, the
#   threshold, a fake kubectl (tests/error-log.sh);
# - (card REL-1) release.sh: the checks of the commits (author, Co-Authored-By, gitleaks), the
#   order of the steps, one rerun of an infrastructure or known flaky CI failure, the dispatch of
#   images.yml, the repeats of the platform step, stop at the first failure, no token printed
#   (tests/release.sh: a local origin, fake gh, docker and staging steps);
# - (card REL-2) ops/netpol-probe.sh: a probe without an answer runs again (bounded), a path still
#   without one is an INFRA line (exit 2), only a wrong answer is a FAIL (tests/netpol-probe.sh:
#   a fake kubectl and nc);
# - (card O-NATS) ops/nats-remove.sh: the platform step takes only the workload away; the volume
#   goes by hand, after a proof that it holds no stream (tests/nats-remove.sh: a fake cluster);
# - (card SBX-1) ops/first-sandbox-check.sh and testapps/node22-secret: the redaction in the pod's
#   log and the node's CRI file, the write to /proc/1/fd/1, the launch ledger, the server log, the
#   hand-made copy (I620-8) and the wake, with a fake kubectl, talosctl and curl
#   (tests/first-sandbox.sh);
# - (card I6-15) ops/one-pod-check.sh: one pod per app deployment and environment, ending pods
#   not counted, a failed read fails closed, with a fake kubectl (tests/one-pod.sh);
# - (card OPS-9) a changed Secret or CA restarts what reads it, the alarm before the Postgres CA
#   ends, the renewal of Zitadel's token, the restore test, pinned actions (tests/ops9.sh);
# - (card CISAFE) an image is scanned before it is public, and only a job that builds nothing may publish
#   (tests/workflows.sh); a check that could not look fails, and scripts that run twice (tests/honest-checks.sh);
# - (card RT-DEPLOY) ops/runtime-api-check.sh: the sandbox found by the app's identity only, the
#   copied-token check with its pipe status and log line, the binding check with forged Hosts,
#   with a fake kubectl and curl (tests/runtime-api-check.sh);
# - (card OPS-12) ops/app-call.sh and its use in the checks: a test app without a place in its space is
#   waited for or BLOCKED, never a pass; the apps that status.sh wakes (tests/app-call.sh);
#   ops/image-gc-check.sh: every image of the nodes can be pulled again (tests/image-gc.sh);
# - (backlog T-242) ops/report-headers-check.sh: the report pages' Referrer-Policy and
#   frame-ancestors, the gateway's answer on /.ruum-report/*, the site-wide header, a failed
#   request and no certificate, with a fake curl and openssl (tests/report-headers.sh);
# - (backlog T-326, card REPORT-5) ops/report-replicas-check.sh: both orders of the two gateway
#   pods, a per-pod store, the missing credential, a frame, one ready pod, no value printed, with
#   a fake kubectl and curl (tests/report-replicas.sh);
# - (backlog T-348, card REPORT-6) ops/report-edge-check.sh: a filing and a handoff through
#   the edge whose client address the gateway took from the edge, a used-up allowance, the
#   gateway's warning in any pod's log, rotated and unreadable logs, changed pods, no value printed, with a fake kubectl, curl and openssl (tests/report-edge.sh);
# - (card APP-HEAL) ops/image-heal-check.sh: a lost app image comes back, with a fake kubectl and
#   curl (tests/image-heal.sh);
# - (card LR-5b) ops/always-on-check.sh: the look changes nothing, a node with a database is not touched
#   without a word of the person, the node always goes back into scheduling (tests/always-on.sh);
# - (backlog T-327, card REPORT-5) the connection budget of the platform cluster in README.md
#   against the charts and the code (tests/connection-budget.sh);
# - (card RT-GATE) no file of the staging deploy turns the runtime API's caller network check off
#   (RUUM_RUNTIME_CALLER_NETWORK other than core, its test-only value, the old
#   setting of R-3 that only refused to start; tests/runtime-network.sh with its self-test);
# helm and tofu come from PATH (CI: setup.sh) or, when they are not there and Docker is, from the
# tools image (tools-image.sh, the same pins).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
ROOT="$(cd "$STG/../.." && pwd)"
FIX="$HERE/fixtures"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export PATH="$HOME/.local/bin:$PATH"
failed=0
# The build server's public IPv4 as steps.sh gives it to check-plan.sh (a documentation address here).
export STG_ADMIN_CIDRS='["203.0.113.10/32"]'
export STG_BUILDBOX_ID=99999
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

# expect CODE DESCRIPTION COMMAND...
expect() {
  local want="$1" what="$2" got
  shift 2
  "$@" >"$TMP/out" 2>&1
  got=$?
  if [[ "$got" == "$want" ]]; then ok "$what"; else bad "$what (exit $got, want $want)"; sed 's/^/     /' "$TMP/out" | head -20; fi
}

# A strictly offline subset: only static fixtures and the generated fake kubectl.
if [[ "${1:-}" == --rbac-only ]]; then
  awk '/^echo "== observer static completeness/ {copy=1}
       /^echo "== the deploy controller image/ {copy=0}
       copy {print}' "$HERE/run.sh" >"$TMP/rbac-tests.sh"
  # shellcheck disable=SC1091 # generated from this file above
  source "$TMP/rbac-tests.sh"
  exit "$failed"
fi

# mutate NAME JQ: a variant of the good plan.
mutate() { jq "$2" "$FIX/plan-good.json" >"$TMP/$1.json"; echo "$TMP/$1.json"; }

echo "== check-plan.sh"
expect 0 "a good plan passes" bash "$STG/check-plan.sh" "$FIX/plan-good.json"
expect 3 "refuses an hcloud_zone resource" bash "$STG/check-plan.sh" "$(mutate zone '.resource_changes += [{"address":"hcloud_zone.x","mode":"managed","type":"hcloud_zone","change":{"actions":["create"],"after":{"name":"ruum.space","labels":{"env":"staging","managed-by":"tofu"}}}}]')"
expect 3 "refuses a zone delete" bash "$STG/check-plan.sh" "$(mutate zonedel '.resource_changes += [{"address":"hcloud_zone.x","mode":"managed","type":"hcloud_zone","change":{"actions":["delete"],"before":{"name":"ruum.space"},"after":null}}]')"
expect 3 "refuses an unlabelled server" bash "$STG/check-plan.sh" "$(mutate nolabel '(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-1\"]") | .change.after.labels) = {"role":"node"}')"
expect 3 "refuses an unlabelled DNS record" bash "$STG/check-plan.sh" "$(mutate rrlabel '(.resource_changes[] | select(.type == "hcloud_zone_rrset") | .change.after.labels) = null')"
expect 3 "refuses a server without firewall_ids" bash "$STG/check-plan.sh" "$(mutate nofw '(.resource_changes[] | select(.type == "hcloud_server") | .change.after_unknown) = {}')"
expect 3 "refuses a server with user_data" bash "$STG/check-plan.sh" "$(mutate ud '(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-2\"]") | .change.after.user_data) = "machine: {}"')"
expect 3 "refuses unknown user_data" bash "$STG/check-plan.sh" "$(mutate udu '(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-2\"]") | .change.after_unknown.user_data) = true')"
expect 3 "refuses a production DNS name" bash "$STG/check-plan.sh" "$(mutate apex '(.resource_changes[] | select(.address == "hcloud_zone_rrset.r[\"staging-A\"]") | .change.after.name) = "@"')"
expect 3 "refuses a notify.staging record" bash "$STG/check-plan.sh" "$(mutate notify '(.resource_changes[] | select(.address == "hcloud_zone_rrset.r[\"staging-A\"]") | .change.after) |= (.name = "notify.staging" | .type = "MX")')"
expect 3 "refuses anything named buildbox" bash "$STG/check-plan.sh" "$(mutate bb '(.resource_changes[] | select(.type == "hcloud_firewall") | .change.after.name) = "ruum-buildbox"')"
expect 3 "refuses five servers" bash "$STG/check-plan.sh" "$(mutate five '.planned_values.root_module.resources += [range(2) | {"type":"hcloud_server","values":{"server_type":"cx23","location":"hel1"}}]')"
expect 3 "refuses another server type" bash "$STG/check-plan.sh" "$(mutate type '(.resource_changes[] | select(.type == "hcloud_server") | .change.after.server_type) = "cpx22"')"
expect 3 "refuses an unknown resource type" bash "$STG/check-plan.sh" "$(mutate unknown '.resource_changes += [{"address":"hcloud_volume_attachment.x","mode":"managed","type":"hcloud_volume_attachment","change":{"actions":["create"],"after":{}}}]')"
expect 3 "refuses a non-staging bucket" bash "$STG/check-plan.sh" "$(mutate bucket '(.resource_changes[] | select(.type == "minio_s3_bucket") | .change.after.bucket) = "ruum-prod-blobs"')"
expect 3 "refuses deleting a backup bucket" bash "$STG/check-plan.sh" "$(mutate bdel '.resource_changes += [{"address":"scaleway_object_bucket.backup[\"pg_backup\"]","mode":"managed","type":"scaleway_object_bucket","change":{"actions":["delete"],"before":{"name":"ruum-staging-pg-backup","tags":{"env":"staging","managed-by":"tofu"}},"after":null}}]')"
expect 1 "refuses a plan JSON that holds the variables" bash "$STG/check-plan.sh" "$(mutate vars '. + {"variables":{"scrub_probe_0":{"value":"SCRUB-PROBE-0"}}}')"
expect 0 "check-plan --repo: no HCLOUD_TOKEN, Stripe key or full Scaleway key in cluster or CI files" bash "$STG/check-plan.sh" --repo

echo "== check-plan.sh: code review F-4"
cp="$STG/check-plan.sh"
FW='(.resource_changes[] | select(.type == "hcloud_firewall") | .change.after.rule)'
expect 3 "refuses a firewall rule from 0.0.0.0/0" bash "$cp" "$(mutate fw4 "${FW}[1].source_ips += [\"0.0.0.0/0\"]")"
expect 3 "refuses a firewall rule from ::/0" bash "$cp" "$(mutate fw6 "${FW}[2].source_ips = [\"::/0\"]")"
expect 3 "refuses a firewall rule from 0.0.0.0/1" bash "$cp" "$(mutate fw1 "${FW}[0].source_ips = [\"0.0.0.0/1\"]")"
RULE_ANY='{"direction":"in","protocol":"tcp","port":"any","source_ips":["203.0.113.10/32"],"destination_ips":[]}'
expect 3 "refuses a new rule with port any" bash "$cp" "$(mutate fwany "$FW += [$RULE_ANY]")"
expect 3 "refuses a udp rule" bash "$cp" "$(mutate fwudp "${FW}[1].protocol = \"udp\"")"
expect 3 "refuses another tcp port" bash "$cp" "$(mutate fw22 "${FW}[1].port = \"22\"")"
expect 3 "refuses an outbound rule" bash "$cp" "$(mutate fwout "${FW}[0].direction = \"out\"")"
expect 3 "refuses firewall sources unknown at plan time" bash "$cp" "$(mutate fwunk '(.resource_changes[] | select(.type == "hcloud_firewall") | .change.after_unknown.rule[0].source_ips) = true')"
expect 3 "refuses firewall apply_to" bash "$cp" "$(mutate fwapply '(.resource_changes[] | select(.type == "hcloud_firewall") | .change.after.apply_to) = [{"server":1}]')"
expect 3 "refuses firewall rules without STG_ADMIN_CIDRS" env -u STG_ADMIN_CIDRS bash "$cp" "$FIX/plan-good.json"
expect 3 "refuses firewall rules from another address than the build server" env STG_ADMIN_CIDRS='["203.0.113.11/32"]' bash "$cp" "$FIX/plan-good.json"
expect 1 "refuses STG_ADMIN_CIDRS of 0.0.0.0/0" env STG_ADMIN_CIDRS='["0.0.0.0/0"]' bash "$cp" "$FIX/plan-good.json"
expect 1 "refuses STG_ADMIN_CIDRS wider than one host (/31)" env STG_ADMIN_CIDRS='["203.0.113.10/31"]' bash "$cp" "$FIX/plan-good.json"
expect 1 "refuses STG_ADMIN_CIDRS without a prefix" env STG_ADMIN_CIDRS='["203.0.113.10"]' bash "$cp" "$FIX/plan-good.json"
expect 1 "refuses STG_ADMIN_CIDRS with an IPv6 /64" env STG_ADMIN_CIDRS='["2a01:4f8:c015:3c76::/64"]' bash "$cp" "$FIX/plan-good.json"
expect 1 "refuses STG_ADMIN_CIDRS with an IPv6 /128" env STG_ADMIN_CIDRS='["2a01:4f8::1/128"]' bash "$cp" "$FIX/plan-good.json"
expect 1 "refuses STG_ADMIN_CIDRS with two addresses" env STG_ADMIN_CIDRS='["203.0.113.10/32","203.0.113.11/32"]' bash "$cp" "$FIX/plan-good.json"
expect 1 "refuses STG_ADMIN_CIDRS with an octet above 255" env STG_ADMIN_CIDRS='["203.0.113.300/32"]' bash "$cp" "$FIX/plan-good.json"
expect 3 "refuses a rule with the build server and a second /32" bash "$cp" "$(mutate fwtwo "${FW}[1].source_ips += [\"203.0.113.11/32\"]")"
expect 3 "refuses a rule with the build server's /24" bash "$cp" "$(mutate fw24 "${FW}[1].source_ips = [\"203.0.113.0/24\"]")"
expect 3 "refuses deleting the firewall" bash "$cp" "$(mutate fwdel '(.resource_changes[] | select(.type == "hcloud_firewall") | .change) |= (.actions = ["delete"] | .before = .after | .after = null)')"
expect 3 "refuses replacing the firewall" bash "$cp" "$(mutate fwrep '(.resource_changes[] | select(.type == "hcloud_firewall") | .change) |= (.actions = ["delete","create"] | .before = .after)')"
expect 0 "accepts replacing the firewall with --allow-replace" bash "$cp" "$TMP/fwrep.json" --allow-replace
expect 3 "refuses replacing a server" bash "$cp" "$(mutate srvrep '(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-1\"]") | .change) |= (.actions = ["create","delete"] | .before = (.after + {"id":"111"}))')"
expect 3 "refuses deleting a server" bash "$cp" "$(mutate srvdel '(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-3\"]") | .change) |= (.actions = ["delete"] | .before = (.after + {"id":"113"}) | .after = null)')"
expect 0 "accepts deleting a server with --allow-delete (the destroy plan)" bash "$cp" "$TMP/srvdel.json" --allow-delete
# Card OPS-9 (OPS-5): no resource that holds data or keys goes in a normal plan, whatever its type.
gone() { # gone <type>: the changes of the type become deletes
  printf '(.resource_changes[] | select(.type == "%s") | .change) |= (.actions = ["delete"] | .before = .after | .after = null)' "$1"
}
swapped() { # swapped <type>: they become replaces
  printf '(.resource_changes[] | select(.type == "%s") | .change) |= (.actions = ["delete","create"] | .before = .after)' "$1"
}
for t in minio_s3_bucket talos_machine_secrets terraform_data hcloud_network hcloud_load_balancer hcloud_primary_ip; do
  expect 3 "refuses deleting $t" bash "$cp" "$(mutate "del-$t" "$(gone "$t")")"
  grep -qF 'only the destroy plan deletes it' "$TMP/out" || bad "deleting $t: refused for another reason"
  expect 0 "accepts deleting $t with --allow-delete (the destroy plan)" bash "$cp" "$TMP/del-$t.json" --allow-delete
  expect 3 "refuses replacing $t" bash "$cp" "$(mutate "rep-$t" "$(swapped "$t")")"
done
for t in minio_s3_bucket talos_machine_secrets terraform_data; do
  expect 3 "refuses replacing $t also with --allow-replace" bash "$cp" "$TMP/rep-$t.json" --allow-replace
  grep -qF 'no option lets this through' "$TMP/out" || bad "replacing $t with --allow-replace: refused for another reason"
  expect 3 "refuses replacing $t also with --allow-delete" bash "$cp" "$TMP/rep-$t.json" --allow-delete
  grep -qF 'no option lets this through' "$TMP/out" || bad "replacing $t with --allow-delete: refused for another reason"
done
expect 0 "accepts replacing the load balancer service (it holds nothing)" bash "$cp" "$(mutate rep-lbs "$(swapped hcloud_load_balancer_service)")"
ATT='{"address":"hcloud_firewall_attachment.x","mode":"managed","type":"hcloud_firewall_attachment","change":{"actions":["create"],"before":null,"after":ATTAFTER,"after_unknown":{"id":true,"firewall_id":true}}}'
expect 3 "refuses a firewall attachment to the build server" bash "$cp" "$(mutate attbb ".resource_changes += [${ATT/ATTAFTER/{\"server_ids\":[99999],\"label_selectors\":null}}]")"
expect 3 "refuses a firewall attachment to a server outside the plan" bash "$cp" "$(mutate attout ".resource_changes += [${ATT/ATTAFTER/{\"server_ids\":[4242],\"label_selectors\":null}}]")"
expect 3 "refuses a firewall attachment by another label selector" bash "$cp" "$(mutate attsel ".resource_changes += [${ATT/ATTAFTER/{\"server_ids\":[],\"label_selectors\":[\"env=prod\"]}}]")"
# Kimi review F1: no standalone firewall attachment at all, in any action, to any firewall.
FW77='(.resource_changes[] | select(.type == "hcloud_firewall") | .change) |= (.actions = ["update"] | .before = (.after + {"id":"77"}) | .after.id = "77")
  | (.resource_changes[] | select(.type == "hcloud_server") | .change) |= (.after.firewall_ids = [77] | .after_unknown.firewall_ids = [false])'
expect 3 "refuses a firewall attachment to a server of the plan" bash "$cp" "$(mutate attin "$FW77 | (.resource_changes[] | select(.address == \"hcloud_server.node[\\\"stg-1\\\"]\") | .change) |= (.actions = [\"no-op\"] | .before = (.after + {\"id\":4243}) | .after.id = 4243) | .resource_changes += [${ATT/ATTAFTER/{\"server_ids\":[4243],\"label_selectors\":null}}]")"
ATTX='{"address":"hcloud_firewall_attachment.x","mode":"managed","type":"hcloud_firewall_attachment","change":{"actions":ATTACTS,"before":ATTBEFORE,"after":ATTAFTER,"after_unknown":{}}}'
ATTB='{"id":5,"firewall_id":999999,"server_ids":[4243],"label_selectors":null}'
ATTA='{"id":5,"firewall_id":999999,"server_ids":[4243],"label_selectors":null}'
a="${ATTX/ATTACTS/[\"create\"]}"; a="${a/ATTBEFORE/null}"; a="${a/ATTAFTER/$ATTA}"
expect 3 "refuses a firewall attachment of a foreign firewall ID (create)" bash "$cp" "$(mutate attfw "$FW77 | .resource_changes += [$a]")"
a="${ATTX/ATTACTS/[\"update\"]}"; a="${a/ATTBEFORE/${ATTB/4243/4241}}"; a="${a/ATTAFTER/$ATTA}"
expect 3 "refuses a firewall attachment update" bash "$cp" "$(mutate attupd "$FW77 | .resource_changes += [$a]")"
a="${ATTX/ATTACTS/[\"delete\"]}"; a="${a/ATTBEFORE/$ATTB}"; a="${a/ATTAFTER/null}"
expect 3 "refuses a firewall attachment delete" bash "$cp" "$(mutate attdel "$FW77 | .resource_changes += [$a]")"
a="${ATTX/ATTACTS/[\"no-op\"]}"; a="${a/ATTBEFORE/$ATTB}"; a="${a/ATTAFTER/$ATTB}"
expect 0 "accepts an unchanged (no-op) firewall attachment" bash "$cp" "$(mutate attnoop "$FW77 | .resource_changes += [$a]")"
# Kimi review F1: the firewall_ids of a server that exists never change in place.
# refuses_with PATTERN DESCRIPTION PLAN [OPTIONS]: exit 3 and a refusal line that matches PATTERN.
refuses_with() {
  local pat="$1" what="$2"
  shift 2
  expect 3 "$what" bash "$cp" "$@"
  grep -qE -- "$pat" "$TMP/out" || bad "$what: no refusal that matches '$pat'"
}
UPD1='(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-1\"]") | .change) |= (.actions = ["update"] | .before = (.after + {"id": 4241}) | .after.id = 4241)'
SRV1='(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-1\"]") | .change)'
refuses_with 'stg-1.*in place' "refuses removing the firewall from an existing server" "$(mutate fwrm "$FW77 | $UPD1 | $SRV1.after.firewall_ids = []")"
refuses_with 'stg-1.*in place' "refuses adding the firewall again to an existing server ([77] -> [77, 77])" "$(mutate fwadd2 "$FW77 | $UPD1 | $SRV1.after.firewall_ids = [77, 77]")"
refuses_with 'stg-1.*in place' "refuses moving an existing server to the staging firewall ([76] -> [77])" "$(mutate fwmove "$FW77 | $UPD1 | $SRV1.before.firewall_ids = [76]")"
refuses_with 'stg-1.*in place' "refuses an existing server whose firewall_ids become unknown" "$(mutate fwunk2 "$UPD1 | $SRV1.after_unknown.firewall_ids = true")"
refuses_with 'stg-1.*creates no firewall' "refuses a created server with an unknown firewall ID when the plan creates no firewall" "$(mutate fwunk3 "$FW77 | $SRV1.after_unknown.firewall_ids = true")"
expect 0 "accepts an existing server updated in place with the same firewall_ids" bash "$cp" "$(mutate fwsame "$FW77 | $UPD1 | $SRV1.before.labels.role = \"old\"")"
expect 0 "accepts replacing a server with --allow-replace (created anew with the staging firewall)" bash "$cp" "$(mutate srvrep77 "$FW77 | $UPD1 | $SRV1 |= (.actions = [\"delete\",\"create\"] | .after.id = null)")" --allow-replace
LBT='(.resource_changes[] | select(.type == "hcloud_load_balancer_target") | .change.after)'
expect 3 "refuses a load balancer target by a wider label selector" bash "$cp" "$(mutate lbsel "$LBT.label_selector = \"env=staging\"")"
expect 3 "refuses a load balancer target by another label selector" bash "$cp" "$(mutate lbsel2 "$LBT.label_selector = \"role=node\"")"
expect 3 "refuses a load balancer target by IP" bash "$cp" "$(mutate lbip "$LBT |= (.type = \"ip\" | .ip = \"203.0.113.7\" | .label_selector = null)")"
expect 3 "refuses a load balancer target on the build server" bash "$cp" "$(mutate lbbb "$LBT |= (.type = \"server\" | .server_id = 99999 | .label_selector = null)")"
LOCK='(.resource_changes[] | select(.type == "scaleway_object_bucket_lock_configuration") | .change.after.rule[0].default_retention[0])'
expect 3 "refuses a GOVERNANCE lock" bash "$cp" "$(mutate lockgov "$LOCK.mode = \"GOVERNANCE\"")"
expect 3 "refuses a 1-day lock" bash "$cp" "$(mutate lock1 "$LOCK.days = 1")"
expect 3 "refuses a longer lock than planned" bash "$cp" "$(mutate lock30 "$LOCK.days = 30")"
expect 3 "refuses a lock in years" bash "$cp" "$(mutate lockyr "$LOCK |= (.days = null | .years = 1)")"
expect 3 "refuses deleting the lock" bash "$cp" "$(mutate lockdel '(.resource_changes[] | select(.type == "scaleway_object_bucket_lock_configuration") | .change) |= (.actions = ["delete"] | .before = .after | .after = null)')"
expect 3 "refuses five servers when two are in a child module" bash "$cp" "$(mutate child '.planned_values.root_module.child_modules = [{"address":"module.extra","resources":[range(2) | {"type":"hcloud_server","values":{"server_type":"cx23","location":"hel1"}}]}]')"
expect 1 "refuses a plan JSON that holds the prior state" bash "$cp" "$(mutate prior '. + {"prior_state":{"values":{}}}')"

echo "== check-plan.sh: code review 2 G-1"
expect 3 "refuses a server with a known firewall ID that is not the staging firewall" bash "$cp" "$(mutate fwforeign '(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-1\"]") | .change) |= (.after.firewall_ids = [42] | .after_unknown.firewall_ids = [false])')"
expect 3 "refuses a server with a known foreign firewall ID next to an unknown one" bash "$cp" "$(mutate fwmix '(.resource_changes[] | select(.address == "hcloud_server.node[\"stg-1\"]") | .change) |= (.after.firewall_ids = [null, 42] | .after_unknown.firewall_ids = [true, false])')"
expect 0 "accepts servers with the ID of the staging firewall of this plan" bash "$cp" "$(mutate fwown "$FW77")"
expect 3 "refuses a firewall with no rules and apply_to" bash "$cp" "$(mutate fwnorules '(.resource_changes[] | select(.type == "hcloud_firewall") | .change) |= (.after.rule = [] | .after.apply_to = [{"label_selector":"env=prod"}] | .after_unknown.rule = [])')"
expect 3 "refuses firewall apply_to unknown at plan time" bash "$cp" "$(mutate fwapplyu '(.resource_changes[] | select(.type == "hcloud_firewall") | .change.after_unknown.apply_to) = true')"
expect 3 "refuses firewall rules wholly unknown at plan time" bash "$cp" "$(mutate fwruleu '(.resource_changes[] | select(.type == "hcloud_firewall") | .change) |= (.after.rule = [] | .after_unknown.rule = true)')"
expect 3 "refuses one firewall rule unknown at plan time" bash "$cp" "$(mutate fwrule1u '(.resource_changes[] | select(.type == "hcloud_firewall") | .change) |= (.after.rule += [null] | .after_unknown.rule += [true])')"
expect 3 "refuses a primary IP assigned to the build server" bash "$cp" "$(mutate pipbb '(.resource_changes[] | select(.address == "hcloud_primary_ip.v4[\"stg-1\"]") | .change.after.assignee_id) = 99999')"
expect 3 "refuses a primary IP assigned to a server outside the plan" bash "$cp" "$(mutate pipout '(.resource_changes[] | select(.address == "hcloud_primary_ip.v4[\"stg-1\"]") | .change.after.assignee_id) = 4242')"
expect 0 "accepts a primary IP assigned to a server of this plan" bash "$cp" "$(mutate pipin "$FW77"' | (.resource_changes[] | select(.address == "hcloud_server.node[\"stg-1\"]") | .change) |= (.actions = ["update"] | .before = (.after + {"id":4243}) | .after.id = 4243) | (.resource_changes[] | select(.address == "hcloud_primary_ip.v4[\"stg-1\"]") | .change.after.assignee_id) = 4243')"

echo "== check-plan.sh: apply_to of an existing firewall (2026-11-11)"
# The servers exist (IDs 4241-4243) and carry the existing firewall 77; Hetzner reports them in
# apply_to. The firewall rules change in place (the admin source moves to the build server).
EXIST='(.resource_changes[] | select(.type == "hcloud_server")) |= (.change |= (.actions = ["no-op"] | .after.id = (4240 + (.after.name | ltrimstr("stg-") | tonumber)) | .before = .after | .after_unknown = {}))
  | (.resource_changes[] | select(.type == "hcloud_firewall") | .change) |= (.actions = ["update"] | .after.id = "77"
      | .after.apply_to = [{"label_selector":"","server":4241},{"label_selector":"","server":4242},{"label_selector":"","server":4243}]
      | .before = (.after | .rule = [.rule[] | .source_ips = ["198.51.100.20/32"]]) | .after_unknown = {})'
expect 0 "accepts an existing firewall whose apply_to stays the same and lists the plan's servers" bash "$cp" "$(mutate apkept "$EXIST")"
FWC='(.resource_changes[] | select(.type == "hcloud_firewall") | .change)'
S4244='{"label_selector":"","server":4244}'
SOUT='{"label_selector":"","server":4242424}'
SEL='{"label_selector":"env=staging,role=node","server":null}'
expect 3 "refuses apply_to that adds a server" bash "$cp" "$(mutate apadd "$EXIST | $FWC.after.apply_to += [$S4244]")"
expect 3 "refuses unchanged apply_to with a server outside the plan" bash "$cp" "$(mutate apout "$EXIST | $FWC |= (.before.apply_to += [$SOUT] | .after.apply_to += [$SOUT])")"
expect 3 "refuses unchanged apply_to that lists the build server" env STG_BUILDBOX_ID=4243 bash "$cp" "$TMP/apkept.json"
expect 3 "refuses unchanged apply_to with a label selector" bash "$cp" "$(mutate apsel "$EXIST | $FWC |= (.before.apply_to += [$SEL] | .after.apply_to += [$SEL])")"
expect 3 "refuses apply_to on a new firewall (no before)" bash "$cp" "$(mutate apnew "$EXIST | $FWC |= (.actions = [\"create\"] | .before = null)")"
expect 3 "refuses apply_to of an existing firewall that is unknown at plan time" bash "$cp" "$(mutate apunk "$EXIST | $FWC.after_unknown.apply_to = [{\"server\":true}]")"
expect 3 "refuses the existing firewall's rules from the old address" bash "$cp" "$(mutate apold "$EXIST | $FWC.after.rule[0].source_ips = [\"198.51.100.20/32\"]")"
# Kimi review F2: apply_to that loses servers, or is cleared, is refused (checked before or after).
expect 3 "refuses apply_to that removes one server" bash "$cp" "$(mutate aprm1 "$EXIST | $FWC.after.apply_to |= .[1:]")"
expect 3 "refuses clearing apply_to ([])" bash "$cp" "$(mutate apclr "$EXIST | $FWC.after.apply_to = []")"
expect 3 "refuses clearing apply_to (null)" bash "$cp" "$(mutate apnull "$EXIST | $FWC.after.apply_to = null")"
# Kimi review F3: a replace is a new firewall, so its apply_to is refused even with --allow-replace.
expect 3 "refuses apply_to on a replaced firewall (--allow-replace)" bash "$cp" "$(mutate aprep "$EXIST | $FWC |= (.actions = [\"delete\",\"create\"] | .after.id = null | .after_unknown = {\"id\":true})")" --allow-replace
expect 3 "refuses apply_to on a replaced firewall (create,delete, --allow-replace)" bash "$cp" "$(mutate aprep2 "$EXIST | $FWC |= (.actions = [\"create\",\"delete\"] | .after.id = null | .after_unknown = {\"id\":true})")" --allow-replace

bash "$STG/price.sh" "$FIX/pricing.json" "$TMP/child.json" >"$TMP/out" 2>&1
grep -qE "server cx23 \(hel1\) +5 " "$TMP/out" && ok "price.sh counts the servers of child modules" || { bad "price.sh child modules"; cat "$TMP/out"; }

echo "== plan-scrub.jq (code review F-5)"
# Probe values in the places where a real plan holds secrets. The key names and values are
# plain probes (scrub_probe_N, SCRUB-PROBE-N), so secret scanners do not read them as credentials.
jq '. + {"variables":{"scrub_probe_1":{"value":"SCRUB-PROBE-1"}},
         "prior_state":{"values":{"root_module":{"resources":[{"type":"talos_machine_secrets","values":{"scrub_probe_2":"SCRUB-PROBE-2"}}]}}},
         "configuration":{"provider_config":{"x":{"expressions":{"scrub_probe_3":{"constant_value":"SCRUB-PROBE-3"}}}}},
         "output_changes":{"talosconfig":{"actions":["no-op"],"before":"SCRUB-PROBE-4","after":"SCRUB-PROBE-4","before_sensitive":true,"after_sensitive":true}}}
    | .resource_changes += [
        {"address":"talos_machine_secrets.this","mode":"managed","type":"talos_machine_secrets","change":{"actions":["no-op"],"before":{"scrub_probe_5":{"certs":{"etcd":{"probe":"SCRUB-PROBE-5"}}}},"after":{"scrub_probe_5":{"certs":{"etcd":{"probe":"SCRUB-PROBE-5"}}}}}},
        {"address":"data.talos_client_configuration.this","mode":"data","type":"talos_client_configuration","change":{"actions":["read"],"before":null,"after":{"scrub_probe_6":"SCRUB-PROBE-6"}}},
        {"address":"terraform_data.x","mode":"managed","type":"terraform_data","change":{"actions":["update"],"before":{"input":{"a":"SCRUB-PROBE-7","b":"keep"}},"after":{"input":{"a":"SCRUB-PROBE-7","b":"keep"}},"before_sensitive":{"input":{"a":true}},"after_sensitive":{"input":{"a":true}}}}]
    | .planned_values.root_module.resources += [{"type":"terraform_data","values":{"input":{"a":"SCRUB-PROBE-8"}},"sensitive_values":{"input":{"a":true}}}]
    | .planned_values.outputs = {"talosconfig":{"sensitive":true,"value":"SCRUB-PROBE-9"}}' \
  "$FIX/plan-good.json" >"$TMP/probe-plan.json"
jq -f "$STG/plan-scrub.jq" "$TMP/probe-plan.json" >"$TMP/scrubbed.json"
if grep -q SCRUB-PROBE "$TMP/scrubbed.json"; then bad "plan-scrub.jq leaves a probe value: $(grep -o 'SCRUB-PROBE-[0-9]' "$TMP/scrubbed.json" | sort -u | tr '\n' ' ')"; else ok "plan-scrub.jq removes the variables, prior state, configuration, sensitive, Talos, data source and output values"; fi
jq -e '[.resource_changes[] | select(.type == "terraform_data") | .change.after.input.b] | index("keep")' "$TMP/scrubbed.json" >/dev/null && ok "plan-scrub.jq keeps the values that are not sensitive" || bad "plan-scrub.jq drops plain values"
expect 0 "check-plan.sh accepts the scrubbed plan" bash "$cp" "$TMP/scrubbed.json"
expect 1 "check-plan.sh refuses the unscrubbed plan" bash "$cp" "$TMP/probe-plan.json"
# A sensitive variable's value anywhere in the plan JSON (card I6-13: the registry pull password
# inside a rendered machine config that a provider did not mark sensitive) is refused.
jq '.resource_changes += [{"address":"terraform_data.y","mode":"managed","type":"terraform_data","change":{"actions":["update"],"before":{"input":"a"},"after":{"input":"password: pullprobevalue0123456789abcdefghij\nkind: X"}}}]' \
  "$TMP/scrubbed.json" >"$TMP/pull-leak.json"
expect 1 "check-plan.sh refuses a plan that holds the registry pull password in a string" env TF_VAR_registry_pull_password=pullprobevalue0123456789abcdefghij bash "$cp" "$TMP/pull-leak.json"
expect 1 "check-plan.sh refuses a plan that holds the state passphrase in a string" env TF_VAR_state_passphrase=pullprobevalue0123456789abcdefghij bash "$cp" "$TMP/pull-leak.json"
expect 0 "check-plan.sh accepts that plan when the value is another one" env TF_VAR_registry_pull_password=otherprobevalue0123456789abcdefghi bash "$cp" "$TMP/pull-leak.json"
expect 0 "check-plan.sh accepts the scrubbed plan with the pull password set" env TF_VAR_registry_pull_password=pullprobevalue0123456789abcdefghij bash "$cp" "$TMP/scrubbed.json"
# The containerd mirror is wired with the sensitive variable (README "node22 apps on staging" 3).
grep -qF 'replace(file("${path.module}/../../talos/registry-mirror.yaml.tmpl"), "__PULL_PASSWORD__", jsonencode(var.registry_pull_password))' "$STG/tofu/cluster/talos.tf" &&
  awk '/^variable "registry_pull_password"/,/^}/' "$STG/tofu/cluster/variables.tf" | grep -qE '^ +sensitive += true$' &&
  ok "talos.tf puts the registry mirror into every node's config with the sensitive variable registry_pull_password" ||
  bad "the registry mirror is not wired with a sensitive registry_pull_password"
grep -qE '^TOFU_NAMES=".* STG_REGISTRY_PULL_PASSWORD( |")' "$STG/steps.sh" &&
  grep -qF 'export TF_VAR_registry_pull_password="$STG_REGISTRY_PULL_PASSWORD"' "$STG/steps.sh" &&
  grep -A1 '^STG_NAMES_TOFU=' "$STG/lib.sh" | grep -qw STG_REGISTRY_PULL_PASSWORD &&
  ok "the pull password reaches OpenTofu only as TF_VAR_registry_pull_password (TOFU_NAMES, STG_NAMES_TOFU, tofu_env)" ||
  bad "the pull password is not in TOFU_NAMES, STG_NAMES_TOFU and tofu_env"
if grep -nE 'tofu show -json "' "$STG/steps.sh" "$STG/ops/destroy-steps.sh" | grep -v 'jq -f "$HERE/plan-scrub.jq"' | grep -q .; then
  bad "a 'tofu show -json' in steps.sh or destroy-steps.sh does not pipe through plan-scrub.jq"
else
  ok "every 'tofu show -json' pipes through plan-scrub.jq before it is written"
fi

echo "== sweep (code review F-6)"
printf '%s\n' "servers stg-1" "servers stg-5" "servers ruum-buildbox" "servers web" "primary_ips stg-2-v4" "primary_ips other-v4" \
  "load_balancers ruum-staging" "load_balancers ruum-prod" "networks ruum-staging" "firewalls ruum-staging-nodes" "firewalls ruum-buildbox" \
  "placement_groups ruum-staging-nodes" "rrset ruum.space staging A" "rrset ruumapps.net *.content.staging AAAA" "rrset ruum.space @ A" \
  "volumes ruum-staging-data" "volumes other" "rrset ruum.space notify.staging MX" "rrset ruum.space www A" "rrset ruumapps.net staging A" "snapshot talos" >"$TMP/sweep-in.txt"
HERE="$STG" bash "$STG/ops/destroy-steps.sh" sweep-filter <"$TMP/sweep-in.txt" >"$TMP/sweep-out.txt" 2>/dev/null
want="$(printf '%s\n' "servers stg-1" "primary_ips stg-2-v4" "load_balancers ruum-staging" "networks ruum-staging" "firewalls ruum-staging-nodes" \
  "placement_groups ruum-staging-nodes" "rrset ruum.space staging A" "rrset ruumapps.net *.content.staging AAAA" "volumes ruum-staging-data")"
if [[ "$(cat "$TMP/sweep-out.txt")" == "$want" ]]; then ok "sweep keeps only the staging names (rrsets.json), never the build server, the apex or notify"; else bad "sweep filter"; diff <(echo "$want") "$TMP/sweep-out.txt"; fi
jq -e --slurpfile r "$STG/rrsets.json" 'length == ($r[0] | length)' "$STG/rrsets.json" >/dev/null &&
  ! grep -q 'STAGING_RRSETS=' "$STG/ops/destroy-steps.sh" && ok "one rrset list for check-plan and sweep (rrsets.json)" || bad "rrset lists"

echo "== deploy-chart.sh arguments (code review F-3)"
dc="$STG/ops/deploy-chart.sh"
C=0123456789abcdef0123456789abcdef01234567
SV="ghcr.io/nemecec/ruum-server@sha256:$(printf '%064d' 0)"
ED="ghcr.io/nemecec/ruum-edge@sha256:$(printf '%064d' 1)"
expect 0 "accepts valid arguments" bash "$dc" "$C" "$SV" "$ED" --expect-deployed "$C" --acme zerossl --acme-email ops+stg@example.com --validate-only
expect 0 "accepts a first deploy (--expect-deployed none)" bash "$dc" "$C" "$SV" "$ED" --expect-deployed none --validate-only
expect 0 "accepts a rollback to a live release" bash "$dc" "$C" "$SV" "$ED" --expect-deployed "$C" --rollback --validate-only
expect 1 "refuses a deploy without --expect-deployed (the live release that deploy.sh checked)" bash "$dc" "$C" "$SV" "$ED" --validate-only
expect 1 "refuses a short --expect-deployed" bash "$dc" "$C" "$SV" "$ED" --expect-deployed 0123456 --validate-only
expect 1 "refuses a rollback without a live release" bash "$dc" "$C" "$SV" "$ED" --expect-deployed none --rollback --validate-only
expect 1 "refuses --rollback with --rollback-older" bash "$dc" "$C" "$SV" "$ED" --expect-deployed "$C" --rollback --rollback-older --validate-only
expect 1 "refuses a short commit" bash "$dc" 0123456 "$SV" "$ED" --validate-only
expect 1 "refuses a commit with a --set injection" bash "$dc" "x,images.server=evil.example/a@sha256:$(printf '%064d' 0)" "$SV" "$ED" --validate-only
expect 1 "refuses a server image from another registry" bash "$dc" "$C" "evil.example/nemecec/ruum-server@sha256:$(printf '%064d' 0)" "$ED" --validate-only
expect 1 "refuses the edge image in the server slot" bash "$dc" "$C" "$ED" "$ED" --validate-only
expect 1 "refuses an issuer outside the list" bash "$dc" "$C" "$SV" "$ED" --acme letsencrypt --validate-only
expect 1 "refuses an email with a comma" bash "$dc" "$C" "$SV" "$ED" --acme zerossl --acme-email "a@b.io,adminSources={0.0.0.0/0}" --validate-only
expect 1 "refuses zerossl without an email" bash "$dc" "$C" "$SV" "$ED" --acme zerossl --validate-only
grep -vE '^[[:space:]]*#' "$dc" | grep -qE -- '--set[ =]' && bad "deploy-chart.sh passes values with --set" || ok "deploy-chart.sh gives helm a values file, never --set"
grep -q 'cosign_verify_provenance' "$dc" && ok "deploy-chart.sh verifies the provenance again (in the deploy controller)" || bad "deploy-chart.sh skips the provenance check"
# The sandbox supervisor's image (backlog I620-1): resolved from the commit's tag, its provenance
# and revision checked, and always written into runtime.supervisorImage (never an older one).
grep -qF 'ghcr_tag_lookup "nemecec/ruum-supervisor" "$commit"' "$dc" && grep -qF '[[ "$ref" =~ $RUUM_SUPERVISOR_IMAGE_RE ]]' "$dc" &&
  grep -qF 'runtime: { supervisorImage: $supervisor }' "$dc" &&
  ok "deploy-chart.sh pins the supervisor image of the commit into runtime.supervisorImage (I620-1)" || bad "deploy-chart.sh does not pin the supervisor image (I620-1)"
( . "$STG/ops/image-check.sh"
  [[ "ghcr.io/nemecec/ruum-supervisor@sha256:$(printf '%064d' 7)" =~ $RUUM_SUPERVISOR_IMAGE_RE ]] &&
    ! [[ "ghcr.io/nemecec/ruum-supervisor@sha256:$(printf '%064d' 7)" =~ $RUUM_APP_IMAGE_RE ]] &&
    ! [[ "ghcr.io/nemecec/ruum-gateway@sha256:$(printf '%064d' 7)" =~ $RUUM_SUPERVISOR_IMAGE_RE ]] &&
    ! [[ "ghcr.io/nemecec/ruum-supervisor:main" =~ $RUUM_SUPERVISOR_IMAGE_RE ]] ) &&
  ok "the supervisor image pattern takes only ghcr.io/nemecec/ruum-supervisor by digest" || bad "the supervisor image pattern is too wide or too narrow"
grep -qF '{ image: ruum-supervisor, file: crates/ruum-runtime/supervisor/Dockerfile }' "$STG/../../.github/workflows/images.yml" &&
  [[ "$(grep -cF '{ image: ruum-supervisor, file: crates/ruum-runtime/supervisor/Dockerfile }' "$STG/../../.github/workflows/images.yml")" == 2 ]] &&
  ok "images.yml builds and publishes the supervisor image (I620-1)" || bad "images.yml does not build and publish ruum-supervisor (I620-1)"
expect 1 "deploy-chart.sh runs only in the deploy controller (backlog O-34)" env -u RUUM_DEPLOY_IN_CLUSTER -u KUBERNETES_SERVICE_HOST bash "$dc" "$C" "$SV" "$ED" --expect-deployed none
grep -qF 'runs in the deploy controller' "$TMP/out" && ok "deploy-chart.sh says where it runs" || bad "deploy-chart.sh outside the controller: $(cat "$TMP/out")"

echo "== the Mac only (decision of the person, 2026-11-11)"
st="$STG/steps.sh"
expect 0 "a public IPv4 becomes one /32" env RUUM_STAGING_WORK="$TMP" bash "$st" ipv4-check 8.8.8.8
[[ "$(tr -d '\n' <"$TMP/out")" == '["8.8.8.8/32"]' ]] && ok "ipv4-check prints [\"8.8.8.8/32\"]" || { bad "ipv4-check output"; cat "$TMP/out"; }
for ip in 10.1.2.3 192.168.1.10 172.16.0.1 100.64.0.1 127.0.0.1 169.254.1.1 0.0.0.0 224.0.0.1 203.0.113.5 8.8.8.256 08.8.8.8 8.8.8.8/24 2a01:4f8::1; do
  expect 1 "refuses the admin address $ip" env RUUM_STAGING_WORK="$TMP" bash "$st" ipv4-check "$ip"
done
expect 1 "admin-cidrs needs HCLOUD_TOKEN (the build server's address from the Hetzner API)" env RUUM_STAGING_WORK="$TMP" bash "$st" admin-cidrs </dev/null
grep -q "servers?name=ruum-buildbox" "$st" && grep -q 'public_net.ipv4.ip' "$st" && ok "admin-cidrs reads ruum-buildbox's public IPv4 from the Hetzner API" || bad "admin-cidrs source"
hits="$(grep -nE 'ipify|icanhazip|ifconfig\.me|checkip|RUUM_ADMIN_IP' "$STG"/*.sh "$STG"/ops/*.sh "$STG"/k8s/*.sh "$STG"/tofu/*/*.tf "$STG/README.md" 2>/dev/null || true)"
[[ -z "$hits" ]] && ok "no Mac IP detection and no RUUM_ADMIN_IP left" || { bad "Mac IP logic is left"; echo "$hits"; }
for step in apply platform; do
  expect 1 "steps.sh $step refuses without RUUM_STAGING_APPLY=yes" env -u RUUM_STAGING_APPLY RUUM_STAGING_WORK="$TMP" bash "$st" "$step" </dev/null
  grep -q 'needs RUUM_STAGING_APPLY=yes' "$TMP/out" || bad "steps.sh $step: the refusal names RUUM_STAGING_APPLY"
done
hits="$(grep -nE '(^|[^a-z])(rsync|scp)( |$)|ruum-ops|buildbox_ed25519|staging_ops_ed25519|RUUM_STAGING_REMOTE|RUUM_BUILD_HOST|/opt/ruum-staging|2\.31\.194\.2' \
  "$STG"/*.sh "$STG"/ops/*.sh "$STG"/k8s/*.sh "$STG"/charts/ruum/values.yaml "$STG"/tofu/*/*.tf 2>/dev/null | grep -vE '^[^:]+:[0-9]+:[[:space:]]*#' || true)"
[[ -z "$hits" ]] && ok "no rsync or scp, no hard-coded build-server address, no agent credential path" || { bad "build-server paths are left"; echo "$hits"; }
hits="$(grep -lE '(^|[^a-z-])ssh( |$)' "$STG"/*.sh "$STG"/ops/*.sh "$STG"/k8s/*.sh 2>/dev/null | xargs -n1 basename 2>/dev/null | grep -vxE 'lib.sh|tunnel-setup.sh|buildbox-tunnel-user.sh|tunnel.sh|tunnel-relay.sh' || true)"
[[ -z "$hits" ]] && ok "ssh only in the admin tunnel (lib.sh, ops/tunnel-setup.sh)" || { bad "ssh outside the admin tunnel: $hits"; }
[[ ! -e "$STG/ops/install-ops-user.sh" && ! -e "$STG/ops/ssh-entry.sh" && ! -e "$STG/remote.sh" ]] && ok "no ruum-ops installer, ssh entry or remote mode" || bad "remote mode files are left"
grep -q -- '-v "$STG_ROOT:$STG_ROOT:ro"' "$STG/lib.sh" && ok "the checkout is mounted read-only in the tools container" || bad "lib.sh mounts the checkout writable"
grep -q -- '--cap-drop ALL --security-opt no-new-privileges' "$STG/lib.sh" && ok "the tools container runs without capabilities" || bad "lib.sh: capabilities"
grep -qE 'rw\) \[\[ "\$\{RUUM_STAGING_APPLY:-\}" != yes \]\] \|\| env\+=\(-e RUUM_STAGING_APPLY=yes\)' "$STG/lib.sh" && ok "only rw steps get RUUM_STAGING_APPLY" || bad "lib.sh passes RUUM_STAGING_APPLY to every step"
. "$STG/versions.env"
[[ "$TOOLS_BASE_IMAGE" =~ ^alpine:[0-9.]+@sha256:[0-9a-f]{64}$ ]] && ok "the tools image base is pinned by digest" || bad "TOOLS_BASE_IMAGE is not pinned by digest"
[[ "$(bash "$STG/tools-image.sh" name 2>/dev/null)" =~ ^ruum-staging-tools:[0-9a-f]{16}$ ]] && ok "the tools image name is a hash of its pins" || bad "tools-image.sh name"
grep -vE '^[[:space:]]*#' "$STG/tools-image.sh" | grep -q 'docker build' && bad "tools-image.sh uses docker build (build cache)" || ok "tools-image.sh leaves no build cache (run and commit)"

echo "== admin tunnel (2026-11-11)"
. "$STG/tunnel.sh"
T1=$'bastion 5.9.0.2\nnode stg-1 5.9.0.11 10.20.1.11\nnode stg-2 5.9.0.12 10.20.1.12\nnode stg-3 5.9.0.13 10.20.1.13'
if tunnel_parse "$T1" >"$TMP/out"; then ok "tunnel targets parse"; else bad "tunnel targets parse"; cat "$TMP/out"; fi
[[ "$(tunnel_forward_args | tr '\n' ' ')" == "-L 127.0.0.1:16443:5.9.0.11:6443 -L 127.0.0.1:15001:5.9.0.11:50000 -L 127.0.0.1:15002:5.9.0.12:50000 -L 127.0.0.1:15003:5.9.0.13:50000 " ]] &&
  ok "ssh forwards: 16443 -> stg-1:6443, 1500N -> stg-N:50000, all on 127.0.0.1" || { bad "ssh forwards"; tunnel_forward_args; }
[[ "$(tunnel_ports)" == "16443 15001 15002 15003" ]] && ok "tunnel ports" || bad "tunnel ports: $(tunnel_ports)"
[[ "$(tunnel_talos_endpoints)" == "127.0.0.1:15001 127.0.0.1:15002 127.0.0.1:15003" && "$(tunnel_talos_nodes)" == "10.20.1.11 10.20.1.12 10.20.1.13" ]] &&
  ok "talosconfig: endpoints through the tunnel, nodes by private address" || bad "talosconfig endpoints or nodes"
tbad() { if tunnel_parse "$2" >/dev/null; then bad "tunnel targets accept $1"; else ok "tunnel targets refuse $1"; fi; }
tbad "a private build server address" "${T1/bastion 5.9.0.2/bastion 10.0.0.2}"
tbad "a private node public address" "${T1/node stg-2 5.9.0.12/node stg-2 192.168.1.12}"
tbad "a node private address outside 10.20.1.0/24" "${T1/10.20.1.13/10.20.2.13}"
tbad "a node that is the build server" "${T1/node stg-3 5.9.0.13/node stg-3 5.9.0.2}"
tbad "another server name" "${T1/stg-3/web}"
tbad "no stg-1" "$(grep -v stg-1 <<<"$T1")"
tbad "no build server" "$(grep -v bastion <<<"$T1")"
tbad "a node twice" "$T1"$'\nnode stg-2 5.9.0.14 10.20.1.14'
tbad "an extra field" "${T1/10.20.1.12/10.20.1.12 x}"
for o in ExitOnForwardFailure=yes StrictHostKeyChecking=yes 'UserKnownHostsFile=$STG_TUNNEL_KNOWN_HOSTS' GlobalKnownHostsFile=/dev/null \
  ForwardAgent=no ForwardX11=no RequestTTY=no IdentitiesOnly=yes BatchMode=yes; do
  grep -qF -- "-o $o" "$STG/lib.sh" || grep -qF -- "-o \"$o\"" "$STG/lib.sh" || bad "lib.sh tunnel ssh option $o is missing"
done
ok "the tunnel ssh options: ExitOnForwardFailure, a fixed known-hosts file, no agent, X11 or tty"
grep -qE 'ssh "\$\{STG_TUNNEL_OPTS\[@\]\}" -o ControlMaster=yes -f -N "\$\{fwd\[@\]\}"' "$STG/lib.sh" && ok "the tunnel runs no command (-N) and only the forwards" || bad "the tunnel ssh command line"
grep -q 'STG_TUNNEL_KEY="$HOME/.config/ruum/staging_tunnel_ed25519"' "$STG/lib.sh" && ok "the tunnel key is ~/.config/ruum/staging_tunnel_ed25519" || bad "tunnel key path"
grep -q "ssh-keygen -q -t ed25519" "$STG/ops/tunnel-setup.sh" && grep -q 'if \[\[ ! -e "$STG_TUNNEL_KEY" \]\]' "$STG/ops/tunnel-setup.sh" &&
  ! grep -qE 'cat "\$STG_TUNNEL_KEY"( |$|\))' "$STG/ops/tunnel-setup.sh" && ok "tunnel-setup.sh makes the key only when it is missing and never prints it" || bad "tunnel-setup.sh key handling"
bt="$STG/ops/buildbox-tunnel-user.sh"
KEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPrObEPrObEPrObEPrObEPrObEPrObEPrObEPrObEPrO ruum-staging-tunnel"
expect 0 "the restricted key line renders" bash "$bt" --print-authorized-keys "$KEY" 5.9.0.11 5.9.0.12 5.9.0.13
[[ "$(cat "$TMP/out")" == 'restrict,port-forwarding,permitopen="5.9.0.11:6443",permitopen="5.9.0.11:50000",permitopen="5.9.0.12:6443",permitopen="5.9.0.12:50000",permitopen="5.9.0.13:6443",permitopen="5.9.0.13:50000",command="/bin/false" '"$KEY" ]] &&
  ok "authorized_keys: restrict, port-forwarding, permitopen per node port, command /bin/false" || { bad "authorized_keys line"; cat "$TMP/out"; }
expect 1 "the key line refuses a private node address" bash "$bt" --print-authorized-keys "$KEY" 10.20.1.11
expect 1 "the key line refuses an RSA key" bash "$bt" --print-authorized-keys "ssh-rsa AAAAB3NzaC1yc2E= x" 5.9.0.11
expect 1 "the key line refuses a key with options" bash "$bt" --print-authorized-keys "command=\"/bin/sh\" $KEY" 5.9.0.11
expect 1 "the key line refuses a quote in an address" bash "$bt" --print-authorized-keys "$KEY" '5.9.0.11",permitopen="*:*'
expect 0 "the sshd config renders" bash "$bt" --print-sshd-config 5.9.0.11 5.9.0.12 5.9.0.13
cp "$TMP/out" "$TMP/sshd.conf"
for want in '^AllowTcpForwarding no$' '^Match User ruumtunnel$' '^    AllowTcpForwarding local$' '^    PermitOpen 5\.9\.0\.11:6443 5\.9\.0\.11:50000 5\.9\.0\.12:6443 5\.9\.0\.12:50000 5\.9\.0\.13:6443 5\.9\.0\.13:50000$' \
  '^    X11Forwarding no$' '^    AllowAgentForwarding no$' '^    PermitTTY no$' '^    ForceCommand /bin/false$' '^    PermitListen none$' '^    AuthorizedKeysFile /etc/ssh/authorized_keys/ruumtunnel$' '^Match all$'; do
  grep -qE "$want" "$TMP/sshd.conf" || bad "sshd config: no line $want"
done
ok "sshd: forwarding only for ruumtunnel, only to the node ports; no X11, agent or tty; ForceCommand /bin/false"
if [[ -x /usr/sbin/sshd ]] && command -v ssh-keygen >/dev/null; then
  ssh-keygen -q -t ed25519 -N '' -f "$TMP/hk" </dev/null >/dev/null
  if /usr/sbin/sshd -t -f "$TMP/sshd.conf" -h "$TMP/hk" 2>"$TMP/out"; then ok "sshd -t accepts the sshd config"; else bad "sshd -t"; cat "$TMP/out"; fi
  # Backlog T-349 (T-36, T-294): OpenSSH 10 prints the keywords in mixed case (AllowTcpForwarding),
  # and `sshd -T | grep -q` under pipefail fails when grep ends first (SIGPIPE). So: read the whole
  # output, then compare with the keyword in lower case; the values stay as they are.
  sshd_settings() { local out; out="$(/usr/sbin/sshd -T -f "$TMP/sshd.conf" -h "$TMP/hk" -C "user=$1,host=x,addr=192.0.2.1" 2>/dev/null)" && lower_keywords <<<"$out"; }
  lower_keywords() { awk '{ $1 = tolower($1); print }'; }
  tunnel_rules() { grep -qx 'allowtcpforwarding local' <<<"$1" && grep -qx 'forcecommand /bin/false' <<<"$1" && grep -qx 'permittty no' <<<"$1" && grep -qx 'allowtcpforwarding no' <<<"$2"; }
  tunnel_rules "$(sshd_settings ruumtunnel)" "$(sshd_settings ruumadmin)" &&
    ok "sshd -T: ruumtunnel forwards locally only, every other user not at all" || bad "sshd -T effective settings"
  mixed=$'Port 22\nAllowTcpForwarding local\nForceCommand /bin/false\nPermitTTY no'
  tunnel_rules "$(lower_keywords <<<"$mixed")" "$(lower_keywords <<<'AllowTcpForwarding no')" && ! tunnel_rules "$(lower_keywords <<<"$mixed")" "$(lower_keywords <<<'AllowTcpForwarding yes')" &&
    ! tunnel_rules "$(lower_keywords <<<"${mixed/\/bin\/false/\/bin\/sh}")" "allowtcpforwarding no" &&
    ok "the sshd -T check reads the mixed case of OpenSSH 10 and still refuses a wrong value (T-349)" || bad "the sshd -T check misreads OpenSSH 10's output"
fi
grep -q 'sshd -t' "$bt" && grep -q 'systemctl reload' "$bt" && grep -q "chown root:root" "$bt" && grep -q 'install -d -o root -g root -m 0755' "$bt" &&
  ok "buildbox-tunnel-user.sh validates with sshd -t before the reload; root-owned key file" || bad "buildbox-tunnel-user.sh order or ownership"
grep -q -- '--shell /usr/sbin/nologin' "$bt" && grep -q "usermod --password '\*'" "$bt" && ok "ruumtunnel: shell nologin, no password" || bad "ruumtunnel user"
echo "== Talos through the admin tunnel (backlog O-21)"
ta="$STG/talos-access.sh"
# tplan NAME CHANGES...: a scrubbed plan JSON with these resource changes ("ADDRESS TYPE INDEX ACTIONS";
# INDEX - for none, ACTIONS comma separated).
tplan() {
  local name="$1" line addr type idx acts out="[]"
  shift
  for line in "$@"; do
    read -r addr type idx acts <<<"$line"
    out="$(jq -c --arg a "$addr" --arg t "$type" --arg i "$idx" --arg x "$acts" \
      '. + [{address: $a, mode: "managed", type: $t, change: {actions: ($x | split(",")), before: {redacted: true}, after: {redacted: true}}}
        + (if $i == "-" then {} else {index: $i} end)]' <<<"$out")"
  done
  jq -n --argjson rc "$out" '{format_version: "1.2", resource_changes: $rc}' >"$TMP/$name.json"
  echo "$TMP/$name.json"
}
TA_NOOP=('talos_machine_configuration_apply.node["stg-1"] talos_machine_configuration_apply stg-1 no-op'
  'talos_machine_configuration_apply.node["stg-2"] talos_machine_configuration_apply stg-2 no-op'
  'talos_machine_configuration_apply.node["stg-3"] talos_machine_configuration_apply stg-3 no-op'
  'talos_machine_bootstrap.this talos_machine_bootstrap - no-op'
  'hcloud_server.node["stg-1"] hcloud_server stg-1 no-op')
p_none="$(tplan none "${TA_NOOP[@]}" 'hcloud_zone_rrset.r["x"] hcloud_zone_rrset x update')"
p_upd="$(tplan upd "${TA_NOOP[@]/stg-2 no-op/stg-2 update}")"
p_boot="$(tplan boot 'talos_machine_configuration_apply.node["stg-1"] talos_machine_configuration_apply stg-1 create' 'talos_machine_bootstrap.this talos_machine_bootstrap - create' 'hcloud_server.node["stg-1"] hcloud_server stg-1 no-op')"
p_new="$(tplan new 'hcloud_server.node["stg-1"] hcloud_server stg-1 create' 'talos_machine_configuration_apply.node["stg-1"] talos_machine_configuration_apply stg-1 create' 'talos_machine_bootstrap.this talos_machine_bootstrap - create')"
p_srv="$(tplan srv 'hcloud_server.node["stg-1"] hcloud_server stg-1 create' 'hcloud_primary_ip.v4["stg-1"] hcloud_primary_ip stg-1 create')"
p_repl="$(tplan repl "${TA_NOOP[@]/stg-3 no-op/stg-3 delete,create}")"
p_del="$(tplan del "${TA_NOOP[@]/stg-3 no-op/stg-3 delete}")"
# Kimi review of run 13: adding stg-4 to a running cluster stopped after phase 1 (its server exists,
# the bootstrap too): only its machine config is created, so tunnel-setup.sh must run first.
p_add="$(tplan add "${TA_NOOP[@]}" 'hcloud_server.node["stg-4"] hcloud_server stg-4 no-op' 'talos_machine_configuration_apply.node["stg-4"] talos_machine_configuration_apply stg-4 create')"
for c in "none:$p_none" "tunnel:$p_upd" "bootstrap:$p_boot" "create:$p_new" "create:$p_srv" "tunnel:$p_repl" "none:$p_del" "setup:$p_add"; do
  got="$(bash "$ta" kind "${c#*:}" 2>&1)"
  [[ "$got" == "${c%%:*}" ]] && ok "talos-access kind: $(basename "${c#*:}" .json) is ${c%%:*}" || bad "talos-access kind of $(basename "${c#*:}" .json): '$got', want ${c%%:*}"
done
[[ "$(bash "$ta" touched "$p_upd")" == stg-2 && "$(bash "$ta" touched "$p_boot" | tr '\n' ' ')" == "bootstrap stg-1 " &&
  "$(bash "$ta" touched "$p_repl")" == stg-3 && -z "$(bash "$ta" touched "$p_none")" && -z "$(bash "$ta" touched "$p_del")" ]] &&
  ok "talos-access touched: the Talos resources that a plan creates, updates or replaces (not a no-op or a delete)" || bad "talos-access touched"
KEEP='{"bootstrap":"5.9.0.11","stg-1":"5.9.0.11","stg-2":"5.9.0.12","stg-3":"5.9.0.13"}'
[[ "$(bash "$ta" keep "$KEEP" "$p_none")" == "$KEEP" ]] && ok "talos-access keep: no Talos change keeps every endpoint of the state (no change in the plan)" || bad "talos-access keep (no change)"
[[ "$(bash "$ta" keep "$KEEP" "$p_upd")" == '{"bootstrap":"5.9.0.11","stg-1":"5.9.0.11","stg-3":"5.9.0.13"}' ]] &&
  ok "talos-access keep: a changed node is planned again with its tunnel endpoint, the others keep theirs" || bad "talos-access keep (stg-2 changed): $(bash "$ta" keep "$KEEP" "$p_upd")"
expect 1 "talos-access keep refuses a map that is not JSON" bash "$ta" keep 'stg-1=5.9.0.11' "$p_none"
expect 1 "talos-access refuses a plan JSON with the prior state" bash "$ta" kind "$(mutate prior '. + {"prior_state":{}}')"
# state-endpoints: only the endpoints leave the pipe; never another value of the state.
jq -n '{format_version: "1.0", values: {root_module: {resources: [
  {address: "talos_machine_secrets.this", mode: "managed", type: "talos_machine_secrets", values: {machine_secrets: {certs: {os: {key: "SECRET-PROBE-1"}}}}},
  {address: "talos_machine_configuration_apply.node[\"stg-1\"]", mode: "managed", type: "talos_machine_configuration_apply", index: "stg-1", values: {endpoint: "5.9.0.11", node: "5.9.0.11", machine_configuration: "SECRET-PROBE-2", client_configuration: {client_key: "SECRET-PROBE-3"}}},
  {address: "talos_machine_configuration_apply.node[\"stg-2\"]", mode: "managed", type: "talos_machine_configuration_apply", index: "stg-2", values: {endpoint: "127.0.0.1:15002", node: "5.9.0.12"}},
  {address: "talos_machine_configuration_apply.node[\"stg-3\"]", mode: "managed", type: "talos_machine_configuration_apply", index: "stg-3", values: {endpoint: "evil.example:50000"}},
  {address: "talos_machine_bootstrap.this", mode: "managed", type: "talos_machine_bootstrap", values: {endpoint: "5.9.0.11", node: "5.9.0.11"}},
  {address: "data.talos_client_configuration.this", mode: "data", type: "talos_client_configuration", values: {endpoints: ["SECRET-PROBE-4"], talos_config: "SECRET-PROBE-5"}}]}}}' >"$TMP/state.json"
got="$(bash "$ta" state-endpoints <"$TMP/state.json")"
[[ "$got" == '{"bootstrap":"5.9.0.11","stg-1":"5.9.0.11","stg-2":"127.0.0.1:15002"}' ]] &&
  ok "talos-access state-endpoints: the endpoints of the state, only of the allowed forms" || bad "talos-access state-endpoints: $got"
grep -q SECRET-PROBE <<<"$got" && bad "talos-access state-endpoints prints a secret of the state" || ok "talos-access state-endpoints prints no other value of the state"
[[ "$(echo '{"format_version":"1.0"}' | bash "$ta" state-endpoints)" == '{}' ]] && ok "talos-access state-endpoints: an empty state keeps nothing (a fresh create uses the tunnel)" || bad "talos-access state-endpoints of an empty state"
# check: the servers phase touches no Talos resource; the full phase creates no server and needs
# the tunnel port of every node it touches (the bootstrap: stg-1).
expect 0 "check servers: a targeted plan of the servers passes" bash "$ta" check servers "$p_srv"
expect 1 "check servers: refuses a Talos change" bash "$ta" check servers "$p_new"
expect 1 "check full: refuses a plan that creates servers (tunnel-setup.sh comes first)" env STG_TUNNEL_PORTS="16443 15001 15002 15003" bash "$ta" check full "$p_new"
grep -q 'tunnel-setup.sh' "$TMP/out" || bad "check full: the refusal names ops/tunnel-setup.sh"
expect 0 "check full: no Talos change needs no tunnel" env -u STG_TUNNEL_PORTS bash "$ta" check full "$p_none"
expect 1 "check full: refuses a Talos change without the tunnel" env -u STG_TUNNEL_PORTS bash "$ta" check full "$p_upd"
expect 1 "check full: refuses a Talos change when that node's port is not open" env STG_TUNNEL_PORTS="16443 15001 15003" bash "$ta" check full "$p_upd"
grep -q '15002' "$TMP/out" || bad "check full: the refusal names the port 15002"
expect 0 "check full: a Talos change with the node's tunnel port open passes" env STG_TUNNEL_PORTS="16443 15001 15002 15003" bash "$ta" check full "$p_upd"
expect 1 "check full: the bootstrap needs stg-1's port 15001" env STG_TUNNEL_PORTS="16443 15002 15003" bash "$ta" check full "$(tplan bootonly 'talos_machine_bootstrap.this talos_machine_bootstrap - create')"
expect 1 "check needs a phase" bash "$ta" check later "$p_none"
# steps.sh: the state goes from tofu show into talos-access.sh in a pipe; the apply checks the access
# before it applies anything; the plan names how it reaches the Talos API.
grep -qF 'tofu show -json | bash "$HERE/talos-access.sh" state-endpoints)' "$STG/steps.sh" &&
  ok "steps.sh reads the state's Talos endpoints in a pipe (the state JSON never lands on disk)" || bad "steps.sh state-endpoints pipe"
[[ "$(grep -v '^[[:space:]]*#' "$STG/steps.sh" | grep -c '&& tofu show -json')" == 2 ]] && [[ "$(grep -v '^[[:space:]]*#' "$STG/steps.sh" | grep -c 'tofu show -json [^|]*|')" == 2 ]] && ok "steps.sh has only the two tofu show -json pipes (plan-scrub.jq, talos-access.sh)" || bad "another tofu show -json in steps.sh"
grep -q 'refuse_talos_changes' "$STG/steps.sh" && bad "steps.sh still refuses every Talos change" || ok "steps.sh no longer refuses Talos changes (they go through the tunnel)"
awk '/^  apply\)$/,/^    ;;$/' "$STG/steps.sh" >"$TMP/apply-step.txt"
[[ -s "$TMP/apply-step.txt" ]] && grep -q 'require_talos_access "$phase"' "$TMP/apply-step.txt" &&
  [[ "$(grep -n 'require_talos_access "$phase"' "$TMP/apply-step.txt" | cut -d: -f1)" -lt "$(grep -n 'tofu apply' "$TMP/apply-step.txt" | head -1 | cut -d: -f1)" ]] &&
  grep -qF 'CLUSTER_TARGETS=(-target=hcloud_server.node)' "$TMP/apply-step.txt" &&
  ok "steps.sh apply checks the Talos access before any tofu apply; the servers phase is a targeted plan" || bad "steps.sh apply: Talos access check or servers phase"
grep -qF 'bash "$HERE/talos-access.sh" check "$1" "$WORK/cluster.json"' "$STG/steps.sh" && ok "require_talos_access is talos-access.sh check" || bad "require_talos_access"
# up.sh: a fresh create applies the servers, runs tunnel-setup.sh, opens the tunnel, then applies
# the rest; every apply runs with the tunnel open; it waits for the Kubernetes API after a bootstrap.
u="$STG/up.sh"
ln_of() { grep -nF -- "$1" "$u" | head -1 | cut -d: -f1; }
l_access="$(ln_of 'stg_run ro talos-access')" l_srv="$(ln_of 'stg_run rw apply servers')" l_ts="$(ln_of 'ops/tunnel-setup.sh" --before-bootstrap')"
l_up="$(grep -nx 'stg_tunnel_up' "$u" | head -1 | cut -d: -f1)" l_apply="$(grep -nE 'stg_run rw apply$' "$u" | head -1 | cut -d: -f1)" l_wait="$(ln_of 'stg_tunnel_wait_kube 900')" l_kc="$(ln_of 'stg_run rw kubeconfig')"
if [[ -n "$l_access" && -n "$l_srv" && -n "$l_ts" && -n "$l_up" && -n "$l_apply" && -n "$l_wait" && -n "$l_kc" ]] &&
  ((l_access < l_srv && l_srv < l_ts && l_ts < l_up && l_up < l_apply && l_apply < l_wait && l_wait < l_kc)); then
  ok "up.sh --apply: talos-access, servers phase, tunnel-setup.sh, tunnel, full apply, wait for the Kubernetes API, kubeconfig"
else
  bad "up.sh --apply order (access $l_access, servers $l_srv, tunnel-setup $l_ts, tunnel $l_up, apply $l_apply, wait $l_wait, kubeconfig $l_kc)"
fi
[[ "$(grep -c 'stg_run rw apply' "$u")" == 2 ]] && ok "up.sh applies only in the two phases" || bad "up.sh: another apply"
# Review O-21 change 1: tunnel-setup.sh runs for create and bootstrap alike (a create that stopped
# after phase 1 comes back as bootstrap), so it sits in the create-or-bootstrap block, not in the case.
l_esac="$(grep -nx 'esac' "$u" | awk -F: -v a="$l_access" '$1 > a {print $1; exit}')"
l_cb="$(ln_of 'if [[ "$access" == create || "$access" == bootstrap || "$access" == setup ]]; then')"
l_cbfi="$(awk -v s="$l_cb" 'NR > s && /^fi$/ {print NR; exit}' "$u")"
if [[ -n "$l_esac" && -n "$l_cb" && -n "$l_cbfi" ]] && ((l_esac < l_cb && l_cb < l_ts && l_ts < l_cbfi && l_cbfi < l_up)) &&
  [[ "$(grep -cF 'ops/tunnel-setup.sh" --before-bootstrap' "$u")" == 1 ]]; then
  ok "up.sh --apply: tunnel-setup.sh runs for create, bootstrap and setup, before the tunnel"
else
  bad "up.sh --apply: tunnel-setup.sh not in the create-bootstrap-or-setup block (esac $l_esac, block $l_cb-$l_cbfi, tunnel-setup $l_ts)"
fi
# Kimi review of run 13: setup has a running cluster, so only create and bootstrap skip the probe of
# stg-1's Kubernetes API; and every kind that talos-access.sh prints has a branch in up.sh.
sed -n "${l_cb},${l_cbfi}p" "$u" >"$TMP/cb-block.txt"
grep -qxF '  if [[ "$access" != setup ]]; then' "$TMP/cb-block.txt" &&
  [[ "$(grep -c 'STG_TUNNEL_NO_KUBE_CHECK=1' "$TMP/cb-block.txt")" == 1 ]] &&
  [[ "$(awk '/if \[\[ "\$access" != setup \]\]; then/,/^  fi$/' "$TMP/cb-block.txt" | grep -c 'STG_TUNNEL_NO_KUBE_CHECK=1')" == 1 ]] &&
  ok "up.sh --apply: setup does not skip the Kubernetes API check" || bad "up.sh --apply: the Kubernetes API check for setup"
kinds="$(grep -oE 'then \\"[a-z]+\\"|else \\"[a-z]+\\"' "$ta" | grep -oE '[a-z]+\\"$' | tr -d '\\"' | sort -u | tr '\n' ' ')"
case_kinds="$(sed -n "${l_access},${l_esac}p" "$u" | grep -oE '^  [a-z| ]+\)' | tr -d ' )' | tr '|' '\n' | sort -u | tr '\n' ' ')"
[[ -n "$kinds" && "$kinds" == "$case_kinds" ]] && ok "up.sh --apply has a branch for every kind of talos-access.sh ($kinds)" ||
  bad "up.sh kinds ($case_kinds) differ from talos-access.sh kinds ($kinds)"
# The tunnel port of tofu/cluster is the one of tunnel.sh.
grep -qF '"127.0.0.1:${15000 + n.index}"' "$STG/tofu/cluster/talos.tf" && [[ "$TUNNEL_TALOS_BASE" == 15000 ]] &&
  ok "talos.tf dials 127.0.0.1:(15000 + N), the Talos port of tunnel.sh" || bad "talos.tf and tunnel.sh disagree on the Talos tunnel port"
awk '/^resource "talos_machine_(configuration_apply|bootstrap)"/,/^}/' "$STG/tofu/cluster/talos.tf" >"$TMP/talos-res.txt"
[[ "$(grep -c 'precondition' "$TMP/talos-res.txt")" == 2 ]] && ! grep -qE '^\s*endpoint\s*=\s*hcloud_server' "$TMP/talos-res.txt" &&
  [[ "$(grep -cE '^\s*node\s*=\s*hcloud_server\.node\[[^]]+\]\.ipv4_address$' "$TMP/talos-res.txt")" == 2 ]] &&
  ok "talos.tf: endpoints from talos_endpoints or the tunnel, never the public address directly; a precondition on each; nodes by public IPv4" || bad "talos.tf Talos resources"

echo "== load balancer cutover guard (lb-guard.sh, Kimi re-check of O-53)"
lg="$STG/lb-guard.sh"
# lbplan NAME "ADDRESS BEFORE AFTER ACTIONS"...: a scrubbed plan with load balancer services
# (BEFORE or AFTER - for null, else the destination port).
lbplan() {
  local name="$1" line addr b a acts out="[]"
  shift
  for line in "$@"; do
    read -r addr b a acts <<<"$line"
    out="$(jq -c --arg a "$addr" --arg b "$b" --arg n "$a" --arg x "$acts" \
      '. + [{address: $a, mode: "managed", type: "hcloud_load_balancer_service", change: {actions: ($x | split(",")),
        before: (if $b == "-" then null else {destination_port: ($b | tonumber), listen_port: 80} end),
        after: (if $n == "-" then null else {destination_port: ($n | tonumber), listen_port: 80} end)}}]' <<<"$out")"
  done
  jq -n --argjson rc "$out" '{format_version: "1.2", resource_changes: $rc}' >"$TMP/$name.json"
  echo "$TMP/$name.json"
}
lb_move="$(lbplan lbmove 'hcloud_load_balancer_service.http 30080 30081 update' 'hcloud_load_balancer_service.https 30443 30443 update')"
lb_repl="$(lbplan lbrepl 'hcloud_load_balancer_service.http 30080 30081 delete,create')"
lb_new="$(lbplan lbnew 'hcloud_load_balancer_service.http - 30081 create' 'hcloud_load_balancer_service.https - 30443 create')"
lb_same="$(lbplan lbsame 'hcloud_load_balancer_service.http 30081 30081 update')"
[[ "$(bash "$lg" ports "$lb_move")" == 30081 && "$(bash "$lg" ports "$lb_repl")" == 30081 && -z "$(bash "$lg" ports "$lb_new")" && -z "$(bash "$lg" ports "$lb_same")" ]] &&
  ok "lb-guard ports: a changed destination port of an existing service (update or replace), not a new service or a health check change" || bad "lb-guard ports"
LG="$TMP/lbguard" && mkdir -p "$LG"
# A fake kubectl: the edge Services of LG_SERVICES (nodePorts), or a failure for LG_SERVICES=fail.
cat >"$LG/kubectl" <<'FAKE'
#!/usr/bin/env bash
echo "$*" >>"$LG_CALLS"
[[ "$*" == "-n edge get services -o json --request-timeout=20s" ]] || { echo "fake kubectl: unexpected: $*" >&2; exit 9; }
[[ "$LG_SERVICES" != fail ]] || { echo "Unable to connect to the server: EOF" >&2; exit 1; }
jq -n --arg p "$LG_SERVICES" '{items: [$p | split(" ")[] | select(. != "") | {spec: {ports: [{nodePort: tonumber}]}}]}'
FAKE
chmod +x "$LG/kubectl"
lguard() { env PATH="$LG:$PATH" LG_CALLS="$LG/calls" "$@" bash "$lg" check "$plan"; }
plan="$lb_move"
expect 1 "lb-guard refuses to move port 80 to 30081 before the chart made the Service ruum-edge-http" lguard LG_SERVICES="30080 30443"
grep -qF 'NodePort 30081' "$TMP/out" && grep -qF 'deploy the chart first' "$TMP/out" && ok "... and says which NodePort and what to do" || bad "lb-guard's message: $(cat "$TMP/out")"
expect 0 "lb-guard passes once a Service of the edge has NodePort 30081" lguard LG_SERVICES="30080 30443 30081"
expect 1 "lb-guard refuses when the edge Services cannot be listed" lguard LG_SERVICES=fail
plan="$lb_repl"
expect 1 "lb-guard refuses a replaced load balancer service with a NodePort that nothing serves" lguard LG_SERVICES="30080 30443"
rm -f "$LG/calls"
plan="$lb_new"
expect 0 "lb-guard passes a new cluster's load balancer without asking Kubernetes" lguard LG_SERVICES=fail
plan="$p_none"
expect 0 "lb-guard passes a plan without a load balancer change" lguard LG_SERVICES=fail
[[ ! -e "$LG/calls" ]] && ok "... and contacts nothing then" || bad "lb-guard called kubectl for a plan without a port move"
# steps.sh apply runs the guard after the plan and before the first tofu apply.
awk '/^  apply\)$/,/^    ;;$/' "$STG/steps.sh" >"$TMP/apply-step.txt"
lg_line="$(grep -n 'lb-guard.sh" check "$WORK/cluster.json" || die' "$TMP/apply-step.txt" | cut -d: -f1)"
ta_line="$(grep -n 'require_talos_access "$phase"' "$TMP/apply-step.txt" | cut -d: -f1)"
tf_line="$(grep -n 'tofu apply' "$TMP/apply-step.txt" | head -1 | cut -d: -f1)"
[[ -n "$lg_line" && -n "$tf_line" && "$ta_line" -lt "$lg_line" && "$lg_line" -lt "$tf_line" ]] &&
  ok "steps.sh apply runs lb-guard.sh check after the plan and before tofu apply" || bad "steps.sh apply does not run lb-guard.sh before tofu apply"

echo "== admin tunnel: control socket and forward checks (Kimi review F4)"
F4="$TMP/f4"
mkdir -p "$F4/home/.config/ruum" "$F4/work" "$F4/work2"
ssh-keygen -q -t ed25519 -N '' -C t -f "$F4/home/.config/ruum/staging_tunnel_ed25519" </dev/null >/dev/null
echo "5.9.0.2 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPrObEPrObEPrObEPrObEPrObEPrObEPrObEPrObEPrO" >"$F4/home/.config/ruum/staging_tunnel_known_hosts"
# inlib SCRIPT [ARGS...]: run SCRIPT with lib.sh sourced, a test HOME and work folder.
inlib() { local c="$1"; shift; HOME="$F4/home" RUUM_STAGING_WORK="$F4/work" bash -c "set -uo pipefail; . '$STG/lib.sh'; $c" _ "$@"; }
fp() { inlib 'tunnel_parse "$1" >/dev/null && stg_tunnel_fingerprint' "$1"; }
fp1="$(fp "$T1")"
[[ "$fp1" =~ ^[0-9a-f]{16}$ && "$(fp "$T1")" == "$fp1" ]] && ok "the tunnel fingerprint is 16 hex and stable" || bad "tunnel fingerprint: '$fp1'"
[[ "$(fp "${T1/5.9.0.13/5.9.0.23}")" != "$fp1" ]] && ok "a changed node address gives another control socket" || bad "fingerprint ignores the forwards"
[[ "$(fp "$(grep -v stg-3 <<<"$T1")")" != "$fp1" ]] && ok "a removed node gives another control socket" || bad "fingerprint ignores a removed node"
[[ "$(fp "${T1/bastion 5.9.0.2/bastion 5.9.0.3}")" != "$fp1" ]] && ok "another build server gives another control socket" || bad "fingerprint ignores the build server"
cp "$F4/home/.config/ruum/staging_tunnel_known_hosts" "$F4/kh"
echo "5.9.0.2 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOtherOtherOtherOtherOtherOtherOtherOtherOthe" >"$F4/home/.config/ruum/staging_tunnel_known_hosts"
[[ "$(fp "$T1")" != "$fp1" ]] && ok "a new host key gives another control socket" || bad "fingerprint ignores the host key"
cp "$F4/kh" "$F4/home/.config/ruum/staging_tunnel_known_hosts"
mv "$F4/home/.config/ruum/staging_tunnel_ed25519" "$F4/key.old"
ssh-keygen -q -t ed25519 -N '' -C t -f "$F4/home/.config/ruum/staging_tunnel_ed25519" </dev/null >/dev/null
[[ "$(fp "$T1")" != "$fp1" ]] && ok "a new tunnel key gives another control socket" || bad "fingerprint ignores the key"
grep -q 'STG_TUNNEL_SOCK="$STG_WORK/tunnel-$line.sock"' "$STG/lib.sh" && ok "the control socket is named after the fingerprint" || bad "control socket name"
# Other control sockets (the old name, another fingerprint) are closed; ours stays, unless "all".
if command -v python3 >/dev/null; then
  python3 -c 'import os, socket, sys
os.chdir(sys.argv[1])
for n in sys.argv[2:]:
    socket.socket(socket.AF_UNIX).bind(n)' "$F4/work" tunnel.sock tunnel-aaaaaaaaaaaaaaaa.sock tunnel-bbbbbbbbbbbbbbbb.sock
  inlib 'log="$1"; ssh() { printf "%s\n" "$*" >>"$log"; }; TUNNEL_BASTION=5.9.0.2; STG_TUNNEL_SOCK="$STG_WORK/tunnel-bbbbbbbbbbbbbbbb.sock"; stg_tunnel_close_others 2>/dev/null' "$F4/ssh.log"
  [[ ! -e "$F4/work/tunnel.sock" && ! -e "$F4/work/tunnel-aaaaaaaaaaaaaaaa.sock" && -S "$F4/work/tunnel-bbbbbbbbbbbbbbbb.sock" ]] &&
    grep -q 'tunnel.sock -O exit' "$F4/ssh.log" && grep -q 'tunnel-aaaaaaaaaaaaaaaa.sock -O exit' "$F4/ssh.log" && ! grep -q bbbbbbbb "$F4/ssh.log" &&
    ok "stg_tunnel_close_others closes the tunnels of other control sockets and keeps the current one" || { bad "stg_tunnel_close_others"; cat "$F4/ssh.log"; }
  inlib 'log="$1"; ssh() { printf "%s\n" "$*" >>"$log"; }; TUNNEL_BASTION=5.9.0.2; STG_TUNNEL_SOCK="$STG_WORK/tunnel-bbbbbbbbbbbbbbbb.sock"; stg_tunnel_close_others all 2>/dev/null' "$F4/ssh.log"
  [[ ! -e "$F4/work/tunnel-bbbbbbbbbbbbbbbb.sock" ]] && grep -q 'tunnel-bbbbbbbbbbbbbbbb.sock -O exit' "$F4/ssh.log" &&
    ok "stg_tunnel_close_others all closes the current tunnel too (tunnel-setup.sh)" || { bad "stg_tunnel_close_others all"; cat "$F4/ssh.log"; }
  # stg_tunnel_verify: every local port must listen, and ssh -W to every node port must succeed.
  python3 -c 'import socket, sys, time
ss = []
for p in sys.argv[1:]:
    s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("127.0.0.1", int(p))); s.listen(8); ss.append(s)
time.sleep(30)' 38443 38001 38002 38003 &
  lpid=$!
  sleep 1
  V='TUNNEL_KUBE_PORT=38443; TUNNEL_TALOS_BASE=38000; STG_TUNNEL_OPTS=(-F /dev/null); tunnel_parse "$1" >/dev/null'
  if inlib "$V; ssh() { [[ \"\$*\" == *' -W '* ]]; }; stg_tunnel_verify" "$T1" >"$TMP/out" 2>&1; then ok "stg_tunnel_verify passes when every forward listens and opens"; else bad "stg_tunnel_verify (all good)"; cat "$TMP/out"; fi
  if inlib "$V; ssh() { [[ \"\$*\" != *'-W 5.9.0.12:50000 '* ]]; }; stg_tunnel_verify" "$T1" >"$TMP/out" 2>&1; then bad "stg_tunnel_verify passes when the build server cannot open a node port"; else grep -q '5.9.0.12:50000' "$TMP/out" && ok "stg_tunnel_verify fails when the build server cannot open a node port" || { bad "stg_tunnel_verify message"; cat "$TMP/out"; }; fi
  if inlib "TUNNEL_KUBE_PORT=38443; TUNNEL_TALOS_BASE=38010; STG_TUNNEL_OPTS=(-F /dev/null); tunnel_parse \"\$1\" >/dev/null; ssh() { return 0; }; stg_tunnel_verify" "$T1" >"$TMP/out" 2>&1; then bad "stg_tunnel_verify passes when a local port does not listen"; else grep -q 'nothing listens on 127.0.0.1:38011' "$TMP/out" && ok "stg_tunnel_verify fails when a local port does not listen" || { bad "stg_tunnel_verify listener message"; cat "$TMP/out"; }; fi
  # Backlog O-21: before the bootstrap, the forward to stg-1:6443 listens but is not probed; the Talos ports are.
  if inlib "$V; ssh() { [[ \"\$*\" != *'-W 5.9.0.11:6443 '* ]]; }; stg_tunnel_verify" "$T1" >"$TMP/out" 2>&1; then bad "stg_tunnel_verify passes when the Kubernetes API does not answer"; else ok "stg_tunnel_verify fails when the Kubernetes API does not answer"; fi
  if inlib "$V; STG_TUNNEL_NO_KUBE_CHECK=1; ssh() { [[ \"\$*\" != *'-W 5.9.0.11:6443 '* ]]; }; stg_tunnel_verify" "$T1" >"$TMP/out" 2>&1; then ok "stg_tunnel_verify with STG_TUNNEL_NO_KUBE_CHECK=1 does not probe the Kubernetes API"; else bad "stg_tunnel_verify STG_TUNNEL_NO_KUBE_CHECK"; cat "$TMP/out"; fi
  if inlib "$V; STG_TUNNEL_NO_KUBE_CHECK=1; ssh() { [[ \"\$*\" != *'-W 5.9.0.13:50000 '* ]]; }; stg_tunnel_verify" "$T1" >"$TMP/out" 2>&1; then bad "stg_tunnel_verify with STG_TUNNEL_NO_KUBE_CHECK=1 skips a Talos port"; else ok "stg_tunnel_verify with STG_TUNNEL_NO_KUBE_CHECK=1 still probes every Talos port"; fi
  kill "$lpid" 2>/dev/null; wait "$lpid" 2>/dev/null
else
  echo "== admin tunnel: control socket and listener tests skipped (no python3)"
fi
awk '/^stg_tunnel_up\(\)/,/^}/' "$STG/lib.sh" >"$TMP/up.txt"
# stg_tunnel_wait_verify is stg_tunnel_verify, retried for STG_TUNNEL_WAIT seconds (0: once; backlog O-21).
grep -q 'stg_tunnel_wait_verify ||' "$TMP/up.txt" && [[ "$(grep -n 'stg_tunnel_wait_verify ||' "$TMP/up.txt" | cut -d: -f1)" -lt "$(grep -n 'STG_TUNNEL_PORTS="$(tunnel_ports)"' "$TMP/up.txt" | cut -d: -f1)" ]] &&
  awk '/^stg_tunnel_wait_verify\(\)/,/^}/' "$STG/lib.sh" | grep -q 'stg_tunnel_verify && return 0' &&
  ok "stg_tunnel_up checks every forward before it sets STG_TUNNEL_PORTS" || bad "stg_tunnel_up does not verify the forwards first"
W='sleep() { :; }; n=0; stg_tunnel_verify() { n=$((n + 1)); [[ $n -ge 3 ]]; }'
inlib "$W; STG_TUNNEL_WAIT=600; stg_tunnel_wait_verify 2>/dev/null && echo \"passed after \$n\"" >"$TMP/out" 2>&1
grep -qx 'passed after 3' "$TMP/out" && ok "stg_tunnel_wait_verify retries until the node APIs answer (STG_TUNNEL_WAIT)" || { bad "stg_tunnel_wait_verify retry"; cat "$TMP/out"; }
inlib "$W; STG_TUNNEL_WAIT=0; stg_tunnel_wait_verify 2>/dev/null || echo \"failed after \$n\"" >"$TMP/out" 2>&1
grep -qx 'failed after 1' "$TMP/out" && ok "stg_tunnel_wait_verify checks once without STG_TUNNEL_WAIT" || { bad "stg_tunnel_wait_verify once"; cat "$TMP/out"; }
[[ "$(RUUM_STAGING_TUNNEL_WAIT=60 bash -c ". '$STG/lib.sh' && echo \$STG_TUNNEL_WAIT" 2>/dev/null)" == 60 ]] && ! RUUM_STAGING_TUNNEL_WAIT=x bash -c ". '$STG/lib.sh'" 2>/dev/null &&
  ok "RUUM_STAGING_TUNNEL_WAIT sets the wait for the tunnel, and only a number" || bad "RUUM_STAGING_TUNNEL_WAIT does not set the wait"
inlib 'sleep() { :; }; STG_TUNNEL_PORTS="16443 15001"; tunnel_parse "$1" >/dev/null; n=0; stg_tunnel_probe() { n=$((n + 1)); [[ "$1" == 5.9.0.11:6443 && $n -ge 2 ]]; }; stg_tunnel_wait_kube 900 2>/dev/null && echo "kube after $n $STG_TUNNEL_NO_KUBE_CHECK"' "$T1" >"$TMP/out" 2>&1
grep -qx 'kube after 2 0' "$TMP/out" && ok "stg_tunnel_wait_kube waits for stg-1:6443 over the tunnel, then checks it again" || { bad "stg_tunnel_wait_kube"; cat "$TMP/out"; }
inlib 'sleep() { :; }; SECONDS=0; STG_TUNNEL_PORTS="16443 15001"; tunnel_parse "$1" >/dev/null; stg_tunnel_probe() { SECONDS=$((SECONDS + 100)); return 1; }; stg_tunnel_wait_kube 300' "$T1" >"$TMP/out" 2>&1 &&
  bad "stg_tunnel_wait_kube passes when the Kubernetes API never answers" || { grep -q 'did not answer within 300 s' "$TMP/out" && ok "stg_tunnel_wait_kube stops after its time" || { bad "stg_tunnel_wait_kube timeout"; cat "$TMP/out"; }; }
grep -qE '^  --before-bootstrap\)$' "$STG/ops/tunnel-setup.sh" && awk '/--before-bootstrap\)$/,/;;/' "$STG/ops/tunnel-setup.sh" | grep -q 'STG_TUNNEL_NO_KUBE_CHECK=1' &&
  awk '/--before-bootstrap\)$/,/;;/' "$STG/ops/tunnel-setup.sh" | grep -q 'STG_TUNNEL_WAIT=600' &&
  ok "tunnel-setup.sh --before-bootstrap waits for the Talos API and skips the Kubernetes API (fresh create)" || bad "tunnel-setup.sh --before-bootstrap"
grep -q 'if \[\[ "$STG_TUNNEL_FRESH" != 1 \]\] && ssh' "$TMP/up.txt" && grep -q 'stg_tunnel_close_others all' "$TMP/up.txt" &&
  awk '/^STG_TUNNEL_FRESH=1$/ {f=1} f && /^stg_tunnel_up$/ {ok=1} END {exit !ok}' "$STG/ops/tunnel-setup.sh" &&
  ok "tunnel-setup.sh closes every tunnel and tests a new one (never joins)" || bad "tunnel-setup.sh fresh tunnel"

echo "== buildbox-tunnel-user.sh rollback (Kimi review F5)"
R="$TMP/f5"
mkdir -p "$R/stub" "$R/etc/keys" "$R/etc/sshd_config.d"
printf 'Include /etc/ssh/sshd_config.d/*.conf\n' >"$R/etc/sshd_config"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPrObEPrObEPrObEPrObEPrObEPrObEPrObEPrObEPrO root@bb" >"$R/etc/hostkey.pub"
for c in useradd usermod chown; do printf '#!/bin/sh\nexit 0\n' >"$R/stub/$c"; done
printf '#!/bin/sh\ncase "$1" in -u) echo 0 ;; -nG) echo ruumtunnel ;; esac\nexit 0\n' >"$R/stub/id"
printf '#!/bin/sh\nfor a; do last="$a"; done\nmkdir -p "$last"\n' >"$R/stub/install"
printf '#!/bin/sh\necho "root:root 644"\n' >"$R/stub/stat"
printf '#!/bin/sh\ncase "$1" in is-active) [ "$3" = ssh ] ;; reload) exit "${FAKE_RELOAD_RC:-0}" ;; esac\n' >"$R/stub/systemctl"
cat >"$R/stub/sshd" <<'SSHD'
#!/bin/sh
[ "$1" = -t ] && exit "${FAKE_T_RC:-0}"
case "$3" in
  user=ruumtunnel,*) cat "$FAKE_EFF" ;;
  *) echo "allowtcpforwarding no" ;;
esac
SSHD
chmod +x "$R"/stub/*
sed -e "s|^KEYS_DIR=.*|KEYS_DIR=$R/etc/keys|" -e "s|^DROPIN=.*|DROPIN=$R/etc/sshd_config.d/10-ruumtunnel.conf|" \
  -e "s|^SSHD=.*|SSHD=$R/stub/sshd|" -e "s|^SSHD_CONFIG=.*|SSHD_CONFIG=$R/etc/sshd_config|" -e "s|^HOSTKEY_PUB=.*|HOSTKEY_PUB=$R/etc/hostkey.pub|" \
  -e '/-x \/usr\/sbin\/nologin/d' "$bt" >"$R/bt.sh"
if [[ "$(grep -c "$R" "$R/bt.sh")" == 5 ]] && ! grep -q '/usr/sbin/nologin && ' "$R/bt.sh"; then
  KF="$R/etc/keys/ruumtunnel" DF="$R/etc/sshd_config.d/10-ruumtunnel.conf"
  printf '%s\n' "allowtcpforwarding local" "permitopen 5.9.0.11:6443 5.9.0.11:50000" "x11forwarding no" "allowagentforwarding no" "permittty no" \
    "permitlisten none" "allowstreamlocalforwarding no" "permittunnel no" "forcecommand /bin/false" "authorizedkeysfile $KF" >"$R/eff-good"
  sed 's/^permittty no$/permittty yes/' "$R/eff-good" >"$R/eff-bad"
  # bt5 DESCRIPTION WANT_EXIT ENV...: run the patched script with the stubs and ENV.
  bt5() { local what="$1" want="$2"; shift 2; expect "$want" "$what" env PATH="$R/stub:$PATH" "$@" bash "$R/bt.sh" "$KEY" 5.9.0.11; }
  old() { echo "old key line" >"$KF"; echo "# old drop-in" >"$DF"; }
  is_old() { [[ "$(cat "$KF")" == "old key line" && "$(cat "$DF")" == "# old drop-in" ]]; }
  old; bt5 "a failed sshd -T check exits non-zero" 1 FAKE_EFF="$R/eff-bad"
  is_old && ok "a failed sshd -T check puts the previous key file and drop-in back" || bad "sshd -T failure leaves the new config"
  rm -f "$KF" "$DF"; bt5 "a failed sshd -T check on a first install exits non-zero" 1 FAKE_EFF="$R/eff-bad"
  [[ ! -e "$KF" && ! -e "$DF" ]] && ok "a failed sshd -T check on a first install removes the new key file and drop-in" || bad "first-install rollback"
  old; bt5 "a failed sshd -t exits non-zero" 1 FAKE_EFF="$R/eff-good" FAKE_T_RC=1
  is_old && ok "a failed sshd -t puts the previous files back" || bad "sshd -t failure rollback"
  old; bt5 "a failed reload exits non-zero" 1 FAKE_EFF="$R/eff-good" FAKE_RELOAD_RC=1
  is_old && ok "a failed reload puts the previous files back" || bad "reload failure rollback"
  old; bt5 "all checks and the reload pass" 0 FAKE_EFF="$R/eff-good"
  grep -q '^hostkey ssh-ed25519 ' "$TMP/out" && grep -q 'permitopen="5.9.0.11:6443"' "$KF" && grep -q '^Match User ruumtunnel$' "$DF" &&
    ok "on success the new key file and drop-in stay and the host key is printed" || { bad "success path"; cat "$TMP/out"; }
  left="$(find "$R/etc/keys" "$R/etc/sshd_config.d" -type f ! -name ruumtunnel ! -name 10-ruumtunnel.conf)"
  [[ -z "$left" ]] && ok "no temporary files are left" || bad "temporary files are left: $left"
else
  bad "the rollback test could not patch the paths of buildbox-tunnel-user.sh"
fi

echo "== shell syntax"
for f in "$STG"/*.sh "$STG"/ops/*.sh "$STG"/k8s/*.sh; do
  bash -n "$f" 2>"$TMP/out" || { bad "bash -n $f"; cat "$TMP/out"; }
done
ok "bash -n of every script"

echo "== price.sh"
expect 0 "prices the plan under the budget" bash "$STG/price.sh" "$FIX/pricing.json" "$FIX/plan-good.json"
grep -q "Total.* 38\.16" "$TMP/out" && ok "total EUR 38.16 (3 x cx23, lb11, 3 IPv4, snapshot, object storage, Scaleway)" || { bad "total"; cat "$TMP/out"; }
expect 2 "refuses above EUR 50 (cpx22 fallback, review 2 C-2)" bash "$STG/price.sh" "$FIX/pricing.json" "$(mutate dear '(.planned_values.root_module.resources[] | select(.type == "hcloud_server") | .values.server_type) = "cpx22"')"

echo "== secrets"
list="$(bash "$STG/secrets-push.sh" --list)"
if grep -qE '^(HCLOUD_TOKEN|HETZNER_DNS_TOKEN|STRIPE_.*|SCW_ACCESS_KEY|SCW_SECRET_KEY|TOFU_STATE_PASSPHRASE)$' <<<"$list"; then
  bad "secrets-push.sh platform sends a forbidden name"
else
  ok "secrets-push.sh platform never sends HCLOUD_TOKEN, Stripe keys, the full Scaleway key or the passphrase"
fi
step_names="$(sed -n 's/^CLUSTER_SECRET_NAMES="\(.*\)"$/\1/p' "$STG/steps.sh" | tr ' ' '\n' | sort)"
if [[ "$(sort <<<"$list")" == "$step_names" ]]; then ok "secrets-push.sh and steps.sh list the same cluster names"; else bad "secrets-push.sh and steps.sh lists differ"; fi
if grep -rqE 'STRIPE_|HCLOUD_TOKEN' "$STG/k8s/apply.sh"; then bad "k8s/apply.sh names HCLOUD_TOKEN or a Stripe key"; else ok "k8s/apply.sh never puts HCLOUD_TOKEN or a Stripe key into a Secret"; fi

echo "== Zitadel SMTP (backlog O-20)"
ZV="$STG/k8s/values/zitadel.yaml"
ZB="$STG/ops/zitadel-bootstrap.sh"
# The SMTPConfiguration block of the values (until the next key at its indent or less).
zsmtp="$(awk '/^      SMTPConfiguration:/ {on=1; next} on && /^ {0,6}[^ #]/ {on=0} on' "$ZV")"
zval() { sed -n "s/^ *$1: *//p" <<<"$zsmtp" | head -n 1; }
zb() { sed -n "s/^$1=//p" "$ZB" | tr -d "'\""; }
[[ "$(zval Host)" == smtp.tem.scaleway.com:587 ]] && ok "Zitadel SMTP host is Scaleway Transactional Email on 587" || bad "Zitadel SMTP host is '$(zval Host)'"
[[ "$(zval TLS)" == true ]] && ok "Zitadel SMTP TLS is on (STARTTLS on 587)" || bad "Zitadel SMTP TLS is '$(zval TLS)'"
[[ "$(zval From)" == *@notify.staging.ruum.space ]] && ok "the sender is in the verified domain notify.staging.ruum.space" || bad "the sender '$(zval From)' is not in notify.staging.ruum.space"
grep -qiE 'password|user' <<<"$zsmtp" && bad "the values hold an SMTP user or password" || ok "no SMTP user or password literal in the values"
grep -v "^ *#" "$ZV" | grep -qi mailpit && bad "Zitadel still names Mailpit" || ok "Zitadel does not use Mailpit"
for k in user password; do
  n="ZITADEL_DEFAULTINSTANCE_SMTPCONFIGURATION_SMTP_$(tr '[:lower:]' '[:upper:]' <<<"$k")"
  grep -A4 -E "name: $n\$" "$ZV" | tr -d ' \n' | grep -qF "secretKeyRef:name:zitadel-smtpkey:$k" &&
    ok "the values take $n from the Secret zitadel-smtp key $k" || bad "the values do not take $n from zitadel-smtp $k"
done
[[ "$(zb SMTP_HOST)" == "$(zval Host)" && "$(zb SMTP_FROM)" == "$(zval From)" && "$(zb SMTP_FROM_NAME)" == "$(zval FromName)" ]] &&
  ok "zitadel-bootstrap.sh sets the same host, sender and name as the values" || bad "zitadel-bootstrap.sh and the values differ in the SMTP host or sender"
grep -qF '/admin/v1/email/$id/_activate' "$ZB" && grep -qF 'smtp_check || drift=1' "$ZB" &&
  ok "zitadel-bootstrap.sh activates the provider and check reports its drift" || bad "zitadel-bootstrap.sh does not activate or check the SMTP provider"
grep -qxF "printf 'user=%s\\npassword=%s\\n' \"\$SCW_DEFAULT_PROJECT_ID\" \"\$SCW_SMTP_SECRET_KEY\" | secret auth zitadel-smtp" "$STG/k8s/apply.sh" &&
  ok "k8s/apply.sh writes auth/zitadel-smtp from the project ID and SCW_SMTP_SECRET_KEY" || bad "k8s/apply.sh does not write auth/zitadel-smtp"
[[ "$(grep -c 'zitadel-smtp' "$STG/k8s/apply.sh")" == 1 ]] && ok "zitadel-smtp is written in one namespace only" || bad "zitadel-smtp is written more than once"
grep -q SCW_SMTP "$STG/secrets-init.sh" && bad "secrets-init.sh names the SMTP key (it comes from the person)" || ok "secrets-init.sh never generates the SMTP key"
grep -qx SCW_SMTP_SECRET_KEY <<<"$list" && ! grep -qx SCW_SMTP_ACCESS_KEY <<<"$list" &&
  ok "secrets-push.sh sends SCW_SMTP_SECRET_KEY (not the access key, which SMTP does not need)" || bad "secrets-push.sh SMTP names"
grep -qF 'missing_smtp="$(stg_missing SCW_SMTP_SECRET_KEY SCW_DEFAULT_PROJECT_ID)"' "$STG/up.sh" && grep -qF -- '-n "$missing_smtp"' "$STG/up.sh" &&
  ok "up.sh preflight stops when the SMTP key is missing" || bad "up.sh preflight does not check the SMTP key"

echo "== pins (review 2 U-5)"
# shellcheck source=../versions.env
. "$STG/versions.env"
grep -q "ghcr.io/zitadel/zitadel:$ZITADEL_VERSION" "$ROOT/deploy/dev/docker-compose.yml" && ok "Zitadel $ZITADEL_VERSION on the laptop and staging" || bad "deploy/dev uses another Zitadel than $ZITADEL_VERSION"
grep -q "authzed/spicedb:$SPICEDB_VERSION" "$ROOT/deploy/dev/docker-compose.yml" && ok "SpiceDB $SPICEDB_VERSION on the laptop and staging" || bad "deploy/dev uses another SpiceDB than $SPICEDB_VERSION"

echo "== up.sh guard"
expect 1 "up.sh --apply refuses without RUUM_STAGING_APPLY=yes" env -u RUUM_STAGING_APPLY bash "$STG/up.sh" --apply
expect 1 "up.sh refuses a malformed --restore-from" bash "$STG/up.sh" --restore-from 'x;id'

# helm and tofu: from PATH (CI), else from the tools image (the Mac).
have_docker=0
command -v docker >/dev/null && docker info >/dev/null 2>&1 && have_docker=1
if { ! command -v helm >/dev/null || ! command -v tofu >/dev/null; } && [[ $have_docker == 1 ]]; then
  if TOOLS_IMG="$(bash "$STG/tools-image.sh" ensure 2>"$TMP/tools-image.log")"; then
    intools() { docker run --rm --user "$(id -u):$(id -g)" --cap-drop ALL --tmpfs /tmp:rw,exec -e HOME=/tmp -v "$ROOT:$ROOT:ro" -w "$ROOT" "$TOOLS_IMG" "$@"; }
    command -v helm >/dev/null || helm() { intools helm "$@"; }
    command -v tofu >/dev/null || tofu() { intools tofu "$@"; }
    echo "== helm and tofu from the tools image $TOOLS_IMG"
  else
    cat "$TMP/tools-image.log"
  fi
fi
has() { command -v "$1" >/dev/null || declare -F "$1" >/dev/null; }

if has helm; then
  echo "== charts (helm)"
  d="ghcr.io/nemecec/ruum-server@sha256:$(printf '%064d' 0)"
  e="ghcr.io/nemecec/ruum-edge@sha256:$(printf '%064d' 1)"
  expect 0 "helm lint charts/ruum" helm lint "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e"
  PCI="ghcr.io/nemecec/ruum-deploy-controller@sha256:$(printf '%064d' 2)"
  PCC=0123456789abcdef0123456789abcdef01234567
  # The registry's node sources (k8s/apply.sh, registry-node-sources.jq): one /32 per node.
  PNS=(--set 'registry.nodeSources={10.244.1.0/32,10.244.2.0/32}')
  expect 0 "helm lint charts/platform" helm lint "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC"
  expect 0 "render charts/ruum by digest" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e"
  cp "$TMP/out" "$TMP/ruum.yaml"
  # The server and the chart agree on the settings (tests/server-env.sh, crates/ruum-server/env-names.txt).
  se="$HERE/server-env.sh"
  expect 0 "charts/ruum and ruum-server-env set exactly settings the server reads, and all it needs" bash "$se" "$TMP/ruum.yaml"
  sed 's/name: RUUM_SPICEDB_HTTP_URL,/name: RUUM_SPICEDB_ENDPOINT,/' "$TMP/ruum.yaml" >"$TMP/ruum-drift.yaml"
  expect 1 "server-env.sh refuses a renamed setting (RUUM_SPICEDB_ENDPOINT, the first deploy's crash)" bash "$se" "$TMP/ruum-drift.yaml"
  sed 's/name: RUUM_SPICEDB_HTTP_URL,/name: RUUM_SUITE_RLS,/' "$TMP/ruum.yaml" >"$TMP/ruum-drift.yaml"
  expect 1 "server-env.sh refuses a test-only setting in the chart" bash "$se" "$TMP/ruum-drift.yaml"
  sed 's/RUUM_SPICEDB_PRESHARED_KEY=/RUUM_SPICEDB_KEY=/' "$STG/k8s/apply.sh" >"$TMP/apply-drift.sh"
  expect 1 "server-env.sh refuses an unknown key in ruum-server-env" bash "$se" "$TMP/ruum.yaml" "$TMP/apply-drift.sh"
  # The sign-in hint: the IdP IDs come from ruum/ruum-oidc, required (never optional), and the
  # bootstrap writes exactly those keys.
  for k in google microsoft; do
    n="RUUM_OIDC_IDP_$(tr '[:lower:]' '[:upper:]' <<<"$k")"
    if grep -A1 -E "name: $n\$" "$TMP/ruum.yaml" | grep -qE "secretKeyRef: \{ name: ruum-oidc, key: idp-$k \}"; then
      ok "charts/ruum takes $n from ruum-oidc idp-$k"
    else bad "charts/ruum does not take $n from ruum-oidc idp-$k"; fi
    grep -qF "idp-$k=%s" "$STG/ops/zitadel-bootstrap.sh" &&
      ok "zitadel-bootstrap.sh writes idp-$k to ruum-oidc" || bad "zitadel-bootstrap.sh does not write idp-$k to ruum-oidc"
  done
  grep -E 'ruum-oidc' "$TMP/ruum.yaml" | grep -q 'optional' && bad "charts/ruum reads ruum-oidc as optional" || ok "charts/ruum requires every key of ruum-oidc"
  mkdir -p "$TMP/crates/ruum-core/src"
  { grep -vE '^[[:space:]]*(#|$)' "$ROOT/crates/ruum-server/env-names.txt" | cut -d' ' -f1; echo RUUM_NEW_SETTING; } |
    sed 's/.*/"&"/' >"$TMP/crates/ruum-core/src/lib.rs"
  expect 1 "server-env.sh refuses a setting the code reads but env-names.txt does not list" bash "$se" "$TMP/ruum.yaml" "$STG/k8s/apply.sh" "$TMP/crates"
  [[ "$(cat "$TMP/out")" == "the server reads RUUM_NEW_SETTING, but env-names.txt does not list it" ]] || bad "server-env.sh: the only problem is the new setting"
  expect 1 "charts/ruum refuses an image by tag" helm template ruum "$STG/charts/ruum" --set "images.server=ghcr.io/nemecec/ruum-server:main" --set "images.edge=$e"
  expect 1 "charts/ruum refuses another registry (code review F-3)" helm template ruum "$STG/charts/ruum" --set "images.server=evil.example/a@sha256:$(printf '%064d' 0)" --set "images.edge=$e"
  expect 1 "charts/ruum refuses a commit that is not 40 hex" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set-string commit=main
  expect 0 "charts/ruum renders ZeroSSL with a plain email and a full commit" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set acme.issuer=zerossl --set-string acme.email=ops+stg@example.com --set-string commit=0123456789abcdef0123456789abcdef01234567
  expect 1 "charts/ruum refuses an odd acme email" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set acme.issuer=zerossl --set-string "acme.email=a b@c.io"
  expect 1 "charts/ruum refuses production Let's Encrypt" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set acme.issuer=letsencrypt
  expect 1 "charts/ruum refuses ZeroSSL without an email" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set acme.issuer=zerossl
  expect 0 "render charts/platform" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC"
  grep -q "serverName: pg-202611111200" "$TMP/out" && ok "the backup path carries the generation (review 2 R-2)" || bad "backup path generation"
  grep -q "retentionPolicy" "$TMP/out" && bad "barman retention is set (the in-cluster key must need no delete)" || ok "no barman retention (review 1 B-3)"
  expect 0 "render charts/platform in restore mode" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202612010000 --set restoreFrom=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC"
  grep -q "serverName: pg-202611111200" "$TMP/out" && grep -q "recovery:" "$TMP/out" && ok "restore mode bootstraps from the old generation" || bad "restore mode"
  expect 1 "charts/platform refuses an empty generation" helm template platform "$STG/charts/platform" "${PNS[@]}" --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC"
  expect 1 "charts/platform refuses a missing deploy controller image (O-34)" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200
  expect 1 "charts/platform refuses the controller by tag" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=ghcr.io/nemecec/ruum-deploy-controller:main"
  expect 1 "charts/platform refuses a server image as the controller" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$d" --set-string "deployController.commit=$PCC"
  expect 1 "charts/platform refuses a missing controller commit (review of O-34, change 4)" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI"
  expect 1 "charts/platform refuses a short controller commit" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string deployController.commit=0123456
  # Updates without downtime (design 12.7, backlog O-25 and O-26).
  echo "== updates without downtime (O-25, O-26)"
  has_line() { grep -qF -- "$2" "$1"; }
  want() { # want <file> <description> <fixed string>
    if has_line "$1" "$3"; then ok "$2"; else bad "$2 (no '$3')"; fi
  }
  expect 0 "render the ruum-server templates" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --show-only templates/server.yaml
  cp "$TMP/out" "$TMP/server.yaml"
  want "$TMP/server.yaml" "ruum-server runs two replicas" "replicas: 2"
  want "$TMP/server.yaml" "ruum-server uses a rolling update" "type: RollingUpdate"
  want "$TMP/server.yaml" "the rolling update never goes below the replicas (maxUnavailable 0)" "maxUnavailable: 0"
  has_line "$TMP/server.yaml" "Recreate" && bad "ruum-server still uses Recreate" || ok "no Recreate strategy for ruum-server"
  want "$TMP/server.yaml" "the serving pods do not migrate (RUUM_MIGRATE=false)" '{ name: RUUM_MIGRATE, value: "false" }'
  # Card LIMITS-3 (backlog T-331): the chart sets the plan gate, so a deploy keeps it.
  want "$TMP/server.yaml" "plan changes with a lower limit are on in the chart (RUUM_PLAN_DOWNGRADES)" '{ name: RUUM_PLAN_DOWNGRADES, value: "on" }'
  expect 0 "charts/ruum renders server.planDowngrades=paused" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set-string server.planDowngrades=paused --show-only templates/server.yaml
  has_line "$TMP/out" '{ name: RUUM_PLAN_DOWNGRADES, value: "paused" }' && ok "server.planDowngrades=paused pauses the plan gate" || bad "server.planDowngrades=paused does not reach RUUM_PLAN_DOWNGRADES"
  expect 1 "charts/ruum refuses a bare on (YAML true) as server.planDowngrades" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set server.planDowngrades=true
  expect 1 "charts/ruum refuses another server.planDowngrades" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set-string server.planDowngrades=maybe
  # Card ERASE-1: nothing is deleted on staging before a person has read the counts.
  want "$TMP/server.yaml" "the deletion of old records starts as a dry run (RUUM_RETENTION)" '{ name: RUUM_RETENTION, value: "dry-run" }'
  expect 0 "charts/ruum renders server.retention=on" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set-string server.retention=on --show-only templates/server.yaml
  has_line "$TMP/out" '{ name: RUUM_RETENTION, value: "on" }' && ok "server.retention=on turns the deletion on" || bad "server.retention=on does not reach RUUM_RETENTION"
  expect 1 "charts/ruum refuses a bare on (YAML true) as server.retention" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set server.retention=true
  want "$TMP/server.yaml" "the server drains for RUUM_SHUTDOWN_GRACE_SECONDS" '{ name: RUUM_SHUTDOWN_GRACE_SECONDS, value: "35" }'
  want "$TMP/server.yaml" "a preStop pause takes the pod out of the Service before SIGTERM" "sleep: { seconds: 10 }"
  want "$TMP/server.yaml" "ruum-server has a disruption budget" "kind: PodDisruptionBudget"
  want "$TMP/server.yaml" "the disruption budget keeps one server" "minAvailable: 1"
  want "$TMP/server.yaml" "ruum-server pods spread over the nodes" "topologyKey: kubernetes.io/hostname"
  tg="$(awk '/terminationGracePeriodSeconds:/ {print $2; exit}' "$TMP/server.yaml")"
  [[ "$tg" =~ ^[0-9]+$ && "$tg" -gt 45 ]] && ok "terminationGracePeriodSeconds ($tg) is longer than the pause plus the drain (45)" ||
    bad "terminationGracePeriodSeconds '${tg:-none}' is not longer than the pause plus the drain"
  expect 1 "charts/ruum refuses one server replica" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set server.replicas=1
  grep -q "kind: Job" "$TMP/ruum.yaml" && bad "the release renders the migration Job" || ok "the release itself has no migration Job (deploy-chart.sh runs it first)"
  J=(--set "images.server=$d" --set "images.edge=$e" --set-string commit=0123456789abcdef0123456789abcdef01234567 --set migrationJob=true)
  expect 0 "render the migration Job" helm template ruum "$STG/charts/ruum" "${J[@]}" --set-string migrationJobName=ruum-migrate-0123456789ab-202611121200 --show-only templates/migrate-job.yaml
  cp "$TMP/out" "$TMP/job.yaml"
  want "$TMP/job.yaml" "the migration step is a Job" "kind: Job"
  want "$TMP/job.yaml" "the Job runs ruum-server migrate" "args: [migrate]"
  want "$TMP/job.yaml" "the Job runs the new server image by digest" "image: $d"
  want "$TMP/job.yaml" "a failed migration is not retried (backoffLimit 0)" "backoffLimit: 0"
  want "$TMP/job.yaml" "the Job pods carry app: ruum-migrate" "labels: { app: ruum-migrate }"
  has_line "$TMP/job.yaml" "app: ruum-server" && bad "the Job pods carry app: ruum-server (the Service would send them traffic)" || ok "the Job pods are not behind the ruum-server Service"
  # Kimi review of O-25, findings 1 and 5: the owner's DSN only in the Job, from a Secret of its own.
  want "$TMP/job.yaml" "the Job reads the owner's DSN from ruum-migrate-db" "secretKeyRef: { name: ruum-migrate-db, key: DATABASE_URL }"
  has_line "$TMP/job.yaml" "ruum-server-env" && bad "the Job reads ruum-server-env" || ok "the Job does not read ruum-server-env"
  has_line "$TMP/job.yaml" "envFrom" && bad "the Job takes every key of a Secret" || ok "the Job takes no other secret"
  [[ "$(grep -c 'secretKeyRef' "$TMP/job.yaml")" == 1 ]] && ok "the Job reads exactly one secret value" || bad "the Job reads more than one secret value"
  want "$TMP/job.yaml" "the Job restricts the runtime role ruum_app after the migrations" '{ name: RUUM_DB_RUNTIME_ROLE, value: "ruum_app" }'
  expect 1 "charts/ruum refuses a runtime role that is not a plain name" helm template ruum "$STG/charts/ruum" "${J[@]}" --set-string migrationJobName=ruum-migrate-0123456789ab-202611121200 --set-string 'database.runtimeRole=x"; drop' --show-only templates/migrate-job.yaml
  has_line "$TMP/ruum.yaml" "ruum-migrate-db" && bad "the release (serving pods) mounts ruum-migrate-db" || ok "the serving pods never mount the owner's DSN (ruum-migrate-db)"
  # The rollback rule (finding 2): ruum-release records the previous release.
  awk '/^  name: ruum-release$/ {on=1} on && /^---/ {exit} on' "$TMP/ruum.yaml" | grep -qE '^  previous: ""$' &&
    ok "ruum-release records the previous release (empty by default)" || bad "ruum-release has no previous key"
  expect 0 "render ruum-release with a previous commit" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set-string previousCommit=0123456789abcdef0123456789abcdef01234567 --show-only templates/server.yaml
  has_line "$TMP/out" 'previous: "0123456789abcdef0123456789abcdef01234567"' && ok "ruum-release keeps the previous commit" || bad "ruum-release lost the previous commit"
  expect 1 "charts/ruum refuses a previous commit that is not 40 hex" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set-string 'previousCommit=abc,x' --show-only templates/server.yaml
  expect 1 "charts/ruum refuses a migration Job name outside the pattern" helm template ruum "$STG/charts/ruum" "${J[@]}" --set-string 'migrationJobName=x;y' --show-only templates/migrate-job.yaml
  expect 1 "charts/ruum refuses a migration Job without a name" helm template ruum "$STG/charts/ruum" "${J[@]}" --show-only templates/migrate-job.yaml
  expect 0 "render the edge templates" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --show-only templates/edge.yaml
  cp "$TMP/out" "$TMP/edge.yaml"
  want "$TMP/edge.yaml" "the edge is a DaemonSet (an edge on every node behind the load balancer)" "kind: DaemonSet"
  has_line "$TMP/edge.yaml" "kind: Deployment" && bad "the edge is still a Deployment" || ok "no edge Deployment"
  want "$TMP/edge.yaml" "an edge update starts the new pod first (maxSurge 1)" "maxSurge: 1"
  want "$TMP/edge.yaml" "an edge update never stops a node's edge first (maxUnavailable 0)" "maxUnavailable: 0"
  want "$TMP/edge.yaml" "the edge runs as the ServiceAccount ruum-edge" "serviceAccountName: ruum-edge"
  want "$TMP/edge.yaml" "the edge has a preStop pause" "sleep: { seconds: 5 }"
  want "$TMP/edge.yaml" "certificates are in Kubernetes Secrets (storage kubernetes_secret)" "storage kubernetes_secret {"
  want "$TMP/edge.yaml" "the certificate storage is the edge namespace" "namespace edge"
  want "$TMP/edge.yaml" "Caddy drains open connections for 30 s" "grace_period 30s"
  has_line "$TMP/edge.yaml" "file_system" && bad "the edge still keeps certificates in a file system" || ok "no file system storage for certificates"
  # Backlog O-53: the edge is ready only with its certificates, and port 80 has its own Service.
  [[ "$(grep -c 'path: /_edge/ready$' "$TMP/edge.yaml")" == 3 && "$(grep -c 'scheme: HTTPS$' "$TMP/edge.yaml")" == 3 ]] &&
    ok "the edge's startup, readiness and liveness probes ask the ready path over HTTPS (backlog O-53)" || bad "the edge probes do not all ask /_edge/ready over HTTPS"
  for p in startupProbe readinessProbe livenessProbe; do
    awk -v p="          $p:" '$0 == p {on=1; next} on && /^          [a-zA-Z]/ {on=0} on' "$TMP/edge.yaml" | grep -qF '{ name: Host, value: staging.ruum.space }' ||
      bad "the edge's $p does not ask for the public host"
  done
  has_line "$TMP/edge.yaml" "tcpSocket:" && bad "an edge probe is still a TCP check" || ok "no TCP probe on the edge"
  want "$TMP/edge.yaml" "an edge without certificates restarts after its startup probe's 5 minutes" "failureThreshold: 60"
  awk '/^      initContainers:/ {on=1} /^      containers:/ {on=0} on' "$TMP/edge.yaml" >"$TMP/edge-init.yaml"
  grep -qF -- '- name: wait-api-server' "$TMP/edge-init.yaml" && grep -qF "image: $e" "$TMP/edge-init.yaml" && grep -qF 'readOnlyRootFilesystem: true' "$TMP/edge-init.yaml" &&
    ok "the edge waits for the API server in a restricted init container of its own image" || bad "the edge's init container wait-api-server"
  grep -qF '${KUBERNETES_SERVICE_HOST}:${KUBERNETES_SERVICE_PORT}/readyz' "$TMP/edge-init.yaml" && ! grep -qiE 'authorization|serviceaccount/token' "$TMP/edge-init.yaml" &&
    ok "the init container asks the API server's /readyz and sends no token" || bad "the init container does not ask /readyz, or sends the token"
  grep -qF '{ name: SSL_CERT_FILE, value: /var/run/secrets/kubernetes.io/serviceaccount/ca.crt }' "$TMP/edge-init.yaml" &&
    ok "the init container trusts the cluster CA (wget verifies the API server's certificate, review of O-53)" || bad "the init container does not set SSL_CERT_FILE to the cluster CA"
  doc_of_e() { awk -v name="  name: $1" 'function out() { if (index(doc, "\nkind: Service\n") && index(doc, "\n" name "\n")) printf "%s", doc; doc = "\n" }
    BEGIN { doc = "\n" } /^---/ { out(); next } { doc = doc $0 "\n" } END { out() }' "$TMP/edge.yaml"; }
  doc_of_e ruum-edge-http >"$TMP/edge-http.yaml"
  grep -qF 'publishNotReadyAddresses: true' "$TMP/edge-http.yaml" && grep -qF 'nodePort: 30081 }' "$TMP/edge-http.yaml" && grep -qF 'externalTrafficPolicy: Local' "$TMP/edge-http.yaml" && ! grep -qF 'port: 443' "$TMP/edge-http.yaml" &&
    ok "port 80 reaches edges that are not ready yet (ruum-edge-http, nodePort 30081), port 443 does not" || bad "the Service ruum-edge-http"
  doc_of_e ruum-edge >"$TMP/edge-svc.yaml"
  grep -qF 'nodePort: 30443 }' "$TMP/edge-svc.yaml" && ! grep -qF publishNotReadyAddresses "$TMP/edge-svc.yaml" &&
    ok "port 443 reaches only ready edges (ruum-edge)" || bad "the Service ruum-edge sends 443 to edges that are not ready"
  want "$TMP/edge.yaml" "a handshake without a server name gets the public host's certificate" "default_sni staging.ruum.space"
  # site NAME: the lines of that Caddyfile site, without the indentation (awk reads to the end:
  # no SIGPIPE under pipefail).
  site() { sed 's/^    //' "$TMP/edge.yaml" | awk -v s="$1 {" '$0 == s {on=1} on {print} on && /^\}/ {on=0}' | tr -d '\t'; }
  [[ "$(site staging.ruum.space)" == *$'\nhandle /_edge/ready {\nrespond "ready" 200\n}\n'* ]] &&
    ok "the public site answers the ready path itself (no upstream)" || bad "the public site does not answer /_edge/ready itself"
  [[ "$(site http://)" == *$'\nhandle /_edge/alive {\nrespond "alive" 200\n}\nhandle {\nredir https://{host}{uri} 308\n}\n'* ]] &&
    ok "port 80 answers the alive path without a certificate, and redirects the rest" || bad "the port 80 site does not answer /_edge/alive"
  expect 0 "render the platform for the edge and deployer rights" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC"
  cp "$TMP/out" "$TMP/platform.yaml"
  # Backlog O-55: finished blob-copy Jobs do not stay.
  awk '/^# Source: [a-z-]*\/templates\/blob-copy.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/blob-copy.yaml"
  grep -qxF '  failedJobsHistoryLimit: 1' "$TMP/blob-copy.yaml" && grep -qxF '      ttlSecondsAfterFinished: 172800' "$TMP/blob-copy.yaml" &&
    ok "blob-copy keeps one failed Job and deletes finished Jobs after two days (backlog O-55)" || bad "blob-copy's Job history limit or ttlSecondsAfterFinished"
  grep -qF "rclone copy hetzner:ruum-staging-blobs-768usm secure:" "$TMP/blob-copy.yaml" && grep -qF "value: \"https://$HCLOUD_LOCATION.your-objectstorage.com\"" "$TMP/blob-copy.yaml" &&
    ok "blob-copy reads the blob bucket at the endpoint of its location ($HCLOUD_LOCATION)" || bad "blob-copy's source bucket or endpoint"
  awk '/^# Source: [a-z-]*\/templates\/edge-rbac.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/edge-rbac.yaml"
  want "$TMP/edge-rbac.yaml" "the platform makes the ServiceAccount ruum-edge" "name: ruum-edge"
  if grep -qE 'kind: Cluster(Role|RoleBinding)' "$TMP/edge-rbac.yaml"; then bad "the edge gets cluster-wide rights"; else ok "the edge's rights are namespaced"; fi
  [[ "$(grep -cE '^  namespace: edge$' "$TMP/edge-rbac.yaml")" == 3 ]] && ok "the edge's ServiceAccount, Role and RoleBinding are in edge" || bad "edge-rbac.yaml objects outside the edge namespace"
  [[ "$(grep -E 'resources: \[' "$TMP/edge-rbac.yaml" | tr -d ' ' | sort | tr '\n' ' ')" == "resources:[leases] resources:[secrets] " ]] &&
    ok "the edge may touch only Secrets and Leases" || bad "the edge Role names other resources: $(grep -E 'resources:' "$TMP/edge-rbac.yaml" | tr '\n' ' ')"
  # The runtime driver's rights (I6-1): its Role in ruum-apps only, exactly these rules (the
  # driver's tests read the same file and the fake API server refuses everything else).
  awk '/^# Source: [a-z-]*\/templates\/runtime-rbac.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/runtime-rbac.yaml"
  want_rules='  - { apiGroups: ["authentication.k8s.io"], resources: [tokenreviews], verbs: [create] }
  - { apiGroups: [""], resources: [pods], verbs: [create, get, list, delete] }
  - { apiGroups: [""], resources: [pods/log], verbs: [get] }
  - { apiGroups: [""], resources: [configmaps], verbs: [create, get, list, update, delete] }'
  # Backlog S-89 (I6-20): no verb on Secrets at all (the values are sealed into the records), and
  # the one cluster-wide right is creating TokenReviews (the supervisor listener's check).
  [[ "$(grep -E '^  - \{ apiGroups' "$TMP/runtime-rbac.yaml")" == "$want_rules" ]] &&
    ok "the runtime driver may make pods and records of sandboxes and TokenReviews, and has no verb on Secrets" || bad "the runtime driver's rules differ: $(grep -E 'apiGroups' "$TMP/runtime-rbac.yaml" | tr '\n' ' ')"
  grep -qE 'resources: \[secrets\]' "$TMP/runtime-rbac.yaml" && bad "the runtime driver has a rule on Secrets" || ok "the runtime driver has no rule on Secrets"
  [[ "$(grep -cE '^kind: ClusterRole$' "$TMP/runtime-rbac.yaml")" == 1 && "$(grep -cE '^kind: ClusterRoleBinding$' "$TMP/runtime-rbac.yaml")" == 1 ]] &&
    awk 'BEGIN{RS="---"} /kind: ClusterRoleBinding\n/' "$TMP/runtime-rbac.yaml" | grep -qE '^    name: ruum-server$' &&
    awk 'BEGIN{RS="---"} /kind: ClusterRole\n/' "$TMP/runtime-rbac.yaml" | grep -cE '^  - \{' | grep -qx 1 &&
    ok "its only cluster-wide right is one ClusterRole (TokenReviews), bound to ruum/ruum-server" || bad "runtime-rbac.yaml has other cluster-wide rights"
  [[ "$(grep -cE '^  namespace: ruum-apps$' "$TMP/runtime-rbac.yaml")" == 3 && "$(grep -cE '^  namespace: ruum$' "$TMP/runtime-rbac.yaml")" == 1 ]] &&
    ok "its Role, RoleBinding and the sandbox account are in ruum-apps, its ServiceAccount in ruum" || bad "runtime-rbac.yaml objects in other namespaces"
  awk 'BEGIN{RS="---"} /name: ruum-sandbox\n/' "$TMP/runtime-rbac.yaml" | grep -qxF 'automountServiceAccountToken: false' &&
    ! grep -qE '^ +name: ruum-sandbox$' <(awk 'BEGIN{RS="---"} /kind: (Cluster)?RoleBinding\n/' "$TMP/runtime-rbac.yaml") &&
    ok "the sandbox account ruum-sandbox mounts no token and has no binding" || bad "the sandbox account ruum-sandbox has a binding or mounts a token"
  awk 'BEGIN{RS="---"} /kind: RoleBinding\n/' "$TMP/runtime-rbac.yaml" | grep -qE '^    name: ruum-server$' &&
    ok "the Role is bound to ruum/ruum-server only" || bad "the runtime driver's RoleBinding has another subject"
  grep -qxF 'automountServiceAccountToken: false' "$TMP/runtime-rbac.yaml" && ok "the ServiceAccount mounts no token by default" || bad "the ServiceAccount ruum-server mounts a token in every pod"
  # The Kubernetes builder (card I6-13, builder-rbac.yaml): pods and their logs in ruum-builds only.
  awk '/^# Source: [a-z-]*\/templates\/builder-rbac.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/builder-rbac.yaml"
  [[ "$(grep -E '^  - \{ apiGroups' "$TMP/builder-rbac.yaml")" == '  - { apiGroups: [""], resources: [pods], verbs: [create, get, list, delete] }
  - { apiGroups: [""], resources: [pods/log], verbs: [get] }' ]] &&
    ok "the builder may make, read and delete build pods and read their logs, nothing else" || bad "the builder's rules differ: $(grep -E 'apiGroups' "$TMP/builder-rbac.yaml" | tr '\n' ' ')"
  ! grep -qE 'kind: ClusterRole' "$TMP/builder-rbac.yaml" && ok "the builder has no cluster-wide right" || bad "builder-rbac.yaml has a cluster-wide right"
  awk 'BEGIN{RS="---"} /name: ruum-build\n/' "$TMP/builder-rbac.yaml" | grep -qxF 'automountServiceAccountToken: false' &&
    ok "the build pods' account mounts no token" || bad "the account ruum-build mounts a token"
  awk 'BEGIN{RS="---"} /name: builds-only-to-egress-and-channel\n/' "$TMP/builder-rbac.yaml" | grep -oE 'port: [0-9]+' | tr '\n' ' ' | grep -qx 'port: 3128 port: 8092 port: 8098 ' &&
    ok "build pods reach only the egress proxy and the build channel (its check build's port too)" || bad "the build pods' egress policy differs"
  # Decision 0008-5 (2026-11-29): the cluster registry is on by default; off renders none.
  grep -q 'kind: Deployment' <(awk '/^# Source: [a-z-]*\/templates\/registry.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml") &&
    ok "the cluster registry is on by default (card I6-13, decision 0008-5)" || bad "the cluster registry does not render by default"
  expect 0 "render charts/platform with the cluster registry off" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set registry.enabled=false
  ! grep -q '^# Source: [a-z-]*/templates/registry.yaml' "$TMP/out" &&
    ok "registry.enabled=false renders no registry (going back)" || bad "registry.enabled=false still renders the registry"
  expect 0 "render charts/platform with the cluster registry (I6-13)" helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set registry.enabled=true
  awk '/^# Source: [a-z-]*\/templates\/registry.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/out" >"$TMP/registry.yaml"
  # registry-clients: ruum-server, the node subnet and one /32 per node (the flannel.1 address a
  # pull from another node arrives from), never the pod range.
  awk '/^  name: registry-clients$/ {on=1} on && /^---/ {exit} on' "$TMP/registry.yaml" >"$TMP/registry-clients.yaml"
  [[ "$(grep -oE 'cidr: [0-9./]+' "$TMP/registry-clients.yaml" | sort | tr '\n' ' ')" == "cidr: 10.20.1.0/24 cidr: 10.244.1.0/32 cidr: 10.244.2.0/32 " ]] &&
    ok "registry-clients lets in the node subnet and one /32 per node (two nodes), no pod range" || bad "registry-clients has other address blocks: $(grep -oE 'cidr: [0-9./]+' "$TMP/registry-clients.yaml" | tr '\n' ' ')"
  expect 1 "charts/platform refuses the registry without node sources" helm template platform "$STG/charts/platform" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set 'registry.nodeSources={}'
  expect 1 "charts/platform refuses a node source wider than a /32 (the pod range)" helm template platform "$STG/charts/platform" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set 'registry.nodeSources={10.244.0.0/16}'
  expect 1 "charts/platform refuses a node source that is not an IPv4 /32" helm template platform "$STG/charts/platform" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set 'registry.nodeSources={10.244.1.0/32,any}'
  expect 0 "charts/platform renders no registry and needs no node sources when it is off" helm template platform "$STG/charts/platform" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set registry.enabled=false
  # The derivation of k8s/apply.sh (registry-node-sources.jq) from the nodes' pod ranges.
  printf '%s' '{"items":[{"metadata":{"name":"stg-1"},"spec":{"podCIDR":"10.244.1.0/24"}},{"metadata":{"name":"stg-2"},"spec":{"podCIDR":"10.244.2.0/24"}}]}' >"$TMP/nodes.json"
  [[ "$(jq -ce -f "$STG/k8s/registry-node-sources.jq" "$TMP/nodes.json")" == '["10.244.1.0/32","10.244.2.0/32"]' ]] &&
    ok "registry-node-sources.jq gives one /32 per node from spec.podCIDR" || bad "registry-node-sources.jq does not give one /32 per node"
  printf '%s' '{"items":[{"metadata":{"name":"stg-1"},"spec":{}}]}' >"$TMP/nodes-none.json"
  printf '%s' '{"items":[]}' >"$TMP/nodes-empty.json"
  printf '%s' '{"items":[{"metadata":{"name":"stg-1"},"spec":{"podCIDR":"10.244.1.7/24"}}]}' >"$TMP/nodes-odd.json"
  expect 5 "registry-node-sources.jq refuses a node without a pod range" jq -ce -f "$STG/k8s/registry-node-sources.jq" "$TMP/nodes-none.json"
  expect 5 "registry-node-sources.jq refuses an empty node list" jq -ce -f "$STG/k8s/registry-node-sources.jq" "$TMP/nodes-empty.json"
  expect 5 "registry-node-sources.jq refuses a pod range that is not a network address" jq -ce -f "$STG/k8s/registry-node-sources.jq" "$TMP/nodes-odd.json"
  printf '%s' '{"items":[{"metadata":{"name":"stg-1"},"spec":{"podCIDR":"10.244.1.0/23"}}]}' >"$TMP/nodes-23.json"
  printf '%s' '{"items":[{"metadata":{"name":"stg-1"},"spec":{"podCIDR":"10.244.1.0/16"}}]}' >"$TMP/nodes-16.json"
  expect 5 "registry-node-sources.jq refuses a misaligned /23 (10.244.1.0/23 is not a network address)" jq -ce -f "$STG/k8s/registry-node-sources.jq" "$TMP/nodes-23.json"
  expect 5 "registry-node-sources.jq refuses a /16 pod range" jq -ce -f "$STG/k8s/registry-node-sources.jq" "$TMP/nodes-16.json"
  # helmfile renders the whole file (requiredEnv) for every selector, so apply.sh exports the
  # node sources before its first helmfile call (Kimi, node22-on netpol review, finding 2).
  ns_line="$(grep -n '^export REGISTRY_NODE_SOURCES$' "$STG/k8s/apply.sh" | head -1 | cut -d: -f1)"
  hf_line="$(grep -n '^helmfile ' "$STG/k8s/apply.sh" | head -1 | cut -d: -f1)"
  [[ -n "$ns_line" && -n "$hf_line" && "$ns_line" -lt "$hf_line" ]] &&
    ok "apply.sh exports REGISTRY_NODE_SOURCES before its first helmfile call" || bad "apply.sh calls helmfile before it exports REGISTRY_NODE_SOURCES (line ${ns_line:-none} vs ${hf_line:-none})"
  # The netpol probe covers the registry (an unknown pod on every node, the edge, a sandbox; the
  # ruum-server and node pulls as positive controls; host-network pods refused) and fails, not
  # skips, when the Service cannot be read.
  np="$STG/ops/netpol-probe.sh"
  grep -qF '"nodeName":"' "$np" && grep -qF 'check edge "$out" "$T_REG" closed' "$np" && grep -qF 'check sandbox "$out" "$T_REG" closed' "$np" &&
    grep -qF 'check ruum-server "$out" "$T_REG" open' "$np" && grep -qF 'talosctl -n "$ip" image pull "$NODE22_BASE"' "$np" &&
    grep -qF '"hostNetwork":true' "$np" && grep -qF -- '--ignore-not-found -o name' "$np" &&
    ok "netpol-probe.sh checks the registry's paths (every node, edge, sandbox, ruum-server, node pulls, host network)" || bad "netpol-probe.sh lacks a registry path"
  # ops/node-snapshot.sh (the probe's node list) fails closed, with a fake kubectl (Kimi, node22-on
  # netpol review round 2): a read error, an empty list, a node without or with two InternalIPs.
  NSB="$TMP/nodesnap"; mkdir -p "$NSB"
  cat >"$NSB/kubectl" <<'FK'
#!/usr/bin/env bash
[[ "$*" == "get nodes -o json" ]] || { echo "fake kubectl: unexpected $*" >&2; exit 9; }
case "$NS_CASE" in
  fail) echo "connection refused" >&2; exit 1 ;;
  ok) echo '{"items":[{"metadata":{"name":"stg-1"},"status":{"addresses":[{"type":"InternalIP","address":"10.20.1.11"},{"type":"Hostname","address":"stg-1"}]}},{"metadata":{"name":"stg-2"},"status":{"addresses":[{"type":"InternalIP","address":"10.20.1.12"}]}}]}' ;;
  empty) echo '{"items":[]}' ;;
  noip) echo '{"items":[{"metadata":{"name":"stg-1"},"status":{"addresses":[{"type":"InternalIP","address":"10.20.1.11"}]}},{"metadata":{"name":"stg-2"},"status":{"addresses":[{"type":"Hostname","address":"stg-2"}]}}]}' ;;
  twoip) echo '{"items":[{"metadata":{"name":"stg-1"},"status":{"addresses":[{"type":"InternalIP","address":"10.20.1.11"},{"type":"InternalIP","address":"10.20.1.21"}]}}]}' ;;
esac
FK
  chmod +x "$NSB/kubectl"
  snap() { env PATH="$NSB:$PATH" NS_CASE="$1" bash "$STG/ops/node-snapshot.sh"; }
  [[ "$(snap ok 2>/dev/null | tr '\n' ';')" == "stg-1 10.20.1.11;stg-2 10.20.1.12;" ]] &&
    ok "node-snapshot.sh lists every node with its InternalIP" || bad "node-snapshot.sh does not list every node"
  expect 1 "node-snapshot.sh fails when the nodes cannot be read" snap fail
  expect 1 "node-snapshot.sh fails on an empty node list" snap empty
  expect 1 "node-snapshot.sh fails on a node without an InternalIP" snap noip
  expect 1 "node-snapshot.sh fails on a node with two InternalIPs" snap twoip
  [[ -z "$(snap noip 2>/dev/null)" ]] && ok "node-snapshot.sh prints no partial list on failure" || bad "node-snapshot.sh prints a partial list on failure"
  grep -qF 'node-snapshot.sh")"; then' "$np" && grep -qF 'cannot read the live release (deployment ruum/ruum-server)' "$np" &&
    ok "netpol-probe.sh fails (not skips) when the nodes or the live release cannot be read" || bad "netpol-probe.sh can skip nodes or the builder check on a read error"
  # Every node is probed: the node list is read on fd 3, since kubectl run -i reads stdin (the
  # first live run probed only stg-1), and the count of probed nodes is checked.
  [[ "$(grep -c 'while read -r node .* <&3; do' "$np")" == 2 && "$(grep -c 'done 3<<<"$nodes_snap"' "$np")" == 2 ]] && grep -qF 'probed $probed of' "$np" &&
    ok "netpol-probe.sh reads the node list on fd 3 and checks that every node was probed" || bad "netpol-probe.sh may stop after the first node (kubectl run -i reads stdin)"
  grep -qF "$(sed -n 's/^NODE22_BASE=//p' "$np")" "$STG/README.md" && ok "the netpol probe pulls the base image of README node22 step 5" || bad "NODE22_BASE of netpol-probe.sh differs from the README's base image"
  # Card REG-CAP: apply.sh adds the sweep user to the registry's htpasswd (also to a Secret made
  # before the card), restarts a running registry then, and gives only the server its password.
  grep -qF 'registry_user ruum-sweep "$STG_REGISTRY_SWEEP_PASSWORD"' "$STG/k8s/apply.sh" &&
    grep -qF "! grep -q '^ruum-sweep:' <<<\"\$htpasswd_now\"" "$STG/k8s/apply.sh" &&
    grep -qF 'RUUM_SECRET_READERS=(ruum-registry/ruum-registry ' "$STG/ops/secret-readers.sh" &&
    grep -qF "printf 'sweep-password=%s\\n' \"\$STG_REGISTRY_SWEEP_PASSWORD\" | secret ruum ruum-registry-sweep" "$STG/k8s/apply.sh" &&
    ok "apply.sh makes the sweep user of the registry and its Secret ruum/ruum-registry-sweep (REG-CAP)" ||
    bad "apply.sh does not make the sweep user of the registry (REG-CAP)"
  grep -qF 'jq -ce -f "$HERE/registry-node-sources.jq"' "$STG/k8s/apply.sh" && grep -qF 'nodeSources: {{ requiredEnv "REGISTRY_NODE_SOURCES" }}' "$STG/k8s/helmfile.yaml.gotmpl" &&
    ok "the platform step derives the node sources (apply.sh) and the platform release requires them (helmfile)" || bad "the node sources are not derived in apply.sh or not required in the helmfile"
  grep -qF 'clusterIP: 10.96.0.50' "$TMP/registry.yaml" && grep -qF '"anonymousPolicy": []' "$TMP/registry.yaml" &&
    grep -qF '{ "users": ["ruum-pull"], "actions": ["read"] }' "$TMP/registry.yaml" && grep -qF '{ "users": ["ruum-push"], "actions": ["read", "create"] }' "$TMP/registry.yaml" &&
    ok "the registry: a fixed address, no anonymous access, pull reads, push reads and creates" || bad "the registry's address or access rules differ"
  grep -qE 'image: [a-z0-9./:-]+@sha256:[0-9a-f]{64}$' "$TMP/registry.yaml" && grep -qF 'readOnlyRootFilesystem: true' "$TMP/registry.yaml" &&
    ok "the registry runs its image by digest with a read-only root" || bad "the registry image is not by digest or its root is writable"
  # Card APPS-STG: zot's garbage collection deletes every manifest without a tag unless a
  # retention policy says deleteUntagged: false; the builder pushes by digest only, so on staging
  # every app image and the base image went a day after its push (image_not_found).
  sed -n '/^  config.json: |$/,/^---$/p' "$TMP/registry.yaml" | sed '1d;$d' | sed 's/^    //' >"$TMP/zot.json"
  jq -e '.storage.gc == true and .storage.retention.policies == [{"repositories": ["**"], "deleteReferrers": false, "deleteUntagged": false}]' "$TMP/zot.json" >/dev/null 2>&1 &&
    ok "the registry keeps manifests without a tag (one retention policy for every repository, deleteUntagged false; the blob GC stays on)" ||
    bad "the registry's config is not JSON or its garbage collection may delete untagged manifests (app images by digest)"
  # Card REG-CAP: app images (ruum/**) have their own rules (zot takes the longest pattern): the
  # sweep user may read and delete them and nothing else; it has no right on other repositories
  # (base images), and no user but the sweep may delete or update anything.
  jq -e '.http.accessControl.repositories as $r
    | ($r | keys | sort) == ["**", "ruum/**"]
    and $r["ruum/**"].anonymousPolicy == [] and $r["**"].anonymousPolicy == []
    and $r["ruum/**"].policies == [
      {"users": ["ruum-pull"], "actions": ["read"]},
      {"users": ["ruum-push"], "actions": ["read", "create"]},
      {"users": ["ruum-sweep"], "actions": ["read", "delete"]}]
    and $r["**"].policies == [
      {"users": ["ruum-pull"], "actions": ["read"]},
      {"users": ["ruum-push"], "actions": ["read", "create"]}]
    and ([.. | objects | select(has("defaultPolicy") or has("adminPolicy"))] == [])' "$TMP/zot.json" >/dev/null 2>&1 &&
    ok "the registry: the sweep user reads and deletes app images (ruum/**) only; pull and push keep their rights; no default or admin policy (REG-CAP)" ||
    bad "the registry's access rules for the sweep of app images differ (REG-CAP)"
  # The same config against a real zot (tests/registry-e2e.sh, run by hand or on the build server:
  # it needs cargo) reads the config from the chart the same way.
  bash -n "$HERE/registry-e2e.sh" && grep -qF "sed -n '/^  config.json: |\$/,/^---\$/p'" "$HERE/registry-e2e.sh" &&
    ok "registry-e2e.sh parses and reads the chart's registry config (REG-CAP)" || bad "registry-e2e.sh (REG-CAP)"
  # The config file is mounted by subPath, which a running pod never sees change: its hash is in
  # the pod template, so a change of the file rolls the registry.
  h1="$(grep -E '^ +ruum.space/config: ' "$TMP/registry.yaml")"
  helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set registry.enabled=true >"$TMP/reg-a.yaml" 2>/dev/null
  sed 's/"gcInterval": "6h"/"gcInterval": "5h"/' "$STG/charts/platform/templates/registry.yaml" >"$TMP/registry-tpl-changed.yaml"
  mkdir -p "$TMP/chart-changed" && cp -R "$STG/charts/platform/." "$TMP/chart-changed/" && cp "$TMP/registry-tpl-changed.yaml" "$TMP/chart-changed/templates/registry.yaml"
  helm template platform "$TMP/chart-changed" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" --set registry.enabled=true >"$TMP/reg-b.yaml" 2>/dev/null
  h2="$(grep -E '^ +ruum.space/config: ' "$TMP/reg-b.yaml")"
  [[ -n "$h1" && "$h1" == "$(grep -E '^ +ruum.space/config: ' "$TMP/reg-a.yaml")" && "$h1" != "$h2" ]] &&
    ok "a change of the registry's config file changes the pod template (the subPath mount never updates)" ||
    bad "the registry pod's config hash does not follow its config file"
  awk '/^  name: pg-clients$/ {on=1} on && /^---/ {exit} on' "$TMP/platform.yaml" | grep -qF "matchLabels: { app: ruum-migrate }" &&
    ok "the network policy lets the migration Job reach Postgres" || bad "the migration Job cannot reach Postgres (pg-clients)"
  # Backlog O-34: the deploy controller runs the migration Job, the deployer does not.
  awk '/^# Source: [a-z-]*\/templates\/deploy-controller.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/controller.yaml"
  awk 'BEGIN{RS="---"} /kind: Role\n/ && /name: deploy-controller\n/ && /namespace: ruum\n/' "$TMP/controller.yaml" >"$TMP/controller-ruum.yaml"
  grep -qF "resources: [jobs]" "$TMP/controller-ruum.yaml" &&
    ok "the deploy controller may run the migration Job in ruum" || bad "the deploy controller cannot run the migration Job in ruum"
  awk 'BEGIN{RS="---"} /kind: Role\n/ && /name: deploy-controller\n/ && /namespace: edge\n/' "$TMP/controller.yaml" | grep -qF "jobs" &&
    bad "the deploy controller may run Jobs in edge" || ok "the deploy controller runs Jobs only in ruum"
  awk '/^# Source: [a-z-]*\/templates\/deployer-rbac.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/deployer-rbac.yaml"
  grep -qE 'jobs.*verbs: \[[^]]*create' "$TMP/deployer-rbac.yaml" && bad "the deployer may create Jobs" || ok "the deployer creates no Job (O-34)"
  awk '/^# Source: [a-z-]*\/templates\/cnpg.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/cnpg.yaml"
  grep -A4 -E '^ +- name: ruum_app$' "$TMP/cnpg.yaml" | grep -qF 'passwordSecret: { name: pg-role-ruum-app }' &&
    ok "CNPG manages the runtime role ruum_app" || bad "CNPG has no managed role ruum_app"
  grep -A4 -E '^ +- name: ruum_app$' "$TMP/cnpg.yaml" | grep -qE 'inRoles|superuser: true|createdb: true|createrole: true' &&
    bad "ruum_app gets a membership or a special right" || ok "ruum_app has no membership and no special right"
  grep -B1 -A2 -F 'resourceNames: [ruum-deploy]' "$TMP/controller-ruum.yaml" | grep -qF 'verbs: [get, update]' &&
    ok "the deploy controller may read and update only the Lease ruum-deploy (the deploy lock)" || bad "the deploy controller has no rights on the deploy lock"
  grep -qE 'resources: \[secrets\]' "$TMP/controller.yaml" && bad "the deploy controller has a rule on Secrets" || ok "the deploy controller has no rule on Secrets"
  grep -qE '^ +- \{.*resources: \[[^]]*secrets' "$TMP/deployer-rbac.yaml" && bad "the deployer has a rule on Secrets" || ok "the deployer has no rule on Secrets"
  jl="$(grep -nF -- '--show-only templates/migrate-job.yaml' "$dc" | head -1 | cut -d: -f1)"
  hl="$(grep -nE '^[[:space:]]*helm upgrade' "$dc" | head -1 | cut -d: -f1)"
  [[ -n "$jl" && -n "$hl" && "$jl" -lt "$hl" ]] && ok "deploy-chart.sh runs the migration Job before the rollout" || bad "deploy-chart.sh: the migration Job is not before helm upgrade"
  grep -qF 'not rolling out, the old release keeps serving' "$dc" && ok "deploy-chart.sh stops when the migration step fails" || bad "deploy-chart.sh rolls out after a failed migration step"
  # The deploy controller (backlog O-34, decision 0008-2): the deployer may only write release
  # requests. ops/rbac-check.sh reads every binding of the deployer in the rendered manifests.
  echo "== the deployer's rights (O-34, ops/rbac-check.sh static)"
  rc="$STG/ops/rbac-check.sh"
  cat "$TMP/platform.yaml" "$TMP/ruum.yaml" "$STG"/k8s/manifests/*.yaml >"$TMP/all.yaml"
  expect 0 "the rendered manifests let the deployer only write release requests" bash "$rc" static "$TMP/all.yaml"
  # O-51: all three observer Roles have the complete, read-only troubleshooting rights.
  awk '/^# Source: [a-z-]*\/templates\/observer-rbac.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" >"$TMP/observer-rbac.yaml"
  for rule in \
    '  - { apiGroups: [""], resources: [pods, events], verbs: [get, list, watch] }' \
    '  - { apiGroups: [events.k8s.io], resources: [events], verbs: [get, list, watch] }' \
    '  - { apiGroups: [apps], resources: [deployments, daemonsets, replicasets], verbs: [get, list, watch] }' \
    '  - { apiGroups: [batch], resources: [jobs], verbs: [get, list, watch] }' \
    '  - { apiGroups: [""], resources: [pods/log], verbs: [get] }'; do
    [[ "$(grep -cxF "$rule" "$TMP/observer-rbac.yaml")" == 3 ]] &&
      ok "all observer Roles grant $rule" || bad "observer Role missing $rule"
  done
  grep -qF 'kubernetes.io/service-account.name: observer' "$TMP/observer-rbac.yaml" &&
    ok "observer has its own token Secret" || bad "observer token Secret missing"
  # Each way back to the Secrets is refused. rbac_mutant NAME DESCRIPTION SED: the deployer Role
  # of ruum gets one more rule (or the file another change), and the check must fail.
  rbac_mutant() {
    sed "$3" "$TMP/all.yaml" >"$TMP/rbac-$1.yaml"
    cmp -s "$TMP/all.yaml" "$TMP/rbac-$1.yaml" && { bad "rbac mutant $1 changed nothing"; return; }
    expect 1 "rbac-check refuses $2" bash "$rc" static "$TMP/rbac-$1.yaml"
  }
  OBSERVER_RULE='/resources: \[pods\/log\], verbs: \[get\] }/a\
'
  for resource in secrets configmaps pods/exec pods/attach pods/portforward pods/ephemeralcontainers serviceaccounts/token services '*'; do
    rbac_mutant "observer-resource-${resource//\//-}" "observer reading $resource" "${OBSERVER_RULE}  - { apiGroups: [\"\"], resources: [$resource], verbs: [get] }"
  done
  for verb in create update patch delete deletecollection '*'; do
    rbac_mutant "observer-verb-$verb" "observer $verb pods" "${OBSERVER_RULE}  - { apiGroups: [\"\"], resources: [pods], verbs: [$verb] }"
  done
  rbac_mutant observer-log-list "observer listing logs" 's/resources: \[pods\/log\], verbs: \[get\]/resources: [pods\/log], verbs: [get, list]/'
  rbac_mutant observer-group "observer reading pods in the wrong API group" "${OBSERVER_RULE}  - { apiGroups: [apps], resources: [pods], verbs: [get] }"
  rbac_mutant observer-unreadable "an unreadable observer rule" "${OBSERVER_RULE}  - apiGroups: [\"\"]"
  rbac_mutant observer-missing "missing observer bindings" 's/name: observer$/name: other-observer/'
  # Extra bindings must be checked too, including an observer named as a User.
  for subject in ServiceAccount User Group; do
    case "$subject" in
      ServiceAccount) subject_name=observer ;;
      User) subject_name=system:serviceaccount:ruum:observer ;;
      Group) subject_name=system:serviceaccounts:ruum ;;
    esac
    cp "$TMP/all.yaml" "$TMP/observer-binding.yaml"
    cat >>"$TMP/observer-binding.yaml" <<YAML
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: observer-extra
  namespace: ruum
subjects:
  - kind: $subject
    name: $subject_name
    namespace: ruum
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: view
YAML
    expect 1 "observer cannot receive a ClusterRole through $subject" bash "$rc" static "$TMP/observer-binding.yaml"
  done
  RUUM_RULE='/resourceNames: \[ruum-release\], verbs: \[get\] }/a\
'
  rbac_mutant pods "the deployer creating a pod in ruum" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [pods], verbs: [create] }"
  rbac_mutant jobs "the deployer creating a Job in ruum" "${RUUM_RULE}  - { apiGroups: [batch], resources: [jobs], verbs: [get, create] }"
  rbac_mutant deploys "the deployer patching a Deployment in ruum" "${RUUM_RULE}  - { apiGroups: [apps], resources: [deployments], verbs: [patch] }"
  rbac_mutant cronjobs "the deployer creating a CronJob" "${RUUM_RULE}  - { apiGroups: [batch], resources: [cronjobs], verbs: [create] }"
  rbac_mutant secrets "the deployer reading a Secret" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [secrets], verbs: [get] }"
  rbac_mutant secretname "the deployer reading one Secret by name" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [secrets], resourceNames: [ruum-migrate-db], verbs: [get] }"
  rbac_mutant podlog "the deployer reading pod logs" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [pods/log], verbs: [get] }"
  rbac_mutant exec "the deployer exec into a pod" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [pods/exec], verbs: [create] }"
  rbac_mutant ephemeral "the deployer adding an ephemeral container" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [pods/ephemeralcontainers], verbs: [patch] }"
  rbac_mutant token "the deployer getting a ServiceAccount token" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [serviceaccounts/token], verbs: [create] }"
  rbac_mutant wildcard "a wildcard verb" "${RUUM_RULE}  - { apiGroups: [apps], resources: [deployments], verbs: [\"*\"] }"
  rbac_mutant helmrecords "the deployer reading every ConfigMap of ruum (Helm's release records)" "${RUUM_RULE}  - { apiGroups: [\"\"], resources: [configmaps], verbs: [list] }"
  rbac_mutant cmwrite "the deployer changing ruum-release" "s/resourceNames: \[ruum-release\], verbs: \[get\]/resourceNames: [ruum-release], verbs: [get, update]/"
  rbac_mutant requpdate "the deployer changing a release request (the controller's outcome)" "s/resources: \[configmaps\], verbs: \[create, get, list, watch\]/resources: [configmaps], verbs: [create, get, list, watch, update]/"
  rbac_mutant lease "the deployer holding the deploy lock" "s/resourceNames: \[ruum-deploy\], verbs: \[get\] }/resourceNames: [ruum-deploy], verbs: [get, update] }/"
  rbac_mutant multiline "a rule this check cannot read" "${RUUM_RULE}  - apiGroups: [batch]"
  cat "$TMP/all.yaml" >"$TMP/rbac-cr.yaml"
  printf -- '---\napiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata:\n  name: deployer-edit\n  namespace: ruum\nsubjects:\n  - kind: ServiceAccount\n    name: deployer\n    namespace: ruum\nroleRef:\n  apiGroup: rbac.authorization.k8s.io\n  kind: ClusterRole\n  name: edit\n' >>"$TMP/rbac-cr.yaml"
  expect 1 "rbac-check refuses a RoleBinding of the deployer to a ClusterRole" bash "$rc" static "$TMP/rbac-cr.yaml"
  cat "$TMP/all.yaml" >"$TMP/rbac-crb.yaml"
  printf -- '---\napiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRoleBinding\nmetadata:\n  name: deployer-view\nsubjects:\n  - kind: ServiceAccount\n    name: deployer\n    namespace: ruum\nroleRef:\n  apiGroup: rbac.authorization.k8s.io\n  kind: ClusterRole\n  name: view\n' >>"$TMP/rbac-crb.yaml"
  expect 1 "rbac-check refuses a ClusterRoleBinding of the deployer" bash "$rc" static "$TMP/rbac-crb.yaml"
  cat "$TMP/all.yaml" >"$TMP/rbac-grp.yaml"
  printf -- '---\napiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata:\n  name: all-sa\n  namespace: ruum\nsubjects:\n  - kind: Group\n    name: system:serviceaccounts:ruum\nroleRef:\n  apiGroup: rbac.authorization.k8s.io\n  kind: Role\n  name: deploy-controller\n' >>"$TMP/rbac-grp.yaml"
  expect 1 "rbac-check refuses a binding of every ServiceAccount of ruum (the deployer included) to the controller's Role" bash "$rc" static "$TMP/rbac-grp.yaml"
  cat "$TMP/all.yaml" >"$TMP/rbac-flow.yaml"
  printf -- '---\napiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata:\n  name: flow\n  namespace: edge\nsubjects:\n  - { kind: ServiceAccount, name: deployer, namespace: ruum }\nroleRef:\n  apiGroup: rbac.authorization.k8s.io\n  kind: Role\n  name: ruum-edge-cert-storage\n' >>"$TMP/rbac-flow.yaml"
  expect 1 "rbac-check refuses a subject it cannot read" bash "$rc" static "$TMP/rbac-flow.yaml"
  # The controller: its own namespace and ServiceAccount, by digest, restricted, the only
  # workload there with a token besides the edge.
  want "$TMP/controller.yaml" "the deploy controller runs from the platform's digest" "image: $PCI"
  want "$TMP/controller.yaml" "the deploy controller runs as its own ServiceAccount" "serviceAccountName: deploy-controller"
  [[ "$(awk 'BEGIN{RS="---"} /kind: Deployment\n/' "$TMP/controller.yaml" | grep -cE '^  namespace: ruum-deploy$')" == 1 ]] &&
    ok "the deploy controller runs in ruum-deploy" || bad "the deploy controller is not in ruum-deploy"
  want "$TMP/controller.yaml" "one controller at a time (Recreate)" "strategy: { type: Recreate }"
  # Review of O-34: the quota on the requests (change 1), the commit of the chart (change 4), a
  # stop that lets a running deploy finish (change 3).
  awk 'BEGIN{RS="---"} /kind: ResourceQuota\n/ && /namespace: ruum-deploy\n/' "$TMP/controller.yaml" | grep -qE '^    count/configmaps: "[0-9]+"$' &&
    ok "a ResourceQuota bounds the ConfigMaps in ruum-deploy (the deployer's requests)" || bad "no ResourceQuota on the ConfigMaps of ruum-deploy"
  want "$TMP/controller.yaml" "the controller's Deployment names its commit (deploy.sh compares the chart)" "ruum.space/commit: \"$PCC\""
  want "$TMP/controller.yaml" "the controller knows its commit (it prints it in each request)" "- { name: RUUM_CONTROLLER_COMMIT, value: \"$PCC\" }"
  grace="$(grep -oE 'terminationGracePeriodSeconds: [0-9]+' "$TMP/controller.yaml" | grep -oE '[0-9]+$')"
  [[ -n "$grace" && "$grace" -gt 3600 ]] && ok "a stop of the controller lets a running deploy finish (grace $grace s > 5 min checks + 55 min deploy)" ||
    bad "the controller's grace period ($grace) is shorter than one deploy"
  want "$TMP/controller.yaml" "the controller's file system is read-only" "readOnlyRootFilesystem: true"
  grep -qE 'kind: Cluster(Role|RoleBinding)' "$TMP/controller.yaml" && bad "the deploy controller gets cluster-wide rights" || ok "the deploy controller's rights are namespaced"
  [[ "$(grep -E '^  - kind: ' "$TMP/controller.yaml" | sort -u)" == "  - kind: ServiceAccount" &&
     "$(grep -A1 -E '^  - kind: ServiceAccount$' "$TMP/controller.yaml" | grep -E '^    name: ' | sort -u)" == "    name: deploy-controller" ]] &&
    ok "the controller's Roles are bound to the controller only" || bad "a controller Role is bound to another subject"
  awk 'BEGIN{RS="---"} /kind: Role\n/ && /name: deploy-controller\n/ && /namespace: ruum-deploy\n/' "$TMP/controller.yaml" | grep -qF 'verbs: [get, list, watch, update, delete]' &&
    ok "the controller reads the requests and writes their outcome" || bad "the controller cannot write the outcome of a request"
  # grep without -q reads the whole list: -q stops at the first match, and awk then fails on
  # SIGPIPE under pipefail when a namespace follows ruum-deploy (ruum-apps, card I-6).
  awk '/^  name: default-deny-ingress$/ {getline; print}' "$TMP/platform.yaml" | grep -x '  namespace: ruum-deploy' >/dev/null &&
    ok "ruum-deploy denies all ingress by default" || bad "ruum-deploy has no default deny"
  grep -A1 -x '  name: ruum-deploy' "$STG/k8s/manifests/namespaces.yaml" | tail -1 | grep -q labels &&
    grep -A3 -x '  name: ruum-deploy' "$STG/k8s/manifests/namespaces.yaml" | grep -qF 'pod-security.kubernetes.io/enforce: restricted' &&
    ok "ruum-deploy enforces Pod Security restricted" || bad "ruum-deploy is not restricted"
  # The ask limit is per process: each replica gets its share (review of O-25, change 4).
  want "$TMP/server.yaml" "each of two replicas gets half of the ask limit (20 / 2)" '{ name: RUUM_TLS_ASK_NEW_HOSTS_PER_HOUR, value: "10" }'
  expect 0 "render ruum-server with three replicas and an ask limit of 2" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set server.replicas=3 --set server.tlsAskNewHostsPerHour=2 --show-only templates/server.yaml
  has_line "$TMP/out" '{ name: RUUM_TLS_ASK_NEW_HOSTS_PER_HOUR, value: "1" }' && ok "the ask limit per replica is at least 1" || bad "the ask limit per replica fell below 1"
  # The Zitadel chart from its repository (network; skipped when it cannot be fetched).
  if helm template zitadel zitadel --repo https://charts.zitadel.com --version "$ZITADEL_CHART_VERSION" \
    --namespace auth -f "$ZV" >"$TMP/zitadel.yaml" 2>"$TMP/zitadel.err"; then
    n="$(grep -cE 'name: ZITADEL_DEFAULTINSTANCE_SMTPCONFIGURATION_SMTP_(USER|PASSWORD)$' "$TMP/zitadel.yaml")"
    [[ "$n" -ge 4 ]] && ok "the rendered Zitadel chart passes the SMTP user and password to the setup job and the deployment ($n)" ||
      bad "the rendered Zitadel chart has $n SMTP env entries (want the setup job and the deployment)"
    grep -A5 -E 'name: ZITADEL_DEFAULTINSTANCE_SMTPCONFIGURATION_SMTP_PASSWORD$' "$TMP/zitadel.yaml" | grep -q 'name: zitadel-smtp' &&
      ok "the rendered password comes from the Secret zitadel-smtp" || bad "the rendered password is not from zitadel-smtp"
    grep -qE 'Host: smtp\.tem\.scaleway\.com:587' "$TMP/zitadel.yaml" && grep -qE 'From: no-reply@notify\.staging\.ruum\.space' "$TMP/zitadel.yaml" &&
      ok "the rendered Zitadel config has the Scaleway host and the sender" || bad "the rendered Zitadel config lacks the Scaleway host or the sender"
    grep -qiE 'mailpit' "$TMP/zitadel.yaml" && bad "the rendered Zitadel chart names Mailpit" || ok "the rendered Zitadel chart does not name Mailpit"
  else
    echo "== Zitadel chart render: skipped (charts.zitadel.com not reachable: $(head -c 200 "$TMP/zitadel.err"))"
  fi
  # The app runtime on staging (card I-6): the gateway and the egress proxy by digest, only both
  # together, their settings, the apps site of the edge, the network policies of ruum-apps.
  echo "== the app runtime (card I-6): charts"
  g="ghcr.io/nemecec/ruum-gateway@sha256:$(printf '%064d' 3)"
  x="ghcr.io/nemecec/ruum-egress@sha256:$(printf '%064d' 4)"
  A=(--set "images.server=$d" --set "images.edge=$e" --set "images.gateway=$g" --set "images.egress=$x")
  # The driver is on by default (decision 0008-5, 2026-11-29): a render with the app runtime needs
  # the supervisor's image, as ops/deploy-chart.sh gives it.
  SUP="ghcr.io/nemecec/ruum-supervisor@sha256:$(printf '%064d' 5)"
  AD=("${A[@]}" --set "runtime.supervisorImage=$SUP")
  expect 1 "charts/ruum refuses the app runtime with the default driver but no supervisor image (fails closed)" helm template ruum "$STG/charts/ruum" "${A[@]}"
  expect 0 "helm lint charts/ruum with the app runtime" helm lint "$STG/charts/ruum" "${AD[@]}"
  expect 0 "render charts/ruum with the app runtime" helm template ruum "$STG/charts/ruum" "${AD[@]}"
  cp "$TMP/out" "$TMP/ruum-apps.yaml"
  doc_of() { # doc_of <file> <kind> <name>: the one document of that kind and name
    awk -v kind="kind: $2" -v name="  name: $3" 'function out() { if (index(doc, "\n" kind "\n") && index(doc, "\n" name "\n")) printf "%s", doc; doc = "\n" }
      BEGIN { doc = "\n" } /^---/ { out(); next } { doc = doc $0 "\n" } END { out() }' "$1"
  }
  # Decision 0008-5 (2026-11-29): the driver is on by default with the app runtime, and the server
  # gets only the projected token (S-89; driver off and no token: "the driver off" below).
  doc_of "$TMP/ruum-apps.yaml" Deployment ruum-server >"$TMP/srv-default.yaml"
  grep -qF '{ name: RUUM_RUNTIME_DRIVER, value: kubernetes }' "$TMP/srv-default.yaml" && grep -qF 'serviceAccountName: ruum-server' "$TMP/srv-default.yaml" &&
    grep -qF 'serviceAccountToken: { path: token, expirationSeconds: 3600 }' "$TMP/srv-default.yaml" && grep -qF 'automountServiceAccountToken: false' "$TMP/srv-default.yaml" &&
    grep -qF "{ name: RUUM_KUBE_SUPERVISOR_IMAGE, value: \"$SUP\" }" "$TMP/srv-default.yaml" &&
    ok "the Kubernetes driver is on by default with the app runtime, with the given supervisor and a projected token only (decision 0008-5)" || bad "the default chart with the app runtime does not run the Kubernetes driver with a projected token only"
  # S-93: with the driver off the server names the ServiceAccount default. Left out, Kubernetes
  # keeps the deprecated serviceAccount field of a release with the driver on (ruum-server).
  sa_is_default() { # sa_is_default <server Deployment>: one serviceAccountName, and it is default
    [[ "$(grep -cE '^ *serviceAccountName:' "$1")" == 1 ]] && grep -qxE ' *serviceAccountName: default' "$1"
  }
  doc_of "$TMP/ruum.yaml" Deployment ruum-server >"$TMP/srv-noapps.yaml"
  sa_is_default "$TMP/srv-noapps.yaml" && ! grep -qE 'RUUM_RUNTIME_DRIVER|serviceAccountToken' "$TMP/srv-noapps.yaml" &&
    ok "without the app runtime the server runs as the ServiceAccount default, without the driver or a token (S-93)" || bad "without the app runtime the server does not name the ServiceAccount default, or has the driver (S-93)"
  # The Kubernetes runtime driver (I6-1) when turned on: with the app runtime only, its account and
  # token, and the sandbox supervisor (I6-20, S-89): its pinned image and its launch channel (TLS
  # with a pinned certificate by default, backlog I620-2; plain HTTP only over encrypted node
  # traffic).
  KD=(--set runtime.kubernetes=true --set "runtime.supervisorImage=ghcr.io/nemecec/ruum-supervisor@sha256:$(printf '%064d' 5)")
  expect 1 "charts/ruum refuses the driver without the supervisor's image (S-89)" helm template ruum "$STG/charts/ruum" "${A[@]}" --set runtime.kubernetes=true
  expect 1 "charts/ruum refuses a supervisor image by tag" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.supervisorImage=ghcr.io/nemecec/ruum-supervisor:latest
  expect 1 "charts/ruum refuses plain HTTP on the launch channel without encrypted node traffic (decision 0006 I point 4)" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.supervisorNetwork=encrypted
  expect 1 "charts/ruum refuses an unknown launch channel setting (I620-2)" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.supervisorNetwork=plain
  expect 0 "render charts/ruum with plain HTTP over encrypted node traffic" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.supervisorNetwork=encrypted --set runtime.nodeNetworkEncrypted=true
  grep -qF '{ name: RUUM_KUBE_SUPERVISOR_NETWORK, value: "encrypted" }' "$TMP/out" && ok "supervisorNetwork encrypted reaches the server" || bad "supervisorNetwork encrypted is not RUUM_KUBE_SUPERVISOR_NETWORK"
  expect 0 "render charts/ruum with the app runtime and the driver on" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}"
  doc_of "$TMP/out" Service ruum-supervisor | grep -qF 'port: 8091' && ok "the supervisor listener has its Service (8091)" || bad "no Service ruum-supervisor"
  doc_of "$TMP/out" Deployment ruum-server >"$TMP/srv-apps.yaml"
  grep -qF 'serviceAccountName: ruum-server' "$TMP/srv-apps.yaml" && grep -qF '{ name: RUUM_RUNTIME_DRIVER, value: kubernetes }' "$TMP/srv-apps.yaml" &&
    grep -qF 'serviceAccountToken: { path: token, expirationSeconds: 3600 }' "$TMP/srv-apps.yaml" && grep -qF 'automountServiceAccountToken: false' "$TMP/srv-apps.yaml" &&
    ok "with the app runtime the server runs the Kubernetes driver with a projected token only" || bad "the server has no Kubernetes driver, or its token is not the projected one"
  grep -qF '{ name: RUUM_KUBE_SUPERVISOR_NETWORK, value: "tls" }' "$TMP/srv-apps.yaml" && grep -qF '{ name: RUUM_KUBE_SUPERVISOR_LISTEN, value: "0.0.0.0:8091" }' "$TMP/srv-apps.yaml" &&
    grep -qF 'secretName: ruum-runtime-record-key' "$TMP/srv-apps.yaml" && grep -qF '{ name: RUUM_KUBE_RECORD_KEY_FILE, value: /var/run/secrets/ruum-runtime/record-key }' "$TMP/srv-apps.yaml" &&
    ok "the driver gets the record key, the supervisor listener and TLS on the launch channel by default (S-89, I620-2)" || bad "the driver lacks the supervisor settings"
  # The runtime class's overhead the driver checks pods against is the manifest's (review of
  # I6-20, required change 1): a drift would fail every sandbox start.
  rc_cpu="$(awk '/podFixed:/ { f = 1; next } f && /cpu:/ { print $2; exit }' "$STG/k8s/manifests/runtimeclass.yaml")"
  rc_mem="$(awk '/podFixed:/ { f = 1; next } f && /memory:/ { print $2; exit }' "$STG/k8s/manifests/runtimeclass.yaml")"
  [[ -n "$rc_cpu" && -n "$rc_mem" ]] && grep -qF "{ name: RUUM_KUBE_RUNTIME_CLASS_OVERHEAD, value: \"cpu=$rc_cpu,memory=$rc_mem\" }" "$TMP/srv-apps.yaml" &&
    ok "the driver knows the runtime class overhead of runtimeclass.yaml" || bad "RUUM_KUBE_RUNTIME_CLASS_OVERHEAD differs from runtimeclass.yaml's overhead.podFixed"
  # Decision 0008-5: the registry is the cluster registry's mirror name by default; empty, none.
  grep -qF '{ name: RUUM_REGISTRY, value: "registry.ruum.internal:5000" }' "$TMP/srv-apps.yaml" && ok "the registry is registry.ruum.internal:5000 by default (the nodes' containerd mirror)" || bad "the default registry is not registry.ruum.internal:5000"
  expect 0 "render charts/ruum with no registry and no builder" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.builder=false --set runtime.registry=
  grep -qF 'name: RUUM_REGISTRY' "$TMP/out" && bad "a registry is set although none is given" || ok "no registry when runtime.registry is empty (app images fail closed)"
  grep -qF 'RUUM_RUNTIME_DRIVER' "$TMP/ruum.yaml" && bad "the Kubernetes driver renders without the app runtime" || ok "without the app runtime no Kubernetes driver"
  grep -qF 'RUUM_BUILDER' "$TMP/ruum.yaml" && bad "the builder renders without the app runtime" || ok "without the app runtime no builder"
  expect 0 "the server env with the app runtime is what the server reads" bash "$HERE/server-env.sh" "$TMP/ruum-apps.yaml"
  # The KEK of the tenant keys (staging 2026-12-02): the server refuses Postgres without one, so
  # every render mounts the Secret ruum-local-kek read-only and points RUUM_LOCAL_KEK_FILE at the
  # mounted file; the key is never an env value and only the server pods hold it.
  echo "== the key-encryption key of the tenant keys"
  for r in ruum ruum-apps; do
    doc_of "$TMP/$r.yaml" Deployment ruum-server >"$TMP/srv-kek.yaml"
    kf="$(sed -n 's/^ *- { name: RUUM_LOCAL_KEK_FILE, value: \([^ ]*\) }$/\1/p' "$TMP/srv-kek.yaml")"
    km="$(sed -n 's/^ *- { name: local-kek, mountPath: \([^ ,]*\), readOnly: true }$/\1/p' "$TMP/srv-kek.yaml")"
    kp="$(sed -n 's/^ *secret: { secretName: ruum-local-kek, items: \[{ key: kek, path: \([a-z]*\) }\], defaultMode: 0440 }$/\1/p' "$TMP/srv-kek.yaml")"
    if [[ -n "$kf" && -n "$km" && -n "$kp" && "$kf" == "$km/$kp" ]]; then
      ok "$r: RUUM_LOCAL_KEK_FILE ($kf) is the file of the Secret ruum-local-kek, mounted read-only (0440)"
    else
      bad "$r: RUUM_LOCAL_KEK_FILE '$kf' is not the mounted file of ruum-local-kek ('$km' / '$kp')"
    fi
    grep -F 'ruum-local-kek' "$TMP/srv-kek.yaml" | grep -q optional && bad "$r: the KEK Secret is optional" || ok "$r: the server does not start without the KEK Secret"
    [[ "$(grep -c 'ruum-local-kek' "$TMP/$r.yaml")" == "$(grep -c 'ruum-local-kek' "$TMP/srv-kek.yaml")" ]] &&
      ok "$r: only the ruum-server Deployment mounts the KEK" || bad "$r: another workload names ruum-local-kek"
  done
  expect 0 "the server env (with RUUM_LOCAL_KEK_FILE required) is what the default chart sets" bash "$HERE/server-env.sh" "$TMP/ruum.yaml"
  sed '/name: RUUM_LOCAL_KEK_FILE,/d' "$TMP/ruum.yaml" >"$TMP/ruum-nokek.yaml"
  expect 1 "server-env.sh refuses a chart without RUUM_LOCAL_KEK_FILE" bash "$HERE/server-env.sh" "$TMP/ruum-nokek.yaml"
  grep -qx 'RUUM_LOCAL_KEK_FILE required' "$ROOT/crates/ruum-server/env-names.txt" && ok "env-names.txt marks RUUM_LOCAL_KEK_FILE required" || bad "env-names.txt does not mark RUUM_LOCAL_KEK_FILE required"
  expect 0 "render charts/ruum with a registry" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.registry=registry.ruum-apps.svc:5000
  grep -qF '{ name: RUUM_REGISTRY, value: "registry.ruum-apps.svc:5000" }' "$TMP/out" && ok "the registry reaches the server" || bad "runtime.registry is not RUUM_REGISTRY"
  expect 1 "charts/ruum refuses a registry that is not host:port" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set 'runtime.registry=http://x/y'
  # The node22 builder (card I6-13): only with the driver and a registry, its own port and
  # Service, the push password as a file.
  expect 1 "charts/ruum refuses the builder without the driver (I6-13)" helm template ruum "$STG/charts/ruum" "${AD[@]}" --set runtime.kubernetes=false --set runtime.builder=true --set runtime.registry=registry.ruum.internal:5000
  expect 1 "charts/ruum refuses the builder without a registry (I6-13)" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.builder=true --set runtime.registry=
  expect 1 "charts/ruum refuses a push URL with a path (P-84)" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.builder=true --set runtime.registry=registry.ruum.internal:5000 --set runtime.registryPushUrl=http://r:5000/x
  expect 0 "render charts/ruum with the builder on (I6-13)" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.builder=true --set runtime.registry=registry.ruum.internal:5000
  cp "$TMP/out" "$TMP/ruum-builder.yaml"
  grep -qF '{ name: RUUM_BUILD_CHANNEL_SERVICE, value: "$(POD_IP):8092" }' "$TMP/ruum-builder.yaml" && grep -qF 'fieldPath: status.podIP' "$TMP/ruum-builder.yaml" &&
    ok "a build pod reaches the server replica that started it (its pod address, port 8092)" || bad "the build channel address is not the server pod's own"
  doc_of "$TMP/ruum-builder.yaml" Deployment ruum-server >"$TMP/srv-builder.yaml"
  grep -qF '{ name: RUUM_BUILDER, value: kubernetes }' "$TMP/srv-builder.yaml" && grep -qF 'secretName: ruum-registry-push' "$TMP/srv-builder.yaml" &&
    grep -qF '{ name: RUUM_BUILD_CHANNEL_LISTEN, value: "0.0.0.0:8092" }' "$TMP/srv-builder.yaml" &&
    ok "with the builder the server gets RUUM_BUILDER, the channel and the push password file" || bad "the builder settings do not reach the server"
  # Card REG-CAP: the sweep of app images: its own user and password file (an optional Secret:
  # without it the server keeps node22 off instead of failing to start).
  grep -qF '{ name: RUUM_BUILD_SWEEP_USER, value: ruum-sweep }' "$TMP/srv-builder.yaml" &&
    grep -qF '{ name: RUUM_BUILD_SWEEP_PASSWORD_FILE, value: /var/run/secrets/ruum-registry-sweep/sweep-password }' "$TMP/srv-builder.yaml" &&
    grep -qF '{ name: registry-sweep, mountPath: /var/run/secrets/ruum-registry-sweep, readOnly: true }' "$TMP/srv-builder.yaml" &&
    grep -qF 'secret: { secretName: ruum-registry-sweep, items: [{ key: sweep-password, path: sweep-password }], defaultMode: 0440, optional: true }' "$TMP/srv-builder.yaml" &&
    ok "with the builder the server gets the sweep user and its password file (REG-CAP)" || bad "the sweep settings of app images do not reach the server (REG-CAP)"
  # Only the server holds the sweep password: no other workload mounts it.
  [[ "$(grep -c 'ruum-registry-sweep' "$TMP/ruum-builder.yaml")" == "$(grep -c 'ruum-registry-sweep' "$TMP/srv-builder.yaml")" ]] &&
    ok "only the server mounts the sweep password (REG-CAP)" || bad "another workload of charts/ruum names ruum-registry-sweep (REG-CAP)"
  # The build pod's CPU and memory (requests = limits) fit staging's nodes (2026-12-01: a 1000m
  # build never fit a cx23 node); out of the server's bounds the chart refuses them.
  grep -qF '{ name: RUUM_BUILD_CPU_MILLIS, value: "500" }' "$TMP/srv-builder.yaml" && grep -qF '{ name: RUUM_BUILD_MEMORY_MIB, value: "768" }' "$TMP/srv-builder.yaml" &&
    ok "the build pod's CPU and memory reach the server (500m, 768 MiB)" || bad "RUUM_BUILD_CPU_MILLIS or RUUM_BUILD_MEMORY_MIB do not reach the server"
  expect 0 "render charts/ruum with a larger build pod" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.buildCpuMillis=1500 --set runtime.buildMemoryMib=2048
  # Through a file: grep -q stops reading early, and the SIGPIPE of doc_of fails the pipe under
  # pipefail once the Deployment is larger than the pipe buffer.
  doc_of "$TMP/out" Deployment ruum-server >"$TMP/srv-large-build.yaml"
  grep -qF '{ name: RUUM_BUILD_CPU_MILLIS, value: "1500" }' "$TMP/srv-large-build.yaml" && ok "runtime.buildCpuMillis sets RUUM_BUILD_CPU_MILLIS" || bad "runtime.buildCpuMillis does not reach the server"
  expect 1 "charts/ruum refuses a build pod under 100m" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.buildCpuMillis=50
  expect 1 "charts/ruum refuses a build pod over 16000m" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.buildCpuMillis=16001
  expect 1 "charts/ruum refuses a build pod under 256 MiB" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.buildMemoryMib=128
  expect 1 "charts/ruum refuses a build pod over 64 GiB" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.buildMemoryMib=65537
  # Decision 0008-5: the builder is on by default with the driver; runtime.builder=false turns it off.
  grep -qF '{ name: RUUM_BUILDER, value: kubernetes }' "$TMP/srv-apps.yaml" && ok "the builder is on by default with the driver (decision 0008-5)" || bad "the builder is not on by default"
  expect 0 "render charts/ruum with the builder off" helm template ruum "$STG/charts/ruum" "${A[@]}" "${KD[@]}" --set runtime.builder=false
  doc_of "$TMP/out" Deployment ruum-server >"$TMP/srv-no-builder.yaml"
  grep -qE 'RUUM_BUILDER|ruum-registry-push|ruum-registry-sweep|RUUM_BUILD_CHANNEL' "$TMP/srv-no-builder.yaml" && bad "runtime.builder=false still renders the builder" || ok "runtime.builder=false renders no builder, channel or push password (going back)"
  expect 0 "the server env with the builder is what the server reads" bash "$HERE/server-env.sh" "$TMP/ruum-builder.yaml"
  expect 1 "charts/ruum refuses the driver off with the default builder on (going back turns off both)" helm template ruum "$STG/charts/ruum" "${A[@]}" --set runtime.kubernetes=false
  expect 0 "render charts/ruum with the driver off" helm template ruum "$STG/charts/ruum" "${A[@]}" --set runtime.kubernetes=false --set runtime.builder=false
  grep -qF 'RUUM_RUNTIME_DRIVER' "$TMP/out" && bad "runtime.kubernetes=false still renders the driver" || ok "runtime.kubernetes=false keeps the in-memory driver"
  doc_of "$TMP/out" Deployment ruum-server >"$TMP/srv-off.yaml"
  # S-89: with the driver off the server gets no token of ruum/ruum-server (going back).
  ! grep -qE 'RUUM_RUNTIME_DRIVER|serviceAccountToken' "$TMP/srv-off.yaml" && grep -qF 'automountServiceAccountToken: false' "$TMP/srv-off.yaml" &&
    ok "runtime.kubernetes=false gives the server no ServiceAccount token (S-89)" || bad "runtime.kubernetes=false still gives the server a token (S-89)"
  sa_is_default "$TMP/srv-off.yaml" && ok "runtime.kubernetes=false names the ServiceAccount default (S-93)" || bad "runtime.kubernetes=false does not name the ServiceAccount default (S-93)"
  [[ "$(grep -cE '^ *serviceAccountName:' "$TMP/srv-apps.yaml")" == 1 ]] && ok "with the driver on the server names one ServiceAccount (ruum-server)" || bad "the server Deployment names more than one ServiceAccount with the driver on"
  doc_of "$TMP/ruum-apps.yaml" Deployment ruum-gateway >"$TMP/gw.yaml"
  doc_of "$TMP/ruum-apps.yaml" Deployment ruum-egress >"$TMP/eg.yaml"
  [[ -s "$TMP/gw.yaml" && -s "$TMP/eg.yaml" ]] && ok "the gateway and the egress proxy are Deployments in ruum" || bad "no ruum-gateway or ruum-egress Deployment"
  grep -qF "image: $g" "$TMP/gw.yaml" && grep -qF "image: $x" "$TMP/eg.yaml" && ok "each runs its own image by digest" || bad "the gateway or egress image is not the digest given"
  for n in ruum-gateway ruum-egress; do
    grep -qF "name: $n" "$TMP/ruum.yaml" && bad "$n renders without its images" || true
  done
  grep -qF '*.*.apps.staging.ruumapps.net' "$TMP/ruum.yaml" && bad "the apps site renders without the app runtime" || ok "without the gateway and egress images: no gateway, no egress, no apps site (a commit before I-6)"
  expect 1 "charts/ruum refuses the gateway without the egress proxy" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set "images.gateway=$g"
  expect 1 "charts/ruum refuses the egress proxy without the gateway" helm template ruum "$STG/charts/ruum" --set "images.server=$d" --set "images.edge=$e" --set "images.egress=$x"
  expect 1 "charts/ruum refuses the gateway by tag" helm template ruum "$STG/charts/ruum" --set "runtime.supervisorImage=$SUP" --set "images.server=$d" --set "images.edge=$e" --set "images.gateway=ghcr.io/nemecec/ruum-gateway:main" --set "images.egress=$x"
  expect 1 "charts/ruum refuses the egress image as the gateway" helm template ruum "$STG/charts/ruum" --set "runtime.supervisorImage=$SUP" --set "images.server=$d" --set "images.edge=$e" --set "images.gateway=$x" --set "images.egress=$x"
  expect 1 "charts/ruum refuses a server image as the egress proxy" helm template ruum "$STG/charts/ruum" --set "runtime.supervisorImage=$SUP" --set "images.server=$d" --set "images.edge=$e" --set "images.gateway=$g" --set "images.egress=$d"
  expect 1 "charts/ruum refuses one gateway replica (design 12.7)" helm template ruum "$STG/charts/ruum" "${AD[@]}" --set gateway.replicas=1
  # Stopping: the pause of each Deployment comes before SIGTERM, and what is left of the grace time
  # is longer than the process takes (the sum of the constants in its source).
  secs() { grep -oE "\b$2: [A-Za-z:]*Duration( = [A-Za-z:]*Duration)?::from_secs\([0-9]+" "$ROOT/$1" | grep -oE '[0-9]+$' | head -1; }
  stops_in_time() { # name, manifest, seconds that the process takes
    local pause grace
    pause="$(awk '/preStop:/ {on=1} on && /sleep: \{ seconds: [0-9]+ \}/ {gsub(/[^0-9]/, ""); print; exit}' "$2")"
    grace="$(awk '/terminationGracePeriodSeconds:/ {print $2; exit}' "$2")"
    [[ "$pause" =~ ^[1-9][0-9]*$ && "$grace" =~ ^[0-9]+$ && "$3" -gt 0 && $((pause + $3)) -lt "$grace" ]] &&
      ok "$1 stops in time: a pause of $pause s and at most $3 s, within $grace s" ||
      bad "$1 may be killed while it stops: pause '${pause:-none}', '$3' s to stop, grace time '${grace:-none}'"
  }
  gl=crates/ruum-gateway/src/lib.rs
  # The gateway: one second more for the cut (CUT_LIMIT, 0.5 s).
  stops_in_time ruum-gateway "$TMP/gw.yaml" "$(($(secs $gl drain) + $(secs $gl last_writes) + 1))"
  # The server: the drain of the chart (RUUM_SHUTDOWN_GRACE_SECONDS), the last meters, the last logs.
  drain="$(grep -oE 'RUUM_SHUTDOWN_GRACE_SECONDS, value: "[0-9]+"' "$TMP/server.yaml" | grep -oE '[0-9]+')"
  stops_in_time ruum-server "$TMP/server.yaml" "$((drain + $(secs crates/ruum-core/src/usage/service.rs STOP_LIMIT) + $(secs crates/ruum-server/src/telemetry.rs LAST_LOGS)))"
  stops_in_time ruum-egress "$TMP/eg.yaml" "$(($(secs crates/ruum-egress/src/proxy.rs TUNNEL_DRAIN) + $(secs crates/ruum-egress/src/proxy.rs CLOSE_LIMIT) + $(secs crates/ruum-egress/src/lib.rs COLLECT_LIMIT)))"
  # Settings: every RUUM_* name of the gateway is one the gateway reads, and the required ones
  # are set (crates/ruum-gateway/src/main.rs); the same for the egress proxy (config.rs).
  grep -ohE '"(RUUM_[A-Z0-9_]+)"' "$ROOT/crates/ruum-gateway/src/main.rs" | tr -d '"' | sort -u >"$TMP/gw-reads"
  grep -oE 'name: RUUM_[A-Z0-9_]+' "$TMP/gw.yaml" | cut -d' ' -f2 | sort -u >"$TMP/gw-sets"
  extra="$(comm -13 "$TMP/gw-reads" "$TMP/gw-sets" | tr '\n' ' ')"
  [[ -z "$extra" ]] && ok "the gateway Deployment sets only settings the gateway reads ($(wc -l <"$TMP/gw-sets" | tr -d ' '))" || bad "the gateway Deployment sets $extra, which the gateway does not read"
  for n in RUUM_GATEWAY_BIND RUUM_GATEWAY_ISSUER RUUM_GATEWAY_INTERNAL_URL RUUM_GATEWAY_DATABASE_URL RUUM_GATEWAY_TOKEN_KEY_FILE RUUM_APPS_DOMAIN; do
    grep -qx "$n" "$TMP/gw-sets" || bad "the gateway Deployment does not set $n"
  done
  { grep -ohE '"(RUUM_EGRESS_[A-Z0-9_]+|EGRESS_DENY)"' "$ROOT/crates/ruum-egress/src/"*.rs | tr -d '"'; } | sort -u >"$TMP/eg-reads"
  grep -oE 'name: (RUUM_EGRESS_[A-Z0-9_]+|EGRESS_DENY)' "$TMP/eg.yaml" | cut -d' ' -f2 | sort -u >"$TMP/eg-sets"
  extra="$(comm -13 "$TMP/eg-reads" "$TMP/eg-sets" | tr '\n' ' ')"
  [[ -z "$extra" ]] && ok "the egress Deployment sets only settings the proxy reads ($(wc -l <"$TMP/eg-sets" | tr -d ' '))" || bad "the egress Deployment sets $extra, which the proxy does not read"
  grep -qF 'RUUM_EGRESS_DEV' "$TMP/eg.yaml" && bad "the egress proxy runs in dev mode (an empty EGRESS_DENY passes)" || ok "the egress proxy is not in dev mode"
  grep -qF 'configMapKeyRef: { name: ruum-egress-deny, key: deny }' "$TMP/eg.yaml" && ok "EGRESS_DENY comes from ruum/ruum-egress-deny (k8s/apply.sh)" || bad "EGRESS_DENY is not from ruum-egress-deny"
  # The control port (card EGRESS-1): TLS with a client certificate, each side with its own key
  # only; with egress.control false both sides go together and the listener is a Unix socket.
  doc_of "$TMP/ruum-apps.yaml" Deployment ruum-server >"$TMP/srv-egc.yaml"
  grep -qF 'RUUM_EGRESS_CONTROL, value: "tls://0.0.0.0:3129"' "$TMP/eg.yaml" && grep -qF 'RUUM_EGRESS_CONTROL_CLIENT_CA_FILE, value: /control/ca.pem' "$TMP/eg.yaml" &&
    grep -qF 'secretName: ruum-egress-control, items: [{ key: proxy.pem, path: proxy.pem }, { key: ca.pem, path: ca.pem }]' "$TMP/eg.yaml" && ! grep -q 'client.pem\|ruum-egress-client' "$TMP/eg.yaml" &&
    ok "the egress control listener is TLS and asks for a certificate of its authority; the proxy does not hold the server's key" || bad "the egress control listener is not TLS with a client authority"
  grep -qF 'RUUM_KUBE_EGRESS_CONTROL, value: "ruum-egress-control.ruum.svc.cluster.local:3129"' "$TMP/srv-egc.yaml" && ! grep -q 'proxy.pem\|secretName: ruum-egress-control' "$TMP/srv-egc.yaml" &&
    [[ "$(grep -c 'name: RUUM_KUBE_EGRESS_CONTROL' "$TMP/srv-egc.yaml")" == 4 ]] &&
    ok "ruum-server registers at the proxies' control port with its own certificate" || bad "ruum-server's egress control settings are not complete"
  grep -qF 'egressControl: "on"' "$TMP/ruum-apps.yaml" && ok "ruum-release says that the internet of apps is on (ops/egress-check.sh)" || bad "ruum-release does not record egress.control"
  doc_of "$TMP/ruum-apps.yaml" Service ruum-egress-control >"$TMP/svc-egc.yaml"
  grep -qF 'clusterIP: None' "$TMP/svc-egc.yaml" && grep -qF 'publishNotReadyAddresses: true' "$TMP/svc-egc.yaml" &&
    ok "ruum-egress-control names every proxy pod, also a new one" || bad "ruum-egress-control is not headless with the pods that are not ready"
  expect 0 "render charts/ruum with egress.control false" helm template ruum "$STG/charts/ruum" "${AD[@]}" --set egress.control=false
  grep -qF 'egressControl: "off"' "$TMP/out" && ! grep -qE 'RUUM_KUBE_EGRESS_CONTROL|ruum-egress-control|ruum-egress-client|tls://' "$TMP/out" && grep -qF 'value: "unix:/run/ruum-egress/control.sock"' "$TMP/out" &&
    ok "egress.control false turns the internet of apps and builds off on both sides" || bad "egress.control false leaves a part of the control port"
  # A rollback to a server from before the card renders with this chart (integration of run 44).
  expect 0 "render charts/ruum for a server from before the TLS control port" helm template ruum "$STG/charts/ruum" "${AD[@]}" --set server.egressControlTls=false
  grep -qF 'egressControl: "off"' "$TMP/out" && ! grep -qE 'RUUM_KUBE_EGRESS_CONTROL|ruum-egress-control|ruum-egress-client|tls://' "$TMP/out" && grep -qF 'value: "unix:/run/ruum-egress/control.sock"' "$TMP/out" &&
    ok "a server from before card EGRESS-1 gets no setting that it refuses" || bad "a rollback past card EGRESS-1 gives the old server the settings of the TLS control port"
  # The apps domain: the server and the gateway agree; the apps site goes to the gateway only.
  sd="$(doc_of "$TMP/ruum-apps.yaml" Deployment ruum-server | grep -oE 'name: RUUM_APPS_DOMAIN, value: "[^"]*"' | head -1)"
  gd="$(grep -oE 'name: RUUM_APPS_DOMAIN, value: "[^"]*"' "$TMP/gw.yaml" | head -1)"
  [[ -n "$sd" && "$sd" == "$gd" && "$sd" == *'"apps.staging.ruumapps.net"' ]] && ok "ruum-server and the gateway have the same apps domain (apps.staging.ruumapps.net)" || bad "the apps domains differ: server '$sd', gateway '$gd'"
  # Secrets: the user-token key and the egress token are files, never environment values; no
  # service account token; restricted.
  grep -qF '{ name: RUUM_GATEWAY_TOKEN_KEY_FILE, value: /keys/token-key }' "$TMP/gw.yaml" && grep -qF 'key: token-key, path: token-key' "$TMP/gw.yaml" &&
    ok "the user-token key is a mounted file" || bad "the user-token key is not a mounted file"
  grep -E 'secretKeyRef: \{ name: ruum-gateway, key: token-key' "$TMP/gw.yaml" && bad "the user-token key is an environment value" || ok "the user-token key is never an environment value"
  grep -qF 'RUUM_EGRESS_CONTROL_TOKEN_FILE, value: /secrets/control-token' "$TMP/eg.yaml" && ok "the egress control token is a mounted file" || bad "the egress control token is not a file"
  for f in "$TMP/gw.yaml" "$TMP/eg.yaml"; do
    grep -qF 'automountServiceAccountToken: false' "$f" && grep -qF 'readOnlyRootFilesystem: true' "$f" && grep -qF 'drop: [ALL]' "$f" &&
      grep -qF 'allowPrivilegeEscalation: false' "$f" || bad "$(basename "$f"): not restricted, or it mounts a service account token"
  done
  ok "the gateway and the egress proxy run restricted, without a service account token"
  # Decision 0008-4 (Kimi run 14, I-6 finding 1): the gateway holds no object store key; the
  # server writes the static files into a bucket of their own and signs short-lived links.
  grep -qE 'S3|ruum-gateway-s3|/s3' "$TMP/gw.yaml" && bad "the gateway gets an object store setting or key (decision 0008-4: none)" || ok "the gateway holds no object store key (decision 0008-4)"
  sb="$(doc_of "$TMP/ruum-apps.yaml" Deployment ruum-server | grep -oE 'name: RUUM_(STATIC_)?S3_BUCKET, value: [a-z0-9-]+' | sort | tr '\n' ' ')"
  [[ "$sb" == "name: RUUM_S3_BUCKET, value: ruum-staging-blobs-768usm name: RUUM_STATIC_S3_BUCKET, value: ruum-staging-static-768usm " ]] &&
    ok "ruum-server keeps static files in their own bucket (ruum-staging-static-768usm)" || bad "the static bucket of ruum-server is missing or is the blob bucket: '$sb'"
  grep -qE 'resource "minio_s3_bucket" "static"' "$STG/tofu/cluster/main.tf" && grep -qF 'default     = "ruum-staging-static-768usm"' "$STG/tofu/cluster/variables.tf" &&
    ok "tofu/cluster makes the static bucket" || bad "tofu/cluster does not make the static bucket"
  doc_of "$TMP/ruum-apps.yaml" ConfigMap ruum-release | grep -E "^  gateway: \"$g\"$" >/dev/null && ok "ruum-release records the gateway image" || bad "ruum-release does not record the gateway image"
  # The apps site of the edge.
  awk '/^  Caddyfile: \|/ {on=1; next} on && /^[^ ]/ {on=0} on && /^---/ {on=0} on {sub(/^    /, ""); print}' "$TMP/ruum-apps.yaml" >"$TMP/Caddyfile-apps"
  awk '/^\*\.\*\.apps\.staging\.ruumapps\.net \{$/ {on=1} on {print} on && /^\}$/ {exit}' "$TMP/Caddyfile-apps" >"$TMP/apps-site"
  grep -qF 'reverse_proxy ruum-gateway.ruum.svc.cluster.local:8494' "$TMP/apps-site" && grep -qF 'on_demand' "$TMP/apps-site" &&
    ok "the edge sends *.*.apps.staging.ruumapps.net to the gateway, with on-demand TLS" || bad "the apps site of the edge is missing or does not go to the gateway"
  grep -q 'Strict-Transport-Security\|platform_headers' "$TMP/apps-site" && bad "the edge adds HSTS on the apps site (the gateway sets it per app host, without includeSubDomains)" || ok "the edge adds no HSTS on the apps site (the gateway sets it per app host)"
  # Card U-4b (backlog T-238): the public site also routes /.ruum-report/* to the gateway, and
  # serves /report and /r with Referrer-Policy: no-referrer and frame-ancestors 'none'.
  awk '/^staging\.ruum\.space \{$/ {on=1} on {print} on && /^\}$/ {exit}' "$TMP/Caddyfile-apps" >"$TMP/public-site"
  grep -qF '@report path /.ruum-report/*' "$TMP/public-site" &&
    grep -qF 'reverse_proxy ruum-gateway.ruum.svc.cluster.local:8494' "$TMP/public-site" &&
    grep -qF '@report_pages path /report /report/* /r' "$TMP/public-site" &&
    grep -qF 'Referrer-Policy no-referrer' "$TMP/public-site" &&
    grep -qF 'Content-Security-Policy "frame-ancestors '\''none'\''"' "$TMP/public-site" &&
    ok "the public site routes /.ruum-report/* to the gateway and hardens /report and /r (T-238, P-201)" ||
    bad "the public site is missing the /.ruum-report/* route or /report /r security headers"
  [[ "$(grep -c 'ruum-gateway' "$TMP/Caddyfile-apps")" == 2 ]] && ok "only the apps site and /.ruum-report/* on the public site reach the gateway" || bad "an unexpected site of the edge reaches the gateway"
  # The network policies of the app runtime (charts/platform).
  echo "== the app runtime (card I-6): network policies"
  P="$TMP/platform.yaml"
  doc_of "$P" NetworkPolicy sandboxes-only-to-egress >"$TMP/np-sb-out.yaml"
  grep -qF 'namespace: ruum-apps' "$TMP/np-sb-out.yaml" && grep -qF 'policyTypes: [Egress]' "$TMP/np-sb-out.yaml" && grep -qF 'podSelector: {}' "$TMP/np-sb-out.yaml" &&
    [[ "$(grep -c 'port:' "$TMP/np-sb-out.yaml")" == 2 ]] && grep -qF '{ protocol: TCP, port: 3128 }' "$TMP/np-sb-out.yaml" &&
    grep -qF 'matchLabels: { app: ruum-egress }' "$TMP/np-sb-out.yaml" && ! grep -q 'ipBlock\|kube-dns' "$TMP/np-sb-out.yaml" &&
    grep -qF '{ protocol: TCP, port: 8091 }' "$TMP/np-sb-out.yaml" && grep -qF 'matchLabels: { app: ruum-server }' "$TMP/np-sb-out.yaml" &&
    ok "sandboxes reach only the egress proxy on 3128 and the supervisor listener on 8091 (no DNS, no address block; S-89)" || bad "the sandboxes' egress policy allows more than the egress proxy and the supervisor listener"
  doc_of "$P" NetworkPolicy supervisor-from-sandboxes >"$TMP/np-sup.yaml"
  grep -qF 'kubernetes.io/metadata.name: ruum-apps' "$TMP/np-sup.yaml" && [[ "$(grep -c 'port:' "$TMP/np-sup.yaml")" == 1 ]] && grep -qF '{ protocol: TCP, port: 8091 }' "$TMP/np-sup.yaml" &&
    ok "only ruum-apps reaches the supervisor listener, on 8091 only (S-89)" || bad "the supervisor listener's ingress is not ruum-apps on 8091"
  doc_of "$P" NetworkPolicy default-deny-ingress | grep . >/dev/null || bad "no default deny"
  awk '/^  name: default-deny-ingress$/ {getline; print}' "$P" | grep -xF '  namespace: ruum-apps' >/dev/null && ok "ruum-apps denies all ingress by default" || bad "ruum-apps has no default deny ingress"
  doc_of "$P" NetworkPolicy sandboxes-from-gateway >"$TMP/np-sb-in.yaml"
  grep -qF 'matchLabels: { app: ruum-gateway }' "$TMP/np-sb-in.yaml" && [[ "$(grep -c 'podSelector:' "$TMP/np-sb-in.yaml")" == 2 ]] &&
    ok "only the gateway reaches the sandboxes" || bad "the sandboxes' ingress allows more than the gateway"
  doc_of "$P" NetworkPolicy gateway-from-edge >"$TMP/np-gw-in.yaml"
  grep -qF 'matchLabels: { app: ruum-edge }' "$TMP/np-gw-in.yaml" && grep -qF '{ protocol: TCP, port: 8494 }' "$TMP/np-gw-in.yaml" && [[ "$(grep -c 'from:' "$TMP/np-gw-in.yaml")" == 1 ]] &&
    ok "nothing reaches the gateway but the edge" || bad "the gateway's ingress allows more than the edge"
  doc_of "$P" NetworkPolicy gateway-egress >"$TMP/np-gw-out.yaml"
  grep -qF '{ protocol: TCP, port: 8493 }' "$TMP/np-gw-out.yaml" && grep -qF '{ protocol: TCP, port: 5432 }' "$TMP/np-gw-out.yaml" &&
    grep -qF 'kubernetes.io/metadata.name: ruum-apps' "$TMP/np-gw-out.yaml" && ok "the gateway reaches the core's internal listener, Postgres and the sandboxes" || bad "the gateway's egress misses the core, Postgres or the sandboxes"
  doc_of "$P" NetworkPolicy egress-proxy-out >"$TMP/np-eg-out.yaml"
  for f in "$TMP/np-gw-out.yaml" "$TMP/np-eg-out.yaml"; do
    for c in 0.0.0.0/8 10.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 192.0.0.0/24 198.18.0.0/15 224.0.0.0/4 240.0.0.0/4 2001::/23 2002::/16; do
      grep -qF "\"$c\"" "$f" || bad "an egress policy of the app runtime does not except $c"
    done
    # IPv6: global unicast only (review of I-6, Kimi 7), never ::/0 (IPv4-mapped, NAT64, fc00::/7).
    grep -qF 'cidr: 2000::/3' "$f" && ! grep -qF 'cidr: ::/0' "$f" || bad "an egress policy of the app runtime allows IPv6 outside 2000::/3"
  done
  ok "the gateway and the egress proxy reach no private or special range by address block"
  # Only one policy opens the control port, and only to ruum-server.
  doc_of "$P" NetworkPolicy egress-control-from-server >"$TMP/np-egc.yaml"
  [[ "$(cat "$P" "$TMP/builder-rbac.yaml" 2>/dev/null | grep -c 'port: 3129')" == 1 && "$(grep -c 'port: 3129' "$TMP/np-egc.yaml")" == 1 && "$(grep -c 'Selector:' "$TMP/np-egc.yaml")" == 2 ]] &&
    grep -qF 'matchLabels: { app: ruum-egress }' "$TMP/np-egc.yaml" && grep -A3 'from:' "$TMP/np-egc.yaml" | grep -qF 'matchLabels: { app: ruum-server }' &&
    ok "only ruum-server reaches the egress control port" || bad "the egress control port is open to more than ruum-server"
  doc_of "$P" NetworkPolicy egress-from-sandboxes | grep -F 'kubernetes.io/metadata.name: ruum-apps' >/dev/null && ok "only ruum-apps reaches the egress proxy" || bad "the egress proxy's ingress is not ruum-apps"
  doc_of "$P" NetworkPolicy pg-clients | grep -F 'matchLabels: { app: ruum-gateway }' >/dev/null && ok "the gateway reaches Postgres (pg-clients)" || bad "pg-clients does not let the gateway in"
  doc_of "$P" NetworkPolicy ruum-server-internal-from-gateway | grep -F '{ protocol: TCP, port: 8493 }' >/dev/null && ok "the gateway reaches ruum-server's internal listener only (8493)" || bad "no policy lets the gateway reach the internal listener"
  doc_of "$P" Cluster pg | grep -A6 'name: ruum_gateway' | grep -F 'passwordSecret: { name: pg-role-ruum-gateway }' >/dev/null && ok "CNPG makes the role ruum_gateway" || bad "CNPG does not make ruum_gateway"
  # Card RT-DEPLOY (backlog T-253, T-272): the runtime API on staging.
  echo "== the runtime API (card RT-DEPLOY): charts and network policies"
  RTA=("${AD[@]}" --set "images.runtimeApi=$g" --set jobs.scheduler=true --set jobs.accept=true)
  expect 0 "render charts/ruum with the runtime API" helm template ruum "$STG/charts/ruum" "${RTA[@]}"
  cp "$TMP/out" "$TMP/ruum-rt.yaml"
  doc_of "$TMP/ruum-rt.yaml" Deployment ruum-runtime-api >"$TMP/rt.yaml"
  stops_in_time ruum-runtime-api "$TMP/rt.yaml" "$(secs crates/ruum-runtime-api/src/lib.rs STOP_DRAIN)"
  doc_of "$TMP/ruum-rt.yaml" Deployment ruum-server >"$TMP/rt-srv.yaml"
  doc_of "$TMP/ruum-rt.yaml" Deployment ruum-gateway >"$TMP/rt-gw.yaml"
  grep -qF "image: $g" "$TMP/rt.yaml" && grep -qF 'command: ["/app/ruum-runtime-api"]' "$TMP/rt.yaml" &&
    ok "the runtime API runs ruum-runtime-api from the ruum-gateway image by digest" || bad "the runtime API's image or command is wrong"
  # (The setting's name is matched by its end: tests/runtime-network.sh allows its full name only with core.)
  grep -qF '_CALLER_NETWORK, value: core }' "$TMP/rt.yaml" && ok "the runtime API checks the caller network (the literal core)" || bad "the runtime API runs without the caller network check"
  grep -qF '{ name: RUUM_RUNTIME_INTERNAL_URL, value: "http://ruum-server-internal.ruum.svc.cluster.local:8493" }' "$TMP/rt.yaml" &&
    grep -qF '{ name: RUUM_RUNTIME_BIND, value: "0.0.0.0:8495" }' "$TMP/rt.yaml" && grep -qF '{ name: runtime, containerPort: 8495 }' "$TMP/rt.yaml" &&
    ok "the runtime API listens on 8495 and asks the core's internal listener" || bad "the runtime API's listener or core address is wrong"
  # One issuer (T-253 point 2): the core's iss (RUUM_PUBLIC_URL without a trailing /), the
  # gateway's RUUM_GATEWAY_ISSUER and the runtime API's RUUM_RUNTIME_ISSUER.
  iss_core="$(grep -oE 'name: RUUM_PUBLIC_URL, value: "[^"]*"' "$TMP/rt-srv.yaml" | sed -E 's/.*value: "([^"]*)"/\1/; s:/$::')"
  iss_gw="$(grep -oE 'name: RUUM_GATEWAY_ISSUER, value: "[^"]*"' "$TMP/rt-gw.yaml" | sed -E 's/.*value: "([^"]*)"/\1/; s:/$::')"
  iss_rt="$(grep -oE 'name: RUUM_RUNTIME_ISSUER, value: "[^"]*"' "$TMP/rt.yaml" | sed -E 's/.*value: "([^"]*)"/\1/; s:/$::')"
  [[ -n "$iss_core" && "$iss_core" == "$iss_gw" && "$iss_core" == "$iss_rt" ]] &&
    ok "one issuer: the core's iss, RUUM_GATEWAY_ISSUER and RUUM_RUNTIME_ISSUER are $iss_core" || bad "the issuers differ: core '$iss_core', gateway '$iss_gw', runtime API '$iss_rt'"
  # Events between apps (card R-6b3): off unless apps.events.enabled is true, and then on both sides.
  ! grep -q 'APP_EVENTS' "$TMP/ruum-rt.yaml" && helm template ruum "$STG/charts/ruum" "${RTA[@]}" --set apps.events.enabled=true >"$TMP/events.yaml" &&
    [[ "$(grep -c 'APP_EVENTS' "$TMP/events.yaml")" == 2 ]] && grep -qF '{ name: RUUM_APP_EVENTS, value: "on" }' <(doc_of "$TMP/events.yaml" Deployment ruum-server) &&
    grep -qF '{ name: RUUM_RUNTIME_APP_EVENTS, value: "on" }' <(doc_of "$TMP/events.yaml" Deployment ruum-runtime-api) &&
    ok "events between apps are off by default, and one setting turns them on in ruum-server and the runtime API" || bad "events between apps are on by default, or on in one of the two only"
  # Card SERVSAFE: a setting that is set but empty stops the start, so the charts write none. Every
  # render of charts/ruum of this file is read, in both forms of an entry (review of run 58, finding 4).
  # empty_settings FILE...: "<file> <name>" of each setting whose value is empty.
  empty_settings() {
    awk '
      FNR == 1 { name = "" }
      name != "" && /^ +value:/ { v = $0; sub(/^ +value: */, "", v); if (v ~ /^(""|'"''"')? *(#.*)?$/) print FILENAME, name }
      { name = "" }
      /^ *- *name: *[A-Z][A-Z0-9_]* *$/ { name = $NF }
      /name: *"?[A-Z][A-Z0-9_]*"?, *value: *(""|'"''"')? *\}/ { n = $0; sub(/.*name: *"?/, "", n); sub(/[",].*/, "", n); print FILENAME, n }
    ' "$@"
  }
  printf '%s\n' '- { name: A_ONE, value: "" }' '- { name: A_TWO, value: "x" }' '- name: B_ONE' '  value: ""' '- name: B_TWO' '  value: x' '- name: B_THREE' '  value:' '- name: B_FOUR' '  valueFrom:' >"$TMP/empty-sample.txt"
  [[ "$(empty_settings "$TMP/empty-sample.txt" | awk '{ print $2 }' | xargs)" == "A_ONE B_ONE B_THREE" ]] &&
    ok "an empty setting is seen in both forms of an entry" || bad "empty_settings misses a form: $(empty_settings "$TMP/empty-sample.txt")"
  helm template ruum "$STG/charts/ruum" "${RTA[@]}" --set apps.customDomains.enabled=true --set server.peerTenantAlsoInternal=true >"$TMP/switches.yaml" 2>"$TMP/switches.err" ||
    bad "charts/ruum does not render with custom domains and the second peer listener: $(tail -3 "$TMP/switches.err")"
  renders=()
  for f in "$TMP"/*.yaml; do grep -q 'name: RUUM_[A-Z_]*' "$f" && renders+=("$f"); done
  empty="$(empty_settings "${renders[@]}")"
  [[ -z "$empty" ]] && grep -qE 'name: RUUM_BIND, value: "' "$TMP/ruum-rt.yaml" &&
    ok "no setting of the charts is empty, in ${#renders[@]} renders (a part that reads one does not start)" || bad "settings without a value: $empty"
  # Card JOBS-1: its one Secret is the job scheduler's credential.
  ! grep -qE 'secretKeyRef:|envFrom:' "$TMP/rt.yaml" && [[ "$(grep -oE 'secretName: [a-z-]+' "$TMP/rt.yaml")" == "secretName: ruum-runtime-jobs" ]] && grep -qF 'configMap: { name: ruum-runtime-api-jwks' "$TMP/rt.yaml" && grep -qF 'automountServiceAccountToken: false' "$TMP/rt.yaml" &&
    ok "the runtime API holds one Secret, the job scheduler's credential, and no service account token (public key sets from a ConfigMap)" || bad "the runtime API mounts another Secret or a token"
  # The scheduled jobs of apps (card JOBS-1, backlog O-83): one Secret, the same file on both sides;
  # ruum-server never takes jobs without the scheduler; one setting turns both off.
  jobs_vol='secret: { secretName: ruum-runtime-jobs, items: [{ key: token, path: token }], defaultMode: 0440 }'
  # jobs_of FILE: "<runtime API> <ruum-server> <ruum-release>" (1: it has the credential).
  jobs_of() {
    local rt srv
    rt="$(doc_of "$1" Deployment ruum-runtime-api)" srv="$(doc_of "$1" Deployment ruum-server)"
    printf '%s %s %s' "$(grep -cF 'name: RUUM_RUNTIME_JOBS_TOKEN_FILE' <<<"$rt" || true)" "$(grep -cF 'name: RUUM_RUNTIME_JOBS_TOKEN_FILE' <<<"$srv" || true)" \
      "$(doc_of "$1" ConfigMap ruum-release | sed -nE 's/^  jobs: "(.*)"$/\1/p')"
  }
  [[ "$(jobs_of "$TMP/ruum-rt.yaml")" == "1 1 on" ]] && grep -qF "$jobs_vol" "$TMP/rt.yaml" && grep -qF "$jobs_vol" "$TMP/rt-srv.yaml" &&
    grep -qF '{ name: RUUM_RUNTIME_JOBS_TOKEN_FILE, value: /jobs/token }' "$TMP/rt.yaml" && grep -qF '{ name: runtime-jobs, mountPath: /jobs, readOnly: true }' "$TMP/rt.yaml" &&
    grep -qF '{ name: RUUM_RUNTIME_JOBS_TOKEN_FILE, value: /var/run/secrets/ruum-runtime-jobs/token }' "$TMP/rt-srv.yaml" && grep -qF '{ name: runtime-jobs, mountPath: /var/run/secrets/ruum-runtime-jobs, readOnly: true }' "$TMP/rt-srv.yaml" &&
    ok "scheduled jobs on: ruum-server and the runtime API mount the one Secret ruum-runtime-jobs" || bad "scheduled jobs: $(jobs_of "$TMP/ruum-rt.yaml"), or a mount is missing"
  [[ "$(grep -c 'secretName: ruum-runtime-jobs' "$TMP/ruum-rt.yaml")" == 2 ]] && ok "no other pod mounts ruum-runtime-jobs" || bad "another pod mounts ruum-runtime-jobs"
  jb=0
  while read -r want sets; do
    # shellcheck disable=SC2086 # the settings are words
    helm template ruum "$STG/charts/ruum" "${RTA[@]}" $sets >"$TMP/jobs.yaml" 2>&1 && [[ "$(jobs_of "$TMP/jobs.yaml")" == "${want//,/ }" ]] || { bad "scheduled jobs with $sets: $(jobs_of "$TMP/jobs.yaml"), want ${want//,/ }"; jb=1; }
  done <<'EOF'
0,0,off --set jobs.enabled=false
1,0,scheduler --set jobs.accept=false
0,0,off --set jobs.scheduler=false
0,0,off --set runtimeApi.enabled=false
0,0,off --set images.runtimeApi=
EOF
  [[ $jb == 0 ]] && ok "jobs.enabled false turns both sides off, and ruum-server never takes jobs without the scheduler"
  helm template ruum "$STG/charts/ruum" "${AD[@]}" --set "images.runtimeApi=$g" >"$TMP/jobs.yaml" && [[ "$(jobs_of "$TMP/jobs.yaml")" == "0 0 off" ]] &&
    ok "a render without the steps of ops/deploy-chart.sh has no scheduled jobs" || bad "the chart turns scheduled jobs on by itself: $(jobs_of "$TMP/jobs.yaml")"
  # The values that ops/deploy-chart.sh itself writes (Kimi review 12 of JOBS-1): each step of jobs
  # that go on or off, "<setting> <scheduler> <accept>", rendered.
  sed -n '/^values() {$/,/^}$/p' "$STG/ops/deploy-chart.sh" >"$TMP/dc-values.sh"
  jb=0
  while read -r je js ja want; do
    # shellcheck disable=SC2034 # read by values()
    (. "$TMP/dc-values.sh"; peer_compat=false egress_tls=true jobs_enabled=$je jobs_scheduler=$js jobs_accept=$ja server=$d edge=$d gateway=$g egress=$g
      supervisor="" commit=none previous_value="" acme="" acme_email=""; values "$TMP/dc-values.json" "$g" step) &&
      jobs_json="$(jq -ce '.jobs | objects' "$TMP/dc-values.json")" && # inline: helm in the tools image does not see $TMP
      helm template ruum "$STG/charts/ruum" "${AD[@]}" --set "images.runtimeApi=$g" --set-json "jobs=$jobs_json" >"$TMP/jobs.yaml" 2>&1 && [[ "$(jobs_of "$TMP/jobs.yaml")" == "${want//,/ }" ]] ||
      { bad "deploy-chart.sh values with the setting $je, scheduler $js, accept $ja: $(jobs_of "$TMP/jobs.yaml"), want ${want//,/ }"; jb=1; }
  done <<'EOF'
true true false 1,0,scheduler
true true true 1,1,on
false true false 1,0,scheduler
false false false 0,0,off
EOF
  [[ $jb == 0 ]] && ok "the values of ops/deploy-chart.sh render each step of jobs that go on or off (the scheduler stays while ruum-server stops taking them, also with jobs.enabled false)"
  expect 1 "charts/ruum refuses a jobs setting that is not true or false" helm template ruum "$STG/charts/ruum" "${RTA[@]}" --set-string jobs.enabled=false
  grep -qF 'replicas: 2' "$TMP/rt.yaml" && grep -qF 'maxUnavailable: 0' "$TMP/rt.yaml" && doc_of "$TMP/ruum-rt.yaml" PodDisruptionBudget ruum-runtime-api | grep -q . &&
    ok "the runtime API: two replicas, maxUnavailable 0, a disruption budget (design 12.7)" || bad "the runtime API can go below its replicas in a rollout"
  expect 1 "charts/ruum refuses one runtime API replica" helm template ruum "$STG/charts/ruum" "${RTA[@]}" --set runtimeApi.replicas=1
  expect 1 "charts/ruum refuses a runtime API image that is not ruum-gateway by digest" helm template ruum "$STG/charts/ruum" "${AD[@]}" --set "images.runtimeApi=$d"
  doc_of "$TMP/ruum-rt.yaml" Service ruum-runtime-api | grep -qF '{ name: runtime, port: 80, targetPort: runtime }' && ok "the Service ruum-runtime-api answers on port 80 (ruum.internal)" || bad "no Service ruum-runtime-api on port 80"
  grep -qF '{ name: RUUM_WORKLOAD_TOKEN_KEY_FILE, value: /var/run/secrets/ruum-workload/token-key }' "$TMP/rt-srv.yaml" &&
    grep -qF '{ name: RUUM_APP_USER_TOKEN_KEY_FILE, value: /var/run/secrets/ruum-app-user/token-key }' "$TMP/rt-srv.yaml" &&
    grep -qF '{ name: RUUM_KUBE_INTERNAL_GATEWAY, value: "ruum-runtime-api.ruum.svc.cluster.local:80" }' "$TMP/rt-srv.yaml" &&
    grep -qF 'secret: { secretName: ruum-workload-token-key, items: [{ key: token-key, path: token-key }], defaultMode: 0440 }' "$TMP/rt-srv.yaml" &&
    grep -qF 'secret: { secretName: ruum-gateway, items: [{ key: token-key, path: token-key }], defaultMode: 0440 }' "$TMP/rt-srv.yaml" &&
    ok "ruum-server gets the workload key, the gateway's user-token key (files) and the runtime API as ruum.internal" || bad "ruum-server misses a key or RUUM_KUBE_INTERNAL_GATEWAY"
  doc_of "$TMP/ruum-rt.yaml" ConfigMap ruum-release | grep -E "^  runtimeApi: \"$g\"$" >/dev/null && ok "ruum-release records the runtime API's image" || bad "ruum-release does not record the runtime API's image"
  # Step 3a of ops/deploy-chart.sh on a first deploy: no runtime API image yet, only its Service.
  expect 0 "render charts/ruum with the runtime API's Service but no image (the core first)" helm template ruum "$STG/charts/ruum" "${AD[@]}"
  ! grep -q 'name: ruum-runtime-api$' <(doc_of "$TMP/out" Deployment ruum-runtime-api) && doc_of "$TMP/out" Service ruum-runtime-api | grep -q . &&
    ok "without images.runtimeApi: the Service, no Deployment" || bad "without images.runtimeApi the runtime API still runs, or its Service is missing"
  expect 0 "render charts/ruum with runtimeApi.enabled false" helm template ruum "$STG/charts/ruum" "${RTA[@]}" --set runtimeApi.enabled=false
  ! grep -qE 'ruum-runtime-api|RUUM_WORKLOAD_TOKEN_KEY_FILE|RUUM_APP_USER_TOKEN_KEY_FILE|RUUM_KUBE_INTERNAL_GATEWAY' "$TMP/out" &&
    ok "runtimeApi.enabled false: no runtime API and no keys in ruum-server" || bad "runtimeApi.enabled false still renders the runtime API or its keys"
  # The network policies (T-272 point 1).
  doc_of "$P" NetworkPolicy ruum-server-internal-from-runtime-api >"$TMP/np-rt-int.yaml"
  grep -qF 'matchLabels: { app: ruum-runtime-api }' "$TMP/np-rt-int.yaml" && [[ "$(grep -c 'port:' "$TMP/np-rt-int.yaml")" == 1 ]] && grep -qF '{ protocol: TCP, port: 8493 }' "$TMP/np-rt-int.yaml" &&
    ok "the runtime API reaches the core's internal listener (8493 only)" || bad "no policy, or more than 8493, from the runtime API to ruum-server"
  # No policy lets ruum-apps reach ruum-server on 8493: the policies that select ruum-server
  # and name ruum-apps open 8091 only.
  # Each policy of namespace ruum whose own podSelector is ruum-server, with ingress from ruum-apps.
  awk 'function out() { if (doc ~ /\nkind: NetworkPolicy\n/ && doc ~ /\n  namespace: ruum\n/ && doc ~ /\nspec:\n  podSelector:\n    matchLabels: \{ app: ruum-server \}\n/ && doc ~ /Ingress/ && doc ~ /ruum-apps/) printf "%s", doc; doc = "\n" }
    BEGIN { doc = "\n" } /^---/ { out(); next } { doc = doc $0 "\n" } END { out() }' "$P" | grep -oE 'port: [0-9]+' | sort -u | tr '\n' ' ' >"$TMP/np-apps-srv"
  [[ "$(cat "$TMP/np-apps-srv")" == "port: 8091 " ]] && ok "sandboxes reach ruum-server only on 8091, never the internal listener 8493" || bad "a policy lets ruum-apps reach ruum-server on: $(cat "$TMP/np-apps-srv")"
  doc_of "$P" NetworkPolicy runtime-api-from-sandboxes >"$TMP/np-rt-in.yaml"
  grep -qF 'kubernetes.io/metadata.name: ruum-apps' "$TMP/np-rt-in.yaml" && [[ "$(grep -c 'from:' "$TMP/np-rt-in.yaml")" == 1 ]] && [[ "$(grep -c 'port:' "$TMP/np-rt-in.yaml")" == 1 ]] && grep -qF '{ protocol: TCP, port: 8495 }' "$TMP/np-rt-in.yaml" &&
    ok "only ruum-apps reaches the runtime API, on 8495 only" || bad "the runtime API's ingress allows more than ruum-apps on 8495"
  doc_of "$P" NetworkPolicy runtime-api-egress >"$TMP/np-rt-out.yaml"
  grep -qF 'policyTypes: [Egress]' "$TMP/np-rt-out.yaml" && ! grep -q 'ipBlock' "$TMP/np-rt-out.yaml" && [[ "$(grep -c -- '- to:' "$TMP/np-rt-out.yaml")" == 3 ]] &&
    grep -qF '{ protocol: TCP, port: 8493 }' "$TMP/np-rt-out.yaml" && grep -qF 'k8s-app: kube-dns' "$TMP/np-rt-out.yaml" && grep -qF 'kubernetes.io/metadata.name: ruum-apps' "$TMP/np-rt-out.yaml" &&
    grep -qF '{ protocol: TCP, port: 8496 }' "$TMP/np-rt-out.yaml" && [[ "$(grep -oE 'port: [0-9]+' "$TMP/np-rt-out.yaml" | sort -u | tr '\n' ' ')" == "port: 53 port: 8493 port: 8496 " ]] &&
    ok "the runtime API reaches only the core's internal and peer tenant listeners, the sandboxes and DNS" || bad "the runtime API's egress allows more"
  doc_of "$P" NetworkPolicy sandboxes-to-runtime-api >"$TMP/np-sb-rt.yaml"
  grep -qF 'namespace: ruum-apps' "$TMP/np-sb-rt.yaml" && [[ "$(grep -c 'port:' "$TMP/np-sb-rt.yaml")" == 1 ]] && grep -qF '{ protocol: TCP, port: 8495 }' "$TMP/np-sb-rt.yaml" && grep -qF 'matchLabels: { app: ruum-runtime-api }' "$TMP/np-sb-rt.yaml" &&
    ok "sandboxes reach the runtime API on 8495 only" || bad "the sandboxes' policy to the runtime API allows more"
  # Every egress rule of ruum-apps, all policies together: the egress proxy 3128, the supervisor
  # listener 8091 and the runtime API 8495, nothing else (no DNS, no address block, no sandbox).
  awk 'function out() { if (doc ~ /\nkind: NetworkPolicy\n/ && doc ~ /\n  namespace: ruum-apps\n/ && doc ~ /policyTypes: \[Egress\]/) printf "%s", doc; doc = "\n" }
    BEGIN { doc = "\n" } /^---/ { out(); next } { doc = doc $0 "\n" } END { out() }' "$P" >"$TMP/np-apps-egress.yaml"
  [[ "$(grep -oE 'port: [0-9]+' "$TMP/np-apps-egress.yaml" | sort -u | tr '\n' ' ')" == "port: 3128 port: 8091 port: 8495 " ]] && ! grep -qE 'ipBlock|kube-dns|podSelector: \{\}$' <(grep -v '^  podSelector: {}$' "$TMP/np-apps-egress.yaml") &&
    ok "all egress policies of ruum-apps together: 3128, 8091 and 8495 only" || bad "an egress policy of ruum-apps allows more than the egress proxy, the supervisor listener and the runtime API"
  doc_of "$P" NetworkPolicy sandboxes-from-runtime-api >"$TMP/np-sb-rt-in.yaml"
  grep -qF 'matchLabels: { app: ruum-runtime-api }' "$TMP/np-sb-rt-in.yaml" && [[ "$(grep -c 'podSelector:' "$TMP/np-sb-rt-in.yaml")" == 2 ]] &&
    ok "the runtime API reaches the sandboxes (the called app of an internal call)" || bad "no policy lets the runtime API reach the sandboxes"
  # Card RT-SEC (backlog T-275): POST /internal/runtime/v1/peer/tenant (no token) is on a listener
  # of its own (8496), not on the internal listener 8493 that the edge and the gateway reach, and
  # only the runtime API reaches 8496: one ingress policy names that port, from the runtime API
  # only, and the only egress policy that names it is the runtime API's.
  grep -qF '{ name: RUUM_PEER_TENANT_BIND, value: "0.0.0.0:8496" }' "$TMP/rt-srv.yaml" && grep -qF '{ name: peer-tenant, containerPort: 8496 }' "$TMP/rt-srv.yaml" &&
    doc_of "$TMP/ruum-rt.yaml" Service ruum-server-peer-tenant | grep -qF '{ name: peer-tenant, port: 8496, targetPort: peer-tenant }' &&
    grep -qF '{ name: RUUM_RUNTIME_PEER_TENANT_URL, value: "http://ruum-server-peer-tenant.ruum.svc.cluster.local:8496" }' "$TMP/rt.yaml" &&
    ok "peer/tenant has its own listener (8496, Service ruum-server-peer-tenant) and the runtime API asks it there" || bad "the peer/tenant listener, its Service or the runtime API's address of it is missing"
  # Only ops/deploy-chart.sh puts the route on 8493 too, for its steps next to an older runtime API.
  ! grep -q RUUM_PEER_TENANT_ALSO_INTERNAL "$TMP/ruum-rt.yaml" &&
    helm template ruum "$STG/charts/ruum" "${RTA[@]}" --set server.peerTenantAlsoInternal=true 2>/dev/null | grep -qF '{ name: RUUM_PEER_TENANT_ALSO_INTERNAL, value: "true" }' &&
    ok "peer/tenant is on 8493 only with server.peerTenantAlsoInternal (off by default)" || bad "server.peerTenantAlsoInternal is on by default or does nothing"
  # The core accepts the published workload keys (T-276): the runtime API's ConfigMap, public keys
  # only, optional, mounted as a directory (a subPath is never updated in a running pod).
  grep -qF '{ name: RUUM_WORKLOAD_PUBLISHED_JWKS_FILE, value: /var/run/ruum-workload-published/workload.json }' "$TMP/rt-srv.yaml" &&
    grep -qF '{ name: workload-published, mountPath: /var/run/ruum-workload-published, readOnly: true }' "$TMP/rt-srv.yaml" &&
    grep -qF 'configMap: { name: ruum-runtime-api-jwks, items: [{ key: workload.json, path: workload.json }], optional: true }' "$TMP/rt-srv.yaml" &&
    ok "ruum-server reads the published workload keys from the runtime API's ConfigMap (public, optional, updated in place)" || bad "ruum-server misses the published workload key set"
  # The user-token keys for the sandboxes (card APP-KEYS): the same ConfigMap, public keys only.
  grep -qF '{ name: RUUM_APP_USER_PUBLISHED_JWKS_FILE, value: /var/run/ruum-app-user-published/user.json }' "$TMP/rt-srv.yaml" &&
    grep -qF '{ name: app-user-published, mountPath: /var/run/ruum-app-user-published, readOnly: true }' "$TMP/rt-srv.yaml" &&
    grep -qF 'configMap: { name: ruum-runtime-api-jwks, items: [{ key: user.json, path: user.json }], optional: true }' "$TMP/rt-srv.yaml" &&
    ok "ruum-server reads the published user-token keys for the sandboxes (public, optional, updated in place)" || bad "ruum-server misses the published user-token key set"
  doc_of "$P" NetworkPolicy ruum-server-peer-tenant-from-runtime-api >"$TMP/np-peer.yaml"
  grep -qF 'policyTypes: [Ingress]' "$TMP/np-peer.yaml" && grep -qF 'matchLabels: { app: ruum-server }' "$TMP/np-peer.yaml" &&
    grep -qF 'matchLabels: { app: ruum-runtime-api }' "$TMP/np-peer.yaml" && [[ "$(grep -c 'podSelector:' "$TMP/np-peer.yaml")" == 2 ]] &&
    ! grep -q 'namespaceSelector' "$TMP/np-peer.yaml" && [[ "$(grep -oE 'port: [0-9]+' "$TMP/np-peer.yaml" | tr '\n' ' ')" == "port: 8496 " ]] &&
    ok "only the runtime API reaches the peer tenant listener (8496)" || bad "the policy of the peer tenant listener admits more than the runtime API on 8496"
  awk 'function out() { if (doc ~ /\nkind: NetworkPolicy\n/ && doc ~ /port: 8496 /) { match(doc, /\n  name: [a-z0-9-]+\n/); print substr(doc, RSTART + 9, RLENGTH - 10) } doc = "\n" }
    BEGIN { doc = "\n" } /^---/ { out(); next } { doc = doc $0 "\n" } END { out() }' "$P" | sort | tr '\n' ' ' >"$TMP/np-8496"
  [[ "$(cat "$TMP/np-8496")" == "runtime-api-egress ruum-server-peer-tenant-from-runtime-api " ]] &&
    ok "no other policy opens 8496 (not the edge's, not the gateway's)" || bad "policies that name 8496: $(cat "$TMP/np-8496")"
  if [[ $have_docker == 1 ]]; then
    echo "== Caddyfile with the apps site of card I-6 (caddy adapt --validate)"
    awk '/^  Caddyfile: \|/ {on=1; next} on && /^[^ ]/ {on=0} on && /^---/ {on=0} on {sub(/^    /, ""); print}' "$TMP/ruum-apps.yaml" >"$TMP/Caddyfile"
    # The stock image has no kubernetes_secret storage module (the edge image builds it in and
    # adapts it there, deploy/images/ruum-edge.Dockerfile); drop that block here.
    awk '/^\tstorage kubernetes_secret \{/ {skip=1; next} skip && /^\t\}/ {skip=0; next} !skip' "$TMP/Caddyfile" >"$TMP/Caddyfile.stock"
    mv "$TMP/Caddyfile.stock" "$TMP/Caddyfile"
    grep -q kubernetes_secret "$TMP/Caddyfile" && bad "the storage block is still in the Caddyfile for the stock image"
    expect 0 "the rendered Caddyfile adapts" docker run --rm -v "$TMP/Caddyfile:/etc/caddy/Caddyfile:ro" "caddy:$CADDY_VERSION-alpine" caddy adapt --config /etc/caddy/Caddyfile --validate
    # Every server, port 80 (8080) included, reads the load balancer's PROXY header: a server
    # that automatic HTTPS adds at runtime would not, and port 80 would answer 400.
    docker run --rm -v "$TMP/Caddyfile:/etc/caddy/Caddyfile:ro" "caddy:$CADDY_VERSION-alpine" caddy adapt --config /etc/caddy/Caddyfile 2>/dev/null >"$TMP/caddy.json"
    jq -e '[.apps.http.servers[]] as $s | ($s | map(.listen[]) | index(":8080")) != null and ($s | all((.listener_wrappers // []) | map(.wrapper) | index("proxy_protocol") != null))' "$TMP/caddy.json" >/dev/null &&
      ok "port 80 is an explicit server, and every server has the proxy_protocol wrapper" ||
      bad "a Caddy server without the proxy_protocol wrapper, or no explicit port 80 server"
    jq -e '[.apps.http.servers[] | (.tls_connection_policies // [])[] | .default_sni] | index("staging.ruum.space") != null' "$TMP/caddy.json" >/dev/null &&
      ok "Caddy gives a handshake without a server name the public host's certificate (default_sni, backlog O-53)" || bad "no default_sni staging.ruum.space in the adapted Caddyfile"

    echo "== the edge's init container wait-api-server, run in the edge's base image (review of O-53, R-1)"
    # The rendered script and CA path; a stand-in API server: Caddy with a private CA (tls
    # internal) that answers 401 on 127.0.0.1:8443, like the API server for a request without a
    # token. The init container runs as in the pod: user 65532, read-only root, no capabilities.
    awk '/^            - \|$/ {on=1; next} /^          resources:/ {on=0} on {sub(/^              /, ""); print}' "$TMP/edge-init.yaml" >"$TMP/wait-api.sh"
    cafile="$(sed -n 's/.*{ name: SSL_CERT_FILE, value: \(.*\) }.*/\1/p' "$TMP/edge-init.yaml")"
    # The same script with a limit of 4 s, and of 6 s for the server that never answers.
    sed 's/^limit=120$/limit=4/' "$TMP/wait-api.sh" >"$TMP/wait-api-short.sh"
    sed 's/^limit=120$/limit=6/' "$TMP/wait-api.sh" >"$TMP/wait-api-6.sh"
    tmpmount="$(sed -n 's/.*{ name: init-tmp, mountPath: \(.*\) }.*/\1/p' "$TMP/edge-init.yaml")"
    printf '{\n\tadmin off\n\tskip_install_trust\n\tauto_https disable_redirects\n}\nhttps://127.0.0.1:8443 {\n\ttls internal\n\trespond "no" 401\n}\n' >"$TMP/api.Caddyfile"
    apisrv="ruum-stg-apisrv-$$"
    if docker run -d --rm --name "$apisrv" -v "$TMP/api.Caddyfile:/etc/caddy/Caddyfile:ro" "caddy:$CADDY_VERSION-alpine" >/dev/null 2>"$TMP/apisrv.err"; then
      for _ in $(seq 30); do
        docker exec "$apisrv" cat /data/caddy/pki/authorities/local/root.crt >"$TMP/apica.crt" 2>/dev/null && [[ -s "$TMP/apica.crt" ]] && break
        sleep 1
      done
      chmod 644 "$TMP/apica.crt"
      # init SCRIPT [CA]: run the script against the stand-in, with the CA at the chart's path.
      init() {
        local m=()
        [[ -n "${2:-}" ]] && m=(-v "$2:${cafile:-/nonexistent}:ro")
        docker run --rm ${INIT_NAME:+--name "$INIT_NAME"} --network "container:$apisrv" --user 65532:65532 --read-only --tmpfs "${tmpmount:-/nonexistent}" --cap-drop ALL \
          -e KUBERNETES_SERVICE_HOST=127.0.0.1 -e KUBERNETES_SERVICE_PORT="${PORT_OVERRIDE:-8443}" -e "SSL_CERT_FILE=${cafile:-/nonexistent}" \
          ${m[@]+"${m[@]}"} --entrypoint /bin/sh "caddy:$CADDY_VERSION-alpine" -c "$(cat "$1")"
      }
      grep -qxF 'limit=120' "$TMP/wait-api.sh" && grep -qF '/proc/uptime' "$TMP/wait-api.sh" && ! grep -qF 'date +%s' "$TMP/wait-api.sh" && grep -qxF 'limit=4' "$TMP/wait-api-short.sh" && grep -qxF 'limit=6' "$TMP/wait-api-6.sh" && [[ -n "$cafile" && "$tmpmount" == /tmp ]] ||
        bad "could not take the init script (limit=120, the uptime as its clock), its CA path or its /tmp mount from the rendered edge"
      t0=$SECONDS
      out="$(init "$TMP/wait-api.sh" "$TMP/apica.crt" 2>&1)"; rc=$?
      [[ $rc == 0 && -z "$out" && $((SECONDS - t0)) -lt 30 ]] &&
        ok "with the cluster CA, the init container sees an API server that answers 401 at once" ||
        bad "the init container did not see the API server (rc $rc, $((SECONDS - t0)) s): $out"
      out="$(init "$TMP/wait-api-short.sh" 2>&1)"
      [[ "$out" == *"did not answer"* ]] &&
        ok "without the CA the same server does not count (wget verifies the certificate)" ||
        bad "the init container accepted a server whose certificate it cannot verify: $out"
      out="$(PORT_OVERRIDE=1 init "$TMP/wait-api-short.sh" "$TMP/apica.crt" 2>&1)"; rc=$?
      [[ $rc == 0 && "$out" == *"the API server did not answer"*"Caddy starts anyway"* ]] &&
        ok "a closed port: the init container gives up with a message and lets Caddy start" ||
        bad "the init container on a closed port (rc $rc): $out"
      # Kimi re-check of O-53: a server that accepts and never answers (busybox nc runs "sleep"
      # for each connection). wget's -T does not limit the TLS handshake, so without a hard
      # limit one try waits until the server closes. With limit=6 the script must end in time.
      # A watchdog (30 s) removes the init container, so a script without the limit fails here
      # instead of stalling the suite (Kimi review of the fix).
      docker exec -d "$apisrv" nc -ll -p 9444 -e sleep 600
      sleep 1
      docker exec "$apisrv" pgrep -x nc >/dev/null || bad "the stalled stand-in (nc on 9444) did not start"
      ( sleep 30; docker rm -f -v "$apisrv-stall" >/dev/null 2>&1 ) &
      wd=$!
      t0=$SECONDS
      out="$(INIT_NAME="$apisrv-stall" PORT_OVERRIDE=9444 init "$TMP/wait-api-6.sh" "$TMP/apica.crt" 2>&1)"; rc=$?
      kill "$wd" 2>/dev/null; wait "$wd" 2>/dev/null
      [[ $rc == 0 && "$out" == *"the API server did not answer in 6 s"*"Caddy starts anyway"* && $((SECONDS - t0)) -le 10 ]] &&
        ok "a server that never answers: the init container keeps its limit (6 s here, 120 s in the chart) and lets Caddy start" ||
        bad "the init container against a server that never answers (rc $rc, $((SECONDS - t0)) s for a limit of 6 s): $out"
      docker rm -f -v "$apisrv" >/dev/null 2>&1
    else
      bad "could not start the stand-in API server: $(head -3 "$TMP/apisrv.err")"
    fi
  fi
else
  echo "== charts: skipped (no helm; setup.sh installs it, or Docker for the tools image)"
fi

if has tofu; then
  echo "== OpenTofu"
  for r in cluster persistent; do
    expect 0 "tofu fmt $r" tofu -chdir="$STG/tofu/$r" fmt -check -recursive
    # The same layout as the checkout (the patches are read from ../../talos), in a temp folder
    # of wherever tofu runs.
    v="t=\$(mktemp -d) && mkdir -p \$t/tofu && cp -R '$STG/tofu/$r' \$t/tofu/$r && cp -R '$STG/talos' \$t/talos"
    v="$v && cd \$t/tofu/$r && tofu init -backend=false -input=false >/dev/null && tofu validate -no-color; rc=\$?; rm -rf \$t; exit \$rc"
    if type -P tofu >/dev/null; then
      expect 0 "tofu validate $r" bash -c "$v"
    else
      expect 0 "tofu validate $r (tools image)" intools bash -c "$v"
    fi
  done
  # The Talos API endpoints (backlog O-21): the tunnel by default, the state's where kept, and
  # talos_endpoints refuses anything else.
  if type -P tofu >/dev/null; then
    expect 0 "the Talos endpoints of tofu/cluster (tests/talos-endpoints.sh)" bash "$STG/tests/talos-endpoints.sh"
  else
    expect 0 "the Talos endpoints of tofu/cluster (tests/talos-endpoints.sh, tools image)" intools bash "$STG/tests/talos-endpoints.sh"
  fi
  grep -E '^(ok|FAIL) ' "$TMP/out" | sed 's/^/     /'
  # The rendered machine configs of the Talos provider pass talosctl validate (Talos v1.14 moved
  # settings into their own documents; a setting in both places fails only at apply time).
  if type -P tofu >/dev/null && type -P talosctl >/dev/null; then
    expect 0 "talosctl validate of every rendered node config" bash "$STG/tests/talos-validate.sh"
  elif declare -F intools >/dev/null; then
    expect 0 "talosctl validate of every rendered node config (tools image)" intools bash "$STG/tests/talos-validate.sh"
  else
    echo "== talosctl validate: skipped (no talosctl; setup.sh installs it)"
  fi
else
  echo "== OpenTofu: skipped (no tofu; setup.sh installs it, or Docker for the tools image)"
fi

# The kubeconfig rewrite of the admin tunnel, with the kubectl of the tools image (or PATH).
KRW="cat >/tmp/k <<'KC'
apiVersion: v1
kind: Config
clusters:
- name: ruum-staging
  cluster:
    server: https://10.20.1.11:6443
    certificate-authority-data: Y2E=
contexts:
- name: admin@ruum-staging
  context: {cluster: ruum-staging, user: admin@ruum-staging}
current-context: admin@ruum-staging
users:
- name: admin@ruum-staging
  user: {}
KC
. '$STG/tunnel.sh' && tunnel_kube_rewrite /tmp/k && kubectl --kubeconfig /tmp/k config view --raw -o jsonpath='{.clusters[0].cluster.server} {.clusters[0].cluster.tls-server-name} {.clusters[0].cluster.certificate-authority-data}'"
if declare -F intools >/dev/null; then
  echo "== kubeconfig through the tunnel (kubectl of the tools image)"
  expect 0 "tunnel_kube_rewrite runs" intools bash -c "$KRW"
elif command -v kubectl >/dev/null; then
  echo "== kubeconfig through the tunnel (kubectl)"
  expect 0 "tunnel_kube_rewrite runs" bash -c "${KRW//\/tmp\/k/$TMP/k}"
fi
if [[ -s "$TMP/out" ]] && grep -q 16443 "$TMP/out"; then
  [[ "$(cat "$TMP/out")" == "https://127.0.0.1:16443 kubernetes Y2E=" ]] &&
    ok "kubeconfig: server https://127.0.0.1:16443, tls-server-name kubernetes, the CA kept" || { bad "kubeconfig rewrite"; cat "$TMP/out"; }
fi

# tunnel-relay.sh (Kimi review F6): the command runs only when every relay listens.
TR="cd '$STG' && export STG_TUNNEL_PORTS='15001 15002'"
TR_GOOD="$TR && bash tunnel-relay.sh echo RAN"
TR_EXIT="$TR && mkdir -p /tmp/fs && printf '#!/bin/sh\nexit 1\n' >/tmp/fs/socat && chmod +x /tmp/fs/socat && PATH=/tmp/fs:\$PATH bash tunnel-relay.sh echo RAN"
TR_TAKEN="$TR && (socat TCP-LISTEN:15002,bind=127.0.0.1 /dev/null &) && sleep 0.5 && bash tunnel-relay.sh echo RAN"
relay() { if [[ -r /proc/net/tcp ]] && command -v socat >/dev/null; then bash -c "$1"; elif declare -F intools >/dev/null; then intools bash -c "$1"; else return 99; fi; }
relay "$TR_GOOD" >"$TMP/out" 2>&1
case $? in
  99) echo "== tunnel-relay.sh: skipped (no socat and /proc here, no tools image)" ;;
  0)
    grep -qx RAN "$TMP/out" && ok "tunnel-relay.sh runs the command when every relay listens" || bad "tunnel-relay.sh good path"
    relay "$TR_EXIT" >"$TMP/out" 2>&1 && bad "tunnel-relay.sh exits 0 when a relay fails" || { grep -q RAN "$TMP/out" && bad "tunnel-relay.sh runs the command after a relay failed" || ok "tunnel-relay.sh exits non-zero, without the command, when a relay exits"; }
    relay "$TR_TAKEN" >"$TMP/out" 2>&1 && bad "tunnel-relay.sh exits 0 when a port is taken" || { grep -q RAN "$TMP/out" && bad "tunnel-relay.sh runs the command when a port is taken" || ok "tunnel-relay.sh exits non-zero, without the command, when a port is taken"; }
    ;;
  *) bad "tunnel-relay.sh good path"; cat "$TMP/out" ;;
esac

# The rollback floor of deploy.sh (review of O-25, change 1): a commit without the migration step
# or the edge storage module is refused.
echo "== deploy.sh release floor (O-25)"
if command -v git >/dev/null; then
  RF="$TMP/floor"
  mkdir -p "$RF" && git -C "$RF" init -q && git -C "$RF" config user.email t@example.invalid && git -C "$RF" config user.name t
  mkdir -p "$RF/crates/ruum-server/src" "$RF/deploy/images/caddy-secret-storage"
  echo old >"$RF/crates/ruum-server/src/main.rs" && git -C "$RF" add -A && git -C "$RF" commit -qm old
  old_sha="$(git -C "$RF" rev-parse HEAD)"
  echo m >"$RF/crates/ruum-server/src/migrate.rs" && git -C "$RF" add -A && git -C "$RF" commit -qm half
  half_sha="$(git -C "$RF" rev-parse HEAD)"
  echo s >"$RF/deploy/images/caddy-secret-storage/storage.go" && git -C "$RF" add -A && git -C "$RF" commit -qm o25
  new_sha="$(git -C "$RF" rev-parse HEAD)"
  floor() { bash -c ". '$STG/ops/release-floor.sh' && ruum_release_floor_ok \"\$1\" \"\$2\"" _ "$@"; }
  expect 0 "the release floor accepts a commit with the migration step and the edge storage" floor "$RF" "$new_sha"
  expect 1 "the release floor refuses a commit before O-25" floor "$RF" "$old_sha"
  expect 1 "the release floor refuses a commit without the edge storage module" floor "$RF" "$half_sha"
  if git -C "$ROOT" rev-parse -q --verify HEAD >/dev/null 2>&1; then
    expect 0 "the release floor accepts this checkout's HEAD" floor "$ROOT" HEAD
  fi
  grep -qF 'ruum_release_floor_ok "$STG_ROOT" "$sha"' "$STG/deploy.sh" && ok "deploy.sh checks the release floor" || bad "deploy.sh does not check the release floor"
fi

# The rollback rule (Kimi review of O-25, finding 2): a plain --rollback goes only to the previous
# release; an older one needs --rollback-older.
echo "== deploy.sh rollback rule (Kimi review of O-25)"
rb() { bash -c ". '$STG/ops/release-floor.sh' && ruum_rollback_target_ok \"\$1\" \"\$2\" \"\$3\"" _ "$@"; }
P1=1111111111111111111111111111111111111111
P2=2222222222222222222222222222222222222222
expect 0 "a rollback to the previous release passes" rb "$P1" "$P1" 0
expect 1 "a rollback two releases back is refused without --rollback-older" rb "$P2" "$P1" 0
expect 1 "a rollback is refused when no previous release is recorded" rb "$P1" "" 0
expect 0 "--rollback-older allows an older release" rb "$P2" "$P1" 1
grep -qF 'RUUM_ROLLBACK_OLDER_WARNING' "$STG/deploy.sh" && grep -qF 'RUUM_ROLLBACK_OLDER_WARNING' "$STG/ops/deploy-chart.sh" &&
  ok "deploy.sh and deploy-chart.sh print the warning for --rollback-older" || bad "no warning for --rollback-older"
grep -qF 'ruum_rollback_target_ok "$commit" "$previous"' "$STG/ops/deploy-chart.sh" &&
  ok "deploy-chart.sh checks the rollback rule against ruum-release, under the lock" || bad "deploy-chart.sh does not check the rollback rule"
grep -qF '1) expect+=(--rollback)' "$STG/deploy.sh" &&
  ok "deploy.sh passes --rollback to deploy-chart.sh" || bad "deploy.sh does not pass --rollback on"
grep -qF '"${expect[@]}"' "$STG/deploy.sh" && ok "deploy.sh passes the live release it checked (--expect-deployed)" || bad "deploy.sh does not pass --expect-deployed"
# Kimi review of O-34, finding 1: the controller refuses rollback older, so deploy.sh never asks
# for it; it stops on the Mac and names the admin path.
grep -vE '^[[:space:]]*#' "$STG/deploy.sh" | grep -qF 'expect+=(--rollback-older)' &&
  bad "deploy.sh still asks the controller for --rollback-older" || ok "deploy.sh never asks the controller for --rollback-older"
grep -qF 'Going back past the previous release' "$STG/deploy.sh" && grep -qF '### Going back past the previous release' "$STG/README.md" &&
  ok "deploy.sh names the admin path of --rollback-older" || bad "deploy.sh does not name the admin path of --rollback-older"

# The deploy lock (Kimi review of O-25, finding 3), with a fake kubectl that keeps the Lease in a
# file and refuses a create of an existing Lease and a replace with an old resourceVersion, as
# the API server does.
echo "== deploy lock (Lease ruum/ruum-deploy)"
FK="$TMP/fakekube"
mkdir -p "$FK/bin"
cat >"$FK/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
f="$FAKE_LEASE"
case "$*" in
  "-n ruum create -f -")
    in="$(cat)"
    [[ -s "$f" ]] && { echo 'Error from server (AlreadyExists): leases.coordination.k8s.io "ruum-deploy" already exists' >&2; exit 1; }
    jq '.metadata.resourceVersion = "1"' <<<"$in" >"$f" ;;
  "-n ruum get lease ruum-deploy -o json")
    [[ -s "$f" ]] || { echo 'Error from server (NotFound)' >&2; exit 1; }
    cat "$f" ;;
  "-n ruum replace -f -")
    in="$(cat)"
    [[ -s "$f" ]] || { echo 'Error from server (NotFound)' >&2; exit 1; }
    [[ "$(jq -r .metadata.resourceVersion <<<"$in")" == "$(jq -r .metadata.resourceVersion "$f")" ]] ||
      { echo 'Error from server (Conflict): the object has been modified' >&2; exit 1; }
    jq --arg rv "$(( $(jq -r .metadata.resourceVersion "$f") + 1 ))" '.metadata.resourceVersion = $rv' <<<"$in" >"$f" ;;
  *) echo "fake kubectl: unexpected $*" >&2; exit 3 ;;
esac
FAKE
chmod +x "$FK/bin/kubectl"
lk() { PATH="$FK/bin:$PATH" FAKE_LEASE="$FK/lease.json" bash -c ". '$STG/ops/deploy-lock.sh' && \"\$@\"" _ "$@"; }
expect 0 "deploy A takes the free lock" lk ruum_lock_acquire deploy-a
expect 1 "deploy B is refused while A holds the lock" lk ruum_lock_acquire deploy-b
grep -q 'deploy-a' "$TMP/out" && ok "the refusal names the holder" || bad "the refusal does not name the holder"
expect 0 "A renews its lock between the steps" lk ruum_lock_renew deploy-a
expect 1 "B cannot renew a lock that A holds" lk ruum_lock_renew deploy-b
expect 0 "B's release leaves A's lock alone" lk ruum_lock_release deploy-b
[[ "$(jq -r .spec.holderIdentity "$FK/lease.json")" == deploy-a ]] && ok "A still holds the lock after B's release" || bad "B's release removed A's lock"
expect 0 "A releases the lock" lk ruum_lock_release deploy-a
expect 0 "B takes the released lock" lk ruum_lock_acquire deploy-b
expect 1 "A, which lost the lock, cannot renew it (it stops before its next step)" lk ruum_lock_renew deploy-a
# An expired lock (its holder died): taken over with a compare-and-swap.
jq '.spec.renewTime = "2020-01-01T00:00:00.000000Z" | .spec.acquireTime = "2020-01-01T00:00:00.000000Z"' "$FK/lease.json" >"$FK/l" && mv "$FK/l" "$FK/lease.json"
expect 0 "C takes over an expired lock" lk ruum_lock_acquire deploy-c
expect 1 "B, whose lock expired, cannot renew it" lk ruum_lock_renew deploy-b
dcl() { grep -nF -- "$1" "$dc" | head -1 | cut -d: -f1; }
la="$(dcl 'ruum_lock_acquire "$holder"')" lr="$(dcl 'configmap ruum-release -o jsonpath='"'"'{.data.commit}'"'"' 2>/dev/null')"
lb="$(dcl 'if [[ $backup == 1 ]]')" lj="$(dcl 'kubectl -n ruum create -f "$tmp/job.yaml"')" lh="$(grep -nE '^[[:space:]]*helm upgrade' "$dc" | head -1 | cut -d: -f1)"
[[ -n "$la" && -n "$lr" && -n "$lb" && -n "$lj" && -n "$lh" && "$la" -lt "$lr" && "$lr" -lt "$lb" && "$lb" -lt "$lj" && "$lj" -lt "$lh" ]] &&
  ok "deploy-chart.sh takes the lock before it reads the live release, the backup, the migration step and helm upgrade" ||
  bad "deploy-chart.sh: the lock does not cover read, backup, migration and rollout ($la $lr $lb $lj $lh)"
lw="$(grep -nF 'ruum_lock_renew "$holder" || die "lost the deploy lock after the migration step' "$dc" | cut -d: -f1)"
[[ -n "$lw" && "$lw" -gt "$lj" && "$lw" -lt "$lh" ]] && ok "deploy-chart.sh renews the lock before helm upgrade and stops when it lost it" || bad "deploy-chart.sh does not renew the lock before helm upgrade"
grep -qF 'another deploy ran in between' "$dc" && ok "deploy-chart.sh refuses when the live release changed since deploy.sh checked it" || bad "deploy-chart.sh does not compare the live release"
grep -qE '^trap cleanup EXIT' "$dc" && grep -qF 'ruum_lock_release "$holder"' "$dc" && ok "deploy-chart.sh releases the lock on exit" || bad "deploy-chart.sh does not release the lock"

# The deploy controller (backlog O-34, decision 0008-2): deploy.sh writes a release request, the
# controller checks and runs it. Without a cluster: fake kubectl binaries.
echo "== release requests (ops/release-request.sh, O-34)"
rr="$STG/ops/release-request.sh"
expect 0 "release-request.sh builds a request" bash "$rr" "$C" "$SV" "$ED" --expect-deployed "$C" --rollback --acme zerossl --acme-email ops+stg@example.com --validate-only
cp "$TMP/out" "$TMP/request.json"
jq -e --arg c "$C" --arg s "$SV" --arg e "$ED" '.metadata.namespace == "ruum-deploy" and .metadata.labels["ruum.space/release-request"] == "true"
  and .data == { commit: $c, server: $s, edge: $e, expectDeployed: $c, rollback: "previous", acme: "zerossl", acmeEmail: "ops+stg@example.com" }' \
  "$TMP/request.json" >/dev/null && ok "the request holds only the commit, the digests, the live commit, the rollback mode and the ACME issuer" ||
  bad "the release request: $(cat "$TMP/request.json")"
expect 0 "release-request.sh: --rollback-older is the mode older" bash "$rr" "$C" "$SV" "$ED" --expect-deployed "$C" --rollback-older --validate-only
jq -e '.data.rollback == "older"' "$TMP/out" >/dev/null && ok "rollback older" || bad "rollback older: $(cat "$TMP/out")"
expect 1 "release-request.sh refuses a server image from another registry" bash "$rr" "$C" "evil.example/nemecec/ruum-server@sha256:$(printf '%064d' 0)" "$ED" --expect-deployed none --validate-only
expect 1 "release-request.sh refuses the edge image in the server slot" bash "$rr" "$C" "$ED" "$ED" --expect-deployed none --validate-only
expect 1 "release-request.sh refuses a short commit" bash "$rr" 0123456 "$SV" "$ED" --expect-deployed none --validate-only
expect 1 "release-request.sh refuses a rollback without a live release" bash "$rr" "$C" "$SV" "$ED" --expect-deployed none --rollback --validate-only
expect 1 "release-request.sh refuses production Let's Encrypt" bash "$rr" "$C" "$SV" "$ED" --expect-deployed none --acme letsencrypt --validate-only
expect 1 "release-request.sh refuses an email with a comma" bash "$rr" "$C" "$SV" "$ED" --expect-deployed none --acme zerossl --acme-email "a@b.io,x=y" --validate-only
FR="$TMP/fakereq"
mkdir -p "$FR/bin"
cat >"$FR/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
# A fake API server for one release request: the controller "takes" it on the second read and
# writes FAKE_PHASE (or never, when FAKE_PHASE is empty).
case "$*" in
  "-n ruum-deploy create -f -") cat >"$FAKE_DIR/req.json"; echo 0 >"$FAKE_DIR/reads" ;;
  "-n ruum-deploy get configmap "*" -o json")
    [[ "$*" == *" $(jq -r .metadata.name "$FAKE_DIR/req.json") "* ]] || { echo "NotFound" >&2; exit 1; }
    n=$(( $(cat "$FAKE_DIR/reads") + 1 )); echo "$n" >"$FAKE_DIR/reads"
    if [[ $n -lt 2 || -z "$FAKE_PHASE" ]]; then cat "$FAKE_DIR/req.json"; exit 0; fi
    jq --arg p "$FAKE_PHASE" '.metadata.annotations = { "ruum.space/phase": $p }
      | .data.log = "checks passed\n==> rolling update" | .data.status = (if $p == "Succeeded" then "deployed" else "older than the live release" end)' "$FAKE_DIR/req.json" ;;
  *) echo "fake kubectl: unexpected $*" >&2; exit 3 ;;
esac
FAKE
chmod +x "$FR/bin/kubectl"
req() { PATH="$FR/bin:$PATH" FAKE_DIR="$FR" RUUM_RELEASE_POLL_SECONDS=0 bash "$rr" "$C" "$SV" "$ED" --expect-deployed none "$@"; }
FAKE_PHASE=Succeeded expect 0 "release-request.sh succeeds when the controller deployed the request" req
grep -qF '==> rolling update' "$TMP/out" && ok "release-request.sh prints the controller's output" || bad "release-request.sh output: $(cat "$TMP/out")"
FAKE_PHASE=Refused expect 1 "release-request.sh fails when the controller refused the request" req
grep -qF 'refused the request: older than the live release' "$TMP/out" && ok "release-request.sh prints the refusal" || bad "release-request.sh refusal: $(cat "$TMP/out")"
FAKE_PHASE=Failed expect 1 "release-request.sh fails when the deploy failed" req
FAKE_PHASE='' RUUM_RELEASE_CLAIM_SECONDS=0 expect 1 "release-request.sh gives up when the controller does not take the request" req
grep -qF 'did not take the request' "$TMP/out" && ok "release-request.sh says the controller did not take it" || bad "release-request.sh timeout: $(cat "$TMP/out")"
grep -qF 'KUBECONFIG="$WORK/deployer.kubeconfig" bash "$HERE/ops/release-request.sh"' "$STG/steps.sh" &&
  ok "steps.sh deploy writes the request with the deployer kubeconfig" || bad "steps.sh deploy does not use release-request.sh with the deployer kubeconfig"
grep -qF 'deploy-chart.sh' "$STG/steps.sh" && bad "steps.sh still runs deploy-chart.sh on the Mac" || ok "steps.sh no longer runs deploy-chart.sh (the controller does)"
grep -qE 'stg_run rw deploy .*--backup|backup=\(--backup\)' "$STG/deploy.sh" && bad "deploy.sh still decides the backup" || ok "deploy.sh leaves the backup to the controller"
grep -qF 'stg_run rw platform --controller "$controller"' "$STG/secrets-push.sh" && grep -qF 'merge-base --is-ancestor "$controller" origin/main' "$STG/secrets-push.sh" &&
  ok "the platform step installs the controller of a commit of main" || bad "secrets-push.sh does not pass a controller commit of main"
grep -qF 'cosign_verify_provenance "$DEPLOY_CONTROLLER_IMAGE"' "$STG/k8s/apply.sh" && grep -qF 'bash "$STG/ops/rbac-check.sh" live' "$STG/k8s/apply.sh" &&
  ok "apply.sh checks the controller's provenance and the live rights" || bad "apply.sh skips the controller's provenance or the live rights check"

# Review of O-34, change 2: status.sh prints only checked values of the requests (the deployer
# writes them); an escape sequence never reaches the admin's terminal.
FS="$TMP/fakestatus"
mkdir -p "$FS/bin"
ESC=$'\033'
jq -n --arg esc "$ESC" --arg c "$C" '{ items: [
  { metadata: { name: "release-good", creationTimestamp: "2026-11-13T10:00:00Z", annotations: { "ruum.space/phase": "Succeeded" } }, data: { commit: $c } },
  { metadata: { name: "release-evil", creationTimestamp: "2026-11-13T11:00:00Z", annotations: { "ruum.space/phase": ("Running" + $esc + "]52;c;ZXZpbA==" + $esc + "\\") } },
    data: { commit: ($esc + "]0;owned" + $esc + "\\" + $c) } },
  { metadata: { name: "release-new", creationTimestamp: "2026-11-13T12:00:00Z" }, data: { commit: "abc" } } ] }' >"$FS/list.json"
cat >"$FS/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
[[ "$*" == *"-n ruum-deploy get configmaps -l ruum.space/release-request=true -o json"* ]] || { echo "fake kubectl: unexpected $*" >&2; exit 3; }
cat "$FAKE_LIST"
FAKE
chmod +x "$FS/bin/kubectl"
echo x >"$FS/kubeconfig"
PATH="$FS/bin:$PATH" FAKE_LIST="$FS/list.json" WORK="$FS" KUBECONFIG_FILE="$FS/kubeconfig" bash "$STG/ops/status-steps.sh" --requests >"$FS/out" 2>&1
if LC_ALL=C grep -q "$ESC" "$FS/out"; then bad "status.sh passes an escape sequence of a request to the terminal"
elif [[ "$(cat "$FS/out")" == "release-good Succeeded $C"$'\n'"release-evil ? ?"$'\n'"release-new new ?" ]]; then
  ok "status.sh prints only checked values of a release request (an ESC in its commit or phase shows as ?)"
else bad "status.sh requests: $(LC_ALL=C cat -v "$FS/out")"; fi
grep -qF 'ruum_request_rows "${kc[@]}" | tail -5' "$STG/ops/status-steps.sh" && ! grep -qF 'COMMIT:.data.commit' "$STG/ops/status-steps.sh" &&
  ok "the status report uses the checked request rows" || bad "the status report prints raw request values"

# Review of O-34, change 3: no platform step while a deploy runs, unless the admin says so.
ap="$STG/k8s/apply.sh"
lg="$(grep -nF 'elif why="$(running_deploy)"; then' "$ap" | cut -d: -f1)"
lh="$(grep -nE '^helmfile ' "$ap" | head -1 | cut -d: -f1)"
lns="$(grep -nF 'k apply -f "$HERE/manifests/namespaces.yaml"' "$ap" | cut -d: -f1)"
[[ -n "$lg" && -n "$lh" && -n "$lns" && "$lg" -lt "$lns" && "$lg" -lt "$lh" ]] &&
  ok "apply.sh checks for a running deploy before it changes anything" || bad "apply.sh does not check for a running deploy before helmfile ($lg $lns $lh)"
grep -qF 'ruum_lock_expiry "$lease"' "$ap" && grep -qF 'select(.metadata.annotations["ruum.space/phase"] == "Running")' "$ap" &&
  ok "apply.sh looks at the deploy lock and at Running requests" || bad "apply.sh does not look at the deploy lock and the Running requests"
grep -qF 'RUUM_APPLY_IGNORE_RUNNING_DEPLOY:-}" == yes' "$ap" && grep -qF -- '--ignore-running-deploy) ignore_running=yes' "$STG/steps.sh" &&
  grep -qF 'RUUM_APPLY_IGNORE_RUNNING_DEPLOY="$ignore_running"' "$STG/steps.sh" &&
  ok "the admin can override the running-deploy check (steps.sh platform --ignore-running-deploy)" || bad "no override of the running-deploy check"
# The check itself, with a fake kubectl: a held lock, a Running request, an old Running request.
FG="$TMP/fakeguard"
mkdir -p "$FG/bin"
cat >"$FG/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
case "$*" in
  "-n ruum get lease ruum-deploy -o json") [[ -s "$FAKE_DIR/lease.json" ]] && cat "$FAKE_DIR/lease.json" || exit 1 ;;
  "-n ruum-deploy get configmaps -l ruum.space/release-request=true -o json") cat "$FAKE_DIR/list.json" ;;
  *) echo "fake kubectl: unexpected $*" >&2; exit 3 ;;
esac
FAKE
chmod +x "$FG/bin/kubectl"
# running_deploy, cut out of apply.sh, with the lock helpers.
awk '/^running_deploy\(\) \{/ {on=1} on {print} on && /^}/ {exit}' "$ap" >"$FG/guard.sh"
guard() { PATH="$FG/bin:$PATH" FAKE_DIR="$FG" bash -c "k() { kubectl \"\$@\"; }; . '$STG/ops/deploy-lock.sh'; . '$FG/guard.sh'; running_deploy"; }
now_iso() { date -u -d "@$1" +%Y-%m-%dT%H:%M:%S.000000Z 2>/dev/null || date -u -r "$1" +%Y-%m-%dT%H:%M:%S.000000Z; }
t_now=$(date -u +%s)
: >"$FG/lease.json"; echo '{"items":[]}' >"$FG/list.json"
expect 1 "the running-deploy check passes with no lock and no request" guard
jq -n --arg r "$(now_iso "$t_now")" '{ spec: { holderIdentity: "deploy-chart@deploy-controller-x", leaseDurationSeconds: 1800, renewTime: $r } }' >"$FG/lease.json"
expect 0 "the running-deploy check stops on a held deploy lock" guard
jq -n --arg r "$(now_iso $(( t_now - 3600 )))" '{ spec: { holderIdentity: "old", leaseDurationSeconds: 1800, renewTime: $r } }' >"$FG/lease.json"
expect 1 "the running-deploy check ignores an expired deploy lock" guard
jq -n --arg c "$(now_iso $(( t_now - 120 )) | sed 's/\.000000//')" '{ items: [ { metadata: { name: "release-x", creationTimestamp: $c, annotations: { "ruum.space/phase": "Running" } } } ] }' >"$FG/list.json"
expect 0 "the running-deploy check stops on a Running request" guard
jq -n --arg c "$(now_iso $(( t_now - 7200 )) | sed 's/\.000000//')" '{ items: [ { metadata: { name: "release-x", creationTimestamp: $c, annotations: { "ruum.space/phase": "Running" } } } ] }' >"$FG/list.json"
expect 1 "the running-deploy check ignores a Running request older than one deploy (a forged one never blocks for long)" guard

# Review of O-34, change 4: deploy.sh warns when the target's chart is not the controller's.
grep -qF 'stg_run ro status --controller-commit' "$STG/deploy.sh" && grep -qF 'ruum_chart_drift "$STG_ROOT" "$controller" "$sha"' "$STG/deploy.sh" &&
  ok "deploy.sh compares the target's chart with the deploy controller's" || bad "deploy.sh does not compare the chart with the controller's"
grep -qF -- '--controller-commit' "$STG/ops/status-steps.sh" && grep -qF 'ruum\.space/commit' "$STG/ops/status-steps.sh" &&
  ok "status-steps.sh reads the controller's commit" || bad "status-steps.sh cannot read the controller's commit"
for f in $(bash -c ". '$STG/ops/release-floor.sh'; printf '%s\n' \"\${RUUM_CONTROLLER_DEPLOY_PATHS[@]}\""); do
  grep -qF "$f" "$ROOT/deploy/images/ruum-deploy-controller.Dockerfile" || bad "the controller image lacks $f (RUUM_CONTROLLER_DEPLOY_PATHS)"
done
if command -v git >/dev/null; then
  CD="$TMP/drift"
  mkdir -p "$CD/deploy/staging/charts/ruum/templates" "$CD/deploy/staging/ops" "$CD/crates"
  git -C "$CD" init -q && git -C "$CD" config user.email t@example.invalid && git -C "$CD" config user.name t
  echo a >"$CD/deploy/staging/charts/ruum/templates/x.yaml" && echo s >"$CD/deploy/staging/ops/deploy-chart.sh" && git -C "$CD" add -A && git -C "$CD" commit -qm c1
  c1="$(git -C "$CD" rev-parse HEAD)"
  echo code >"$CD/crates/lib.rs" && echo o >"$CD/deploy/staging/ops/other.sh" && git -C "$CD" add -A && git -C "$CD" commit -qm c2
  c2="$(git -C "$CD" rev-parse HEAD)"
  echo b >"$CD/deploy/staging/charts/ruum/templates/x.yaml" && git -C "$CD" add -A && git -C "$CD" commit -qm c3
  c3="$(git -C "$CD" rev-parse HEAD)"
  drift() { bash -c ". '$STG/ops/release-floor.sh' && ruum_chart_drift \"\$@\"" _ "$@"; }
  [[ -z "$(drift "$CD" "$c1" "$c2")" ]] && ok "no chart drift when only code and other scripts changed" || bad "chart drift for a code change: $(drift "$CD" "$c1" "$c2")"
  [[ "$(drift "$CD" "$c1" "$c3")" == deploy/staging/charts/ruum/templates/x.yaml ]] && ok "chart drift names a chart change after the controller's commit" || bad "chart drift: $(drift "$CD" "$c1" "$c3")"
  [[ "$(drift "$CD" "$c3" "$c1")" == deploy/staging/charts/ruum/templates/x.yaml ]] && ok "chart drift names the chart of a rollback target older than the controller's" || bad "chart drift (rollback): $(drift "$CD" "$c3" "$c1")"
fi

echo "== observer static completeness (no Helm required)"
# Expand only the fixed namespace loop in this template; no chart tool or cluster is needed.
for template in observer deployer; do
  echo '---' >>"$TMP/observer-static.yaml"
  awk '
    index($0, "{{- range ") == 1 { loop=1; next }
    index($0, "{{- end ") == 1 { loop=0; next }
    !loop { print }
  ' "$STG/charts/platform/templates/$template-rbac.yaml" >>"$TMP/observer-static.yaml"
  for ns in ruum edge ruum-deploy; do
    awk -v ns="$ns" '
      index($0, "{{- range ") == 1 { loop=1; next }
      index($0, "{{- end ") == 1 { loop=0; next }
      loop { gsub(/\{\{ \. \}\}/, ns); print }
    ' "$STG/charts/platform/templates/$template-rbac.yaml" >>"$TMP/observer-static.yaml"
  done
done
rc="$STG/ops/rbac-check.sh"
expect 0 "static observer fixture has complete rights" bash "$rc" static "$TMP/observer-static.yaml"
for ns in ruum edge ruum-deploy; do
  for mutation in empty missing-rule missing-verb missing-log named-only; do
    awk -v ns="$ns" -v mutation="$mutation" '
      /^---/ { role=0; observer=0; target=0 }
      /^kind: Role$/ { role=1 }
      /^  name: observer$/ { observer=1 }
      /^  namespace:/ { target=role && observer && $2 == ns }
      target && /^rules:/ && mutation == "empty" { print "rules: []"; next }
      target && /^  - \{ apiGroups:/ {
        if (mutation == "empty") next
        if (mutation == "missing-rule" && /resources: \[jobs\]/) next
        if (mutation == "missing-log" && /resources: \[pods\/log\]/) next
        if (mutation == "missing-verb" && /resources: \[jobs\]/) sub(/get, list, watch/, "get, list")
        if (mutation == "named-only" && /resources: \[pods\/log\]/) sub(/verbs:/, "resourceNames: [one-pod], verbs:")
      }
      { print }
    ' "$TMP/observer-static.yaml" >"$TMP/observer-incomplete.yaml"
    expect 1 "static check refuses $mutation in observer Role $ns" bash "$rc" static "$TMP/observer-incomplete.yaml"
  done
done

echo "== live rights check (ops/rbac-check.sh live, a fake kubectl)"
FA="$TMP/fakeauth"
mkdir -p "$FA/bin"
cat >"$FA/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
# kubectl auth can-i VERB RESOURCE [--subresource S] (-n NS | --all-namespaces) --as AS: yes when
# the line "AS NS VERB RESOURCE SUB" (or "group:GROUP NS VERB RESOURCE SUB") is in $FAKE_ALLOW.
case "$*" in
  'get ns -o json') cat "$FAKE_NAMESPACES"; exit ;;
  'get clusterrolebindings -o json') cat "$FAKE_BINDINGS"; exit ;;
esac
# kubectl -n NS patch secret NAME ... --as AS (a server-side dry run): refused (Forbidden) unless
# "AS NS patch secrets -" is in $FAKE_ALLOW.
if [[ "${1:-} ${3:-} ${4:-}" == "-n patch secret" ]]; then
  pns="$2" pas=""
  shift 4
  while [[ $# -gt 0 ]]; do
    case "$1" in --as) pas="$2"; shift 2 ;; *) shift ;; esac
  done
  echo "$pas $pns patch secrets -" >>"$FAKE_QUERIES"
  if grep -qxF "$pas $pns patch secrets -" "$FAKE_ALLOW"; then echo "secret/ruum-i-0"; exit 0; fi
  echo "Error from server (Forbidden): secrets \"ruum-i-0\" is forbidden: User \"$pas\" cannot patch resource \"secrets\""
  exit 1
fi
[[ "$1 $2" == "auth can-i" ]] || { echo "fake kubectl: unexpected $*" >&2; exit 3; }
verb="$3" res="" sub="-" ns="-" as="" groups=" " output="table"
if [[ "$verb" == --list ]]; then shift 3; else res="$4"; shift 4; fi
while [[ $# -gt 0 ]]; do
  case "$1" in
    -o) output="$2"; shift 2 ;;
    --subresource) sub="$2"; shift 2 ;;
    -n) ns="$2"; shift 2 ;;
    --all-namespaces) ns="*"; shift ;;
    --as) as="$2"; shift 2 ;;
    --as-group) groups="$groups$2 "; shift 2 ;;
    *) echo "fake kubectl: unexpected $1" >&2; exit 3 ;;
  esac
done
account_ns="${as#system:serviceaccount:}"
account_ns="${account_ns%%:*}"
for group in system:serviceaccounts "system:serviceaccounts:$account_ns" system:authenticated; do
  [[ "$groups" == *" $group "* ]] || { echo "missing impersonation group $group"; exit 3; }
done
echo "$as $ns $verb $res $sub" >>"$FAKE_QUERIES"
if [[ "$verb" == --list ]]; then
  if [[ "${FAKE_FORMAT:-table}" == table && "$output" == json ]]; then
    echo "error: unknown shorthand flag: 'o' in -o" >&2; exit 1
  fi
  case "${FAKE_LIST_MODE:-}" in
    error) echo 'review unavailable' >&2; exit 1 ;;
    malformed) echo '{bad json'; exit 0 ;;
    incomplete) echo '{"status":{"incomplete":true,"resourceRules":[],"nonResourceRules":[]}}'; exit 0 ;;
    warning) echo 'Warning: the list may be incomplete' ;;
  esac
  if [[ -n "${FAKE_TABLE_DIR:-}" && "$as" == system:serviceaccount:ruum:deployer ]]; then
    case "$ns" in
      ruum|ruum-deploy) cat "$FAKE_TABLE_DIR/can-i-list-deployer-$ns.txt"; exit ;;
    esac
  fi
  # Model each direct/group grant, with * denoting cluster scope. Named resources
  # use resource/name while SUB separately denotes a real subresource. The fake
  # kubeconfig defaults to ruum when -n is omitted, as real kubectl can do.
  rules="$(jq -Rn --arg as "$as" --arg groups "$groups" --arg ns "$ns" '
    [inputs | split(" ") | . as $g |
      select($g[0]==$as or (($g[0]|startswith("group:")) and
        (($groups|split(" ")|index($g[0]|ltrimstr("group:"))) != null))) |
      select(.[1]==(if $ns=="-" then "ruum" else $ns end) or .[1]=="*") |
      .[2] as $verb | .[3] as $res | .[4] as $sub |
      if ($res|startswith("/")) then {nonResourceURLs:[$res],verbs:[$verb]}
      else ($res|split("/")) as $named | ($named[0]|split(".")) as $parts |
        {apiGroups:[($parts[1:]|join("."))], resources:[$parts[0]+(if $sub=="-" then "" else "/"+$sub end)],
         resourceNames:$named[1:],verbs:[$verb]} end]
  ' "$FAKE_ALLOW")" || exit 3
  if [[ "${FAKE_FORMAT:-table}" == json ]]; then
    jq -n --argjson rules "$rules" '{status:{incomplete:false,resourceRules:[$rules[]|select(.resources)],nonResourceRules:[$rules[]|select(.nonResourceURLs)]}}'
  else
    printf '%-64s%-44s%-32s%s\n' Resources 'Non-Resource URLs' 'Resource Names' Verbs
    jq -r '.[] | [(if .resources then .resources[0]+(if .apiGroups[0]=="" then "" else "."+.apiGroups[0] end) else "" end),
      "["+((.nonResourceURLs // [])|join(" "))+"]", "["+((.resourceNames // [])|join(" "))+"]", "["+(.verbs|join(" "))+"]"] | .[0] + (" " * (64 - (.[0]|length))) + .[1] + (" " * (44 - (.[1]|length))) + .[2] + (" " * (32 - (.[2]|length))) + .[3]' <<<"$rules"
  fi
  exit
fi

allow=$'\n'"$(<"$FAKE_ALLOW")"$'\n'
if [[ "$allow" == *$'\n'"$as $ns $verb $res $sub"$'\n'* ]]; then echo yes; exit 0; fi
for group in $groups; do
  if [[ "$allow" == *$'\n'"group:$group $ns $verb $res $sub"$'\n'* ]]; then echo yes; exit 0; fi
done
echo no
exit 1
FAKE
chmod +x "$FA/bin/kubectl"
D=system:serviceaccount:ruum:deployer K=system:serviceaccount:ruum-deploy:deploy-controller
printf '%s\n' "$D ruum-deploy create configmaps -" "$D ruum get configmaps/ruum-release -" \
  "$K ruum create jobs.batch -" "$K ruum update leases.coordination.k8s.io/ruum-deploy -" "$K ruum patch deployments.apps -" \
  "$K edge patch daemonsets.apps -" "$K data create backups.postgresql.cnpg.io -" "$K ruum-deploy update configmaps -" >"$FA/allow"
# The runtime driver's Role in ruum-apps (I6-1, charts/platform runtime-rbac.yaml).
R=system:serviceaccount:ruum:ruum-server
for verb in create get list delete; do echo "$R ruum-apps $verb pods -" >>"$FA/allow"; done
echo "$R ruum-apps get pods log" >>"$FA/allow"
for verb in create get list update delete; do echo "$R ruum-apps $verb configmaps -" >>"$FA/allow"; done
echo "$R * create tokenreviews.authentication.k8s.io -" >>"$FA/allow"
# The Kubernetes builder's Role in ruum-builds (card I6-13, charts/platform builder-rbac.yaml).
for verb in create get list delete; do echo "$R ruum-builds $verb pods -" >>"$FA/allow"; done
echo "$R ruum-builds get pods log" >>"$FA/allow"
O=system:serviceaccount:ruum:observer
for ns in ruum edge ruum-deploy; do
  for resource in pods events events.events.k8s.io deployments.apps daemonsets.apps replicasets.apps jobs.batch; do
    for verb in get list watch; do
      echo "$O $ns $verb $resource -" >>"$FA/allow"
    done
  done
  echo "$O $ns get pods log" >>"$FA/allow"
done
# All remaining grants in the deployer template, independently enumerated.
for ns in ruum edge ruum-deploy; do
  case "$ns" in
    ruum) resources="pods services events deployments.apps replicasets.apps daemonsets.apps jobs.batch" ;;
    edge) resources="pods events daemonsets.apps" ;;
    ruum-deploy) resources="configmaps pods events deployments.apps replicasets.apps" ;;
  esac
  for resource in $resources; do
    for verb in get list watch; do echo "$D $ns $verb $resource -" >>"$FA/allow"; done
  done
done
echo "$D ruum get leases.coordination.k8s.io/ruum-deploy -" >>"$FA/allow"
# Default authenticated grants are cluster-wide and apply to both identities.
for resource in selfsubjectaccessreviews.authorization.k8s.io selfsubjectrulesreviews.authorization.k8s.io selfsubjectreviews.authentication.k8s.io; do
  echo "group:system:authenticated * create $resource -" >>"$FA/allow"
done
for url in /api '/api/*' /apis '/apis/*' /healthz /livez /readyz /version /version/ /openapi '/openapi/*'; do
  echo "group:system:authenticated * get $url -" >>"$FA/allow"
done
printf '%s\n' '{"items":[{"metadata":{"name":"ruum"}},{"metadata":{"name":"edge"}},{"metadata":{"name":"ruum-deploy"}},{"metadata":{"name":"data"}},{"metadata":{"name":"auth"}},{"metadata":{"name":"new-tenant"}}]}' >"$FA/namespaces"
# Standard ServiceAccount grants also apply to both identities in every namespace.
for verb in get list watch; do
  echo "group:system:serviceaccounts * $verb clustertrustbundles.certificates.k8s.io -" >>"$FA/allow"
done
for url in /.well-known/openid-configuration /.well-known/openid-configuration/ /openid/v1/jwks /openid/v1/jwks/; do
  echo "group:system:serviceaccounts * get $url -" >>"$FA/allow"
done
jq -n '{items:(["system:basic-user", "system:discovery", "system:public-info-viewer",
  "system:cluster-trust-bundle-discovery", "system:service-account-issuer-discovery"] | map(. as $name |
  {metadata:{name:$name}, roleRef:{apiGroup:"rbac.authorization.k8s.io",kind:"ClusterRole",name:$name},
   subjects:((if $name == "system:public-info-viewer" then ["system:authenticated","system:unauthenticated"]
     elif $name == "system:basic-user" or $name == "system:discovery" then ["system:authenticated"]
     else ["system:serviceaccounts"] end) | map({kind:"Group",name:.}))}))}' >"$FA/bindings"
cp "$FA/bindings" "$FA/standard-bindings"
livecheck() (
  # Source the fake in a subshell to avoid an executable launch for every matrix entry.
  # The function is exported only to this check; no real kubectl can be reached.
  # shellcheck disable=SC1090 # generated fake above
  kubectl() ( source "$FAKE_KUBECTL" "$@"; )
  export -f kubectl
  FAKE_TABLE_DIR="${FAKE_TABLE_DIR:-}" FAKE_LIST_MODE="${FAKE_LIST_MODE:-}" FAKE_FORMAT="${FAKE_FORMAT:-table}" FAKE_KUBECTL="$FA/bin/kubectl" FAKE_NAMESPACES="$FA/namespaces" FAKE_BINDINGS="$FA/bindings" \
    FAKE_QUERIES="$FA/queries" PATH="$FA/bin:$PATH" FAKE_ALLOW="$1" bash "$STG/ops/rbac-check.sh" live
)
expect 0 "the live check passes when the deployer may only write release requests" livecheck "$FA/allow"
cp "$FA/allow" "$FA/allow-runtime-secrets"
echo "$R ruum-apps get secrets -" >>"$FA/allow-runtime-secrets"
expect 1 "the live check fails when the runtime driver may read Secrets" livecheck "$FA/allow-runtime-secrets"
cp "$FA/allow" "$FA/allow-builder-secrets"
echo "$R ruum-builds get secrets -" >>"$FA/allow-builder-secrets"
expect 1 "the live check fails when the builder may read Secrets in ruum-builds (card I6-13)" livecheck "$FA/allow-builder-secrets"
cp "$FA/allow" "$FA/allow-builder-exec"
echo "$R ruum-builds create pods exec" >>"$FA/allow-builder-exec"
expect 1 "the live check fails when the builder may exec into a build pod (card I6-13)" livecheck "$FA/allow-builder-exec"
grep -v "^$R ruum-builds get pods log$" "$FA/allow" >"$FA/allow-builder-nolog"
expect 1 "the live check fails when the builder cannot read build logs (card I6-13)" livecheck "$FA/allow-builder-nolog"
# Kimi run 15, I6-1 finding 1: a patch (or delete) right on Secrets is a read right; S-89: no
# Secret verb at all, create included.
for verb in patch delete create; do
  cp "$FA/allow" "$FA/allow-runtime-$verb"
  echo "$R ruum-apps $verb secrets -" >>"$FA/allow-runtime-$verb"
  expect 1 "the live check fails when the runtime driver may $verb Secrets" livecheck "$FA/allow-runtime-$verb"
done
grep -qxF "$R ruum-apps patch secrets -" "$FA/queries" && ok "the live check tries a no-op patch of a Secret as the runtime driver" || bad "the live check does not try a no-op patch of a Secret"
grep -v "^$R ruum-apps create pods -$" "$FA/allow" >"$FA/allow-runtime-nopods"
expect 1 "the live check fails when the runtime driver cannot make pods" livecheck "$FA/allow-runtime-nopods"
grep -v "tokenreviews" "$FA/allow" >"$FA/allow-runtime-noreview"
expect 1 "the live check fails when the runtime driver cannot create TokenReviews (S-89)" livecheck "$FA/allow-runtime-noreview"
cp "$FA/allow" "$FA/allow-sandbox-pods"
echo "system:serviceaccount:ruum-apps:ruum-sandbox ruum-apps get pods -" >>"$FA/allow-sandbox-pods"
expect 1 "the live check fails when the sandbox account has a right (S-89)" livecheck "$FA/allow-sandbox-pods"
# Every namespace and a no-namespace review must be requested for both accounts.
for identity in "$O" "$D"; do
  for ns in ruum edge ruum-deploy data auth new-tenant -; do
    grep -qxF "$identity $ns --list  -" "$FA/queries" || bad "missing effective review $identity $ns"
  done
done
FAKE_FORMAT=table expect 0 "table-only kubectl audits allowed rights" livecheck "$FA/allow"
FAKE_FORMAT=json expect 0 "JSON reviews remain supported by the normalizer" livecheck "$FA/allow"
# Real kubectl fixtures stay untouched; each output has its own header offsets.
for ns in ruum ruum-deploy; do
  expect 0 "parse real $ns table" jq -Rse -f "$STG/ops/rbac-rules.jq" "$FIX/can-i-list-deployer-$ns.txt"
  cp "$TMP/out" "$FA/parsed-$ns.json"
  expect 0 "real $ns URL and duplicate rows" jq -e '
    any(.[]; .resources == [] and .apiGroups == [] and .nonResourceURLs == ["/api/*"] and .verbs == ["get"]) and
    ([.[] | select(.nonResourceURLs == ["/healthz"])] | length == 2) and
    any(.[]; .resources == ["pods"] and .apiGroups == [""] and .verbs == ["get","list","watch"])
  ' "$FA/parsed-$ns.json"
done
expect 0 "real ruum named resource rows and rule count" jq -e '
  length == 33 and
  any(.[]; .resources == ["configmaps"] and .resourceNames == ["ruum-release"] and .verbs == ["get"]) and
  any(.[]; .resources == ["leases"] and .apiGroups == ["coordination.k8s.io"] and .resourceNames == ["ruum-deploy"] and .verbs == ["get"])
' "$FA/parsed-ruum.json"
expect 0 "real request namespace grants and rule count" jq -e '
  length == 29 and any(.[]; .resources == ["configmaps"] and .apiGroups == [""] and .resourceNames == [] and .verbs == ["create","get","list","watch"])
' "$FA/parsed-ruum-deploy.json"
FAKE_TABLE_DIR="$FIX" expect 0 "live deployer audit accepts both real tables" livecheck "$FA/allow"
mkdir -p "$FA/tables"
cp "$FIX"/can-i-list-deployer-*.txt "$FA/tables/"
# Use the fixture header offsets for the extra grant, too.
# Padding by concatenation: BusyBox awk has no %-*s (Kimi, third O-51 review).
awk 'function pad(s, w) { while (length(s) < w) s = s " "; return s }
  NR == 1 { urls=index($0,"Non-Resource URLs"); names=index($0,"Resource Names"); verbs=index($0,"Verbs") }
  END { print pad("secrets", urls-1) pad("[]", names-urls) pad("[]", verbs-names) "[create]" }
' "$FIX/can-i-list-deployer-ruum.txt" >>"$FA/tables/can-i-list-deployer-ruum.txt"
grep -q '^secrets  *\[\]  *\[\]  *\[create\]$' "$FA/tables/can-i-list-deployer-ruum.txt" || bad "the extra create secrets row was not appended"
# Empty listings must fail, not pass vacuously.
mkdir -p "$FA/empty"
for f in "$FIX"/can-i-list-deployer-*.txt; do head -n 1 "$f" >"$FA/empty/$(basename "$f")"; done
FAKE_TABLE_DIR="$FA/tables" expect 1 "real table plus create secrets fails live audit" livecheck "$FA/allow"
grep -qF 'forbidden effective rules' "$TMP/out" || bad "extra fixture grant must fail the audit, not parsing"
FAKE_TABLE_DIR="$FA/empty" expect 1 "header-only rights listings fail the live audit" livecheck "$FA/allow"
grep -qF 'empty rights listing' "$TMP/out" || bad "a header-only listing must fail as empty, not pass"
expect 0 "all five standard bindings and their rights pass" livecheck "$FA/allow"
for mutation in role-name role-kind role-group binding-name; do
  jq --arg mutation "$mutation" '
    (.items[] | select(.metadata.name == "system:discovery")) |=
      (if $mutation == "role-name" then .roleRef.name = "other-role"
       elif $mutation == "role-kind" then .roleRef.kind = "Role"
       elif $mutation == "role-group" then .roleRef.apiGroup = "other.example"
       else .metadata.name = "other-discovery" end)' "$FA/standard-bindings" >"$FA/bindings"
  expect 1 "standard binding rejects changed $mutation" livecheck "$FA/allow"
  grep -qF "observer has forbidden ClusterRoleBindings" "$TMP/out" || bad "missing binding diagnostic for $mutation"
done
cp "$FA/standard-bindings" "$FA/bindings"
# Exercise the real derivation, including the template loop, with each available awk.
# Source only function definitions; the command dispatch is excluded.
# shellcheck disable=SC2329 # invoked through expect
allowlist_with_awk() (
  case "$1" in
    busybox) awk() { busybox awk "$@"; } ;;
    *) AWK_BINARY="$1"; awk() { "$AWK_BINARY" "$@"; } ;;
  esac
  # Keep the real template path in the extracted definitions.
  # shellcheck disable=SC2016 # literal shell patterns
  sed -e '/^case "${1:-}" in/,$d' \
    -e 's@^  template=.*@  template="$STG/charts/platform/templates/deployer-rbac.yaml"@' "$STG/ops/rbac-check.sh" >"$FA/definitions.sh"
  # shellcheck disable=SC1091 # generated definitions
  source "$FA/definitions.sh"
  effective_allowlist >"$FA/derived-$2" || return 1
  jq -se 'length == 10 and (map(.namespace)|unique) == ["edge","ruum","ruum-deploy"] and
    any(.[]; .namespace == "ruum" and .resourceNames == ["ruum-release"])' "$FA/derived-$2" >/dev/null
)
for awk_impl in /usr/bin/awk gawk mawk busybox; do
  if command -v "$awk_impl" >/dev/null 2>&1; then
    expect 0 "deployer allow-list derives with $awk_impl" allowlist_with_awk "$awk_impl" "${awk_impl##*/}"
  else
    echo "SKIP deployer allow-list with $awk_impl: not installed"
  fi
done

for mode in error malformed incomplete warning; do
  FAKE_LIST_MODE="$mode" expect 1 "effective review fails closed on $mode" livecheck "$FA/allow"
done
FAKE_FORMAT=table FAKE_LIST_MODE=warning expect 1 "table review fails closed on incomplete warning" livecheck "$FA/allow"
for extra in "$O ruum create secrets -" "$O edge get services -" \
  "group:system:authenticated * delete namespaces -" "group:system:authenticated * get /debug -" \
  "$D edge get services -" "$D ruum get configmaps -" "$D ruum get configmaps/other -" \
  "$O ruum update clustertrustbundles.certificates.k8s.io -" "$O ruum get clustertrustbundles.other.io -" \
  "group:system:serviceaccounts * get /openid/v1/jwks/extra -" "group:system:serviceaccounts * post /.well-known/openid-configuration -" \
  "$O ruum get pods.other.io -" "$O ruum * pods -" "$O ruum get *.apps -"; do
  { cat "$FA/allow"; echo "$extra"; } >"$FA/more"
  expect 1 "effective audit refuses $extra" livecheck "$FA/more"
  grep -qF "forbidden effective rules" "$TMP/out" || bad "missing forbidden-rule diagnostic for $extra"
  FAKE_FORMAT=table expect 1 "table effective audit refuses $extra" livecheck "$FA/more"
  grep -qF "forbidden effective rules" "$TMP/out" || bad "missing table forbidden-rule diagnostic for $extra"
done
for extra in "$O ruum list secrets -" "$O edge watch configmaps -" "$O ruum-deploy delete pods -" \
  "$O edge update pods ephemeralcontainers" "$O new-tenant list events.events.k8s.io -"; do
  { cat "$FA/allow"; echo "$extra"; } >"$FA/more"
  expect 1 "observer live regression refuses $extra" livecheck "$FA/more"
done
for group in system:serviceaccounts system:serviceaccounts:ruum system:authenticated; do
  { cat "$FA/allow"; echo "group:$group ruum get secrets -"; } >"$FA/more"
  expect 1 "live check refuses group-only Secret access through $group" livecheck "$FA/more"
done
# A harmless ClusterRole still must not be bound to the observer or its SA groups.
for subject in 'ServiceAccount observer ruum' 'User system:serviceaccount:ruum:observer -' \
  'Group system:serviceaccounts:ruum -' 'Group system:serviceaccounts -' 'Group system:authenticated -'; do
  read -r kind name ns <<<"$subject"
  jq -n --arg kind "$kind" --arg name "$name" --arg ns "$ns" \
    '{items:[{metadata:{name:"unexpected"},subjects:[{kind:$kind,name:$name,namespace:$ns}]}]}' >"$FA/bindings"
  expect 1 "observer rejects ClusterRoleBinding for $subject" livecheck "$FA/allow"
done
echo '{"items":[]}' >"$FA/bindings"
cp "$FA/namespaces" "$FA/namespaces-good"
echo 'not json' >"$FA/namespaces"
expect 1 "live check fails closed on unreadable namespaces" livecheck "$FA/allow"
mv "$FA/namespaces-good" "$FA/namespaces"
echo 'not json' >"$FA/bindings"
expect 1 "live check fails closed on unreadable ClusterRoleBindings" livecheck "$FA/allow"
echo '{"items":[]}' >"$FA/bindings"
for extra in "$D ruum create pods -" "$D ruum create jobs.batch -" "$D ruum get secrets -" "$D ruum get pods log" \
  "$D edge patch daemonsets.apps -" "$D ruum-deploy update configmaps -" "$D ruum update leases.coordination.k8s.io -" \
  "$D auth create pods -" "$D ruum create serviceaccounts token" "$D * create clusterrolebindings.rbac.authorization.k8s.io -" \
  "$K ruum get secrets -" "$K ruum-deploy list secrets -"; do
  { cat "$FA/allow"; echo "$extra"; } >"$FA/more"
  expect 1 "the live check refuses: $extra" livecheck "$FA/more"
done
# Backlog O-50: the deployer may get pods, so the API server answers yes to `can-i get pods/log`
# (kubectl reads that as the pod named log). The check asks for the log subresource instead, so
# that answer does not count; `$D ruum get pods log` above is the real one.
{ cat "$FA/allow"; echo "$D ruum get pods -"; echo "$D ruum get pods/log -"; } >"$FA/more"
expect 0 "the live check reads pod logs as the subresource, not as the pod named log (O-50)" livecheck "$FA/more"
grep -vF "$K ruum create jobs.batch -" "$FA/allow" >"$FA/less"
expect 1 "the live check fails when the controller cannot run the migration Job" livecheck "$FA/less"
grep -vF "$D ruum-deploy create configmaps -" "$FA/allow" >"$FA/less"
expect 1 "the live check fails when the deployer cannot write a request" livecheck "$FA/less"

# O-51: check both denied rights and missing required observer rights in every namespace.
for ns in ruum edge ruum-deploy; do
  for extra in "get secrets -" "get configmaps -" "create pods -" "create pods exec" \
    "create pods attach" "create pods portforward" "patch pods ephemeralcontainers" \
    "create serviceaccounts token" "patch deployments.apps -"; do
    { cat "$FA/allow"; echo "$O $ns $extra"; } >"$FA/more"
    expect 1 "observer live check refuses $ns $extra" livecheck "$FA/more"
  done
  for missing in "get pods -" "get pods log" "list events -" "list events.events.k8s.io -"; do
    grep -vxF "$O $ns $missing" "$FA/allow" >"$FA/less"
    expect 1 "observer live check requires $ns $missing" livecheck "$FA/less"
  done
  grep -vxF "$O $ns get pods log" "$FA/allow" >"$FA/less"
  echo "$O $ns get pods/log -" >>"$FA/less"
  expect 1 "a pod named log does not grant observer logs in $ns" livecheck "$FA/less"
done
{ cat "$FA/allow"; echo "$O data get pods log"; } >"$FA/more"
expect 1 "observer cannot read logs outside its three namespaces" livecheck "$FA/more"
grep -qF 'bash "$STG/ops/deployer-kubeconfig.sh" observer' "$STG/k8s/apply.sh" &&
  ok "platform writes the separate observer kubeconfig" || bad "platform does not write observer kubeconfig"

echo "== the deploy controller image (O-34)"
DF="$ROOT/deploy/images/ruum-deploy-controller.Dockerfile"
grep -qxF "FROM $TOOLS_BASE_IMAGE" "$DF" && ok "the controller image has the tools image's base (TOOLS_BASE_IMAGE, by digest)" ||
  bad "the controller Dockerfile's base is not TOOLS_BASE_IMAGE of versions.env"
grep -qF 'setup.sh kubectl helm cosign' "$DF" && ok "kubectl, helm and cosign come from setup.sh (versions.env, SHA-256)" || bad "the controller image does not use setup.sh"
for f in deploy-chart.sh deploy-lock.sh image-check.sh release-floor.sh; do
  grep -qF "deploy/staging/ops/$f" "$DF" || bad "the controller image lacks ops/$f"
done
grep -qF 'go test -count=1 ./...' "$DF" && ok "the image build runs the controller's tests" || bad "the image build skips the controller's tests"
[[ "$(grep -cF -e '- { image: ruum-deploy-controller, file: deploy/images/ruum-deploy-controller.Dockerfile }' "$ROOT/.github/workflows/images.yml")" == 2 ]] &&
  ok "images.yml builds and attests the controller image" || bad "images.yml does not build the controller image"
# The floor is the same in the controller and in ops/release-floor.sh. The controller never runs a
# rollback older (Kimi review of O-34, finding 1; its Go tests check the refusal).
for f in $(bash -c ". '$STG/ops/release-floor.sh'; printf '%s\n' \"\${RUUM_RELEASE_FLOOR_FILES[@]}\""); do
  grep -qF "\"$f\"" "$ROOT/deploy/images/deploy-controller/checks.go" || bad "the controller's floor lacks $f"
done
grep -qF 'if r.Rollback == RollbackOlder {' "$ROOT/deploy/images/deploy-controller/checks.go" &&
  ok "the controller refuses a rollback older before its other checks" || bad "the controller does not refuse a rollback older"
GO_DIR="$ROOT/deploy/images/deploy-controller"
if command -v go >/dev/null; then
  echo "== deploy controller: go vet and go test"
  expect 0 "the deploy controller's tests pass (go test)" bash -c "cd '$GO_DIR' && test -z \"\$(gofmt -l .)\" && go vet ./... && go test -count=1 ./..."
elif [[ $have_docker == 1 ]]; then
  echo "== deploy controller: go vet and go test (golang:1.26 in docker)"
  # shellcheck disable=SC2016 # expanded in the container
  expect 0 "the deploy controller's tests pass (go test)" docker run --rm -v "$GO_DIR:/src:ro" -w /src -e HOME=/tmp -e GOCACHE=/tmp/go-cache -e GOFLAGS=-buildvcs=false \
    --user "$(id -u):$(id -g)" golang:1.26 sh -c 'test -z "$(gofmt -l .)" && go vet ./... && go test -count=1 ./...'
  grep -E '^(ok|FAIL|---)' "$TMP/out" | sed 's/^/     /'
else
  echo "== deploy controller: go test skipped (no go, no docker; the image build runs it)"
fi

# The database roles (Kimi review of O-25, findings 1 and 5).
echo "== database roles of ruum (owner for the migration Job, ruum_app for the serving pods)"
ap="$STG/k8s/apply.sh"
blk() { awk -v want="$1" '/^\{$/ { block = "" } { block = block $0 "\n" } $0 ~ want { printf "%s", block; exit }' "$ap"; }
grep -B1 -F 'secret ruum ruum-migrate-db' "$ap" | grep -qF 'postgres://ruum:%s@' && grep -B1 -F 'secret ruum ruum-migrate-db' "$ap" | grep -qF '"$STG_PG_RUUM_PASSWORD"' &&
  ok "ruum/ruum-migrate-db holds the owner's DSN" || bad "ruum/ruum-migrate-db does not hold the owner's DSN"
blk '} \\| secret ruum ruum-server-env' >"$TMP/server-env-block"
grep -qF 'postgres://ruum_app:%s@' "$TMP/server-env-block" && grep -qF 'STG_PG_RUUM_APP_PASSWORD' "$TMP/server-env-block" &&
  ok "ruum/ruum-server-env holds ruum_app's DSN" || bad "ruum/ruum-server-env does not hold ruum_app's DSN"
grep -qF 'STG_PG_RUUM_PASSWORD' "$TMP/server-env-block" && bad "ruum/ruum-server-env holds the owner's password" || ok "ruum/ruum-server-env does not hold the owner's password"
gl="$(grep -nF 'sql/ruum-runtime-grants.sql" >/dev/null' "$ap" | cut -d: -f1)" sl="$(grep -nF '} | secret ruum ruum-server-env' "$ap" | cut -d: -f1)"
[[ -n "$gl" && -n "$sl" && "$gl" -lt "$sl" ]] && ok "apply.sh grants ruum_app its rights before the serving pods get its DSN" || bad "apply.sh writes ruum-server-env before the grants"
grep -qF 'add STG_PG_RUUM_APP_PASSWORD' "$STG/secrets-init.sh" && ok "secrets-init.sh generates STG_PG_RUUM_APP_PASSWORD" || bad "secrets-init.sh does not generate STG_PG_RUUM_APP_PASSWORD"
grep -qF 'STG_PG_RUUM_APP_PASSWORD' <<<"$list" && ok "secrets-push.sh sends STG_PG_RUUM_APP_PASSWORD" || bad "secrets-push.sh does not send STG_PG_RUUM_APP_PASSWORD"
gs="$STG/k8s/sql/ruum-runtime-grants.sql"
grep -vE '^[[:space:]]*--' "$gs" | perl -ne 'print "$1\n" while /\bgrant\s+(.*?)\s+on\s/gi' | grep -iE '\b(create|all|truncate|references|trigger)\b' && bad "the grants give ruum_app DDL-like rights" || ok "the grants give ruum_app data rights only"
if [[ $have_docker == 1 ]]; then
  pgc="ruum-stg-grants-$$"
  if docker run -d --rm --name "$pgc" -e POSTGRES_PASSWORD=probe postgres:17 >/dev/null 2>"$TMP/pg.err"; then
    for _ in $(seq 1 90); do
      [[ "$(docker logs "$pgc" 2>&1 | grep -c 'ready to accept connections')" -ge 2 ]] && break
      sleep 1
    done
    pq() { docker exec -i "$pgc" psql -X -q -tA -v ON_ERROR_STOP=1 -U postgres "$@"; }
    pgrants() { docker exec -i "$pgc" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d ruum -f - <"$gs"; }
    pq -d postgres -c "create role ruum login" -c "create role ruum_app login noinherit" -c "create database ruum owner ruum" >/dev/null
    pq -d ruum -c "set role ruum" -c "create table _sqlx_migrations (version bigint primary key, success boolean not null)" \
      -c "create table nodes (id bigint generated always as identity primary key, name text)" -c "insert into _sqlx_migrations values (1, true)" >/dev/null
    expect 0 "the grants apply" pgrants
    expect 0 "the grants apply again (idempotent)" pgrants
    expect 0 "ruum_app reads and writes the data tables" pq -d ruum -c "set role ruum_app" -c "insert into nodes (name) values ('a')" -c "update nodes set name = 'b'" -c "select count(*) from nodes" -c "delete from nodes"
    expect 0 "ruum_app reads _sqlx_migrations (the start-up check)" pq -d ruum -c "set role ruum_app" -c "select version, success from _sqlx_migrations"
    expect 1 "ruum_app cannot add a migration record" pq -d ruum -c "set role ruum_app" -c "insert into _sqlx_migrations values (2, true)"
    expect 1 "ruum_app cannot change a migration record" pq -d ruum -c "set role ruum_app" -c "update _sqlx_migrations set success = false"
    expect 1 "ruum_app cannot delete migration records" pq -d ruum -c "set role ruum_app" -c "delete from _sqlx_migrations"
    expect 1 "ruum_app cannot create a table" pq -d ruum -c "set role ruum_app" -c "create table x (id int)"
    expect 1 "ruum_app cannot create a temporary table (backlog O-39)" pq -d ruum -c "set role ruum_app" -c "create temporary table x (id int)"
    expect 0 "the owner still can (a migration)" pq -d ruum -c "set role ruum" -c "create temporary table x (id int)"
    expect 1 "ruum_app cannot alter a table" pq -d ruum -c "set role ruum_app" -c "alter table nodes add column y int"
    expect 1 "ruum_app cannot drop a table" pq -d ruum -c "set role ruum_app" -c "drop table nodes"
    expect 1 "ruum_app cannot truncate a table" pq -d ruum -c "set role ruum_app" -c "truncate nodes"
    pq -d ruum -c "set role ruum" -c "create table later (id int)" >/dev/null
    expect 0 "a table of a later migration gets ruum_app's data rights (default privileges)" pq -d ruum -c "set role ruum_app" -c "insert into later values (1)" -c "select count(*) from later"
    pq -d ruum -c "set role ruum" -c "grant insert on _sqlx_migrations to ruum_app" >/dev/null
    expect 0 "the grants take back a write right on _sqlx_migrations" pgrants
    expect 1 "... and ruum_app cannot write it again" pq -d ruum -c "set role ruum_app" -c "insert into _sqlx_migrations values (3, true)"
    pq -d postgres -c "grant ruum to ruum_app" >/dev/null
    expect 3 "the grants fail when ruum_app is a member of ruum (it would have the owner's rights)" pgrants
    docker rm -f -v "$pgc" >/dev/null 2>&1 # -v: its data is an anonymous volume (card OPS-10)
  else
    echo "== runtime role grants: skipped (postgres:17 did not start: $(head -c 200 "$TMP/pg.err"))"
  fi
else
  echo "== runtime role grants: skipped (no docker)"
fi

# The app runtime on staging (card I-6), without helm.
echo "== the app runtime (card I-6): Talos, images, secrets, deploy"
. "$STG/versions.env"
sum="$( (shasum -a 256 2>/dev/null || sha256sum) <"$STG/talos/schematic.yaml" | cut -d' ' -f1)"
[[ "$sum" == "$TALOS_SCHEMATIC" ]] && ok "TALOS_SCHEMATIC is the SHA-256 of talos/schematic.yaml (Image Factory's ID)" || bad "TALOS_SCHEMATIC $TALOS_SCHEMATIC is not the ID of talos/schematic.yaml ($sum)"
grep -qxF '            - siderolabs/gvisor' "$STG/talos/schematic.yaml" && ok "the schematic has the extension siderolabs/gvisor" || bad "the schematic lacks siderolabs/gvisor"
[[ "$TALOS_INSTALLER_IMAGE" == "factory.talos.dev/installer/$TALOS_SCHEMATIC:$TALOS_VERSION" && "$TALOS_IMAGE_URL" == *"/image/$TALOS_SCHEMATIC/$TALOS_VERSION/hcloud-amd64.raw.xz" ]] &&
  ok "the installer image and the snapshot URL use the schematic" || bad "the installer image or the snapshot URL does not use TALOS_SCHEMATIC"
grep -qF 'schematic%3D${TALOS_SCHEMATIC_LABEL}' "$STG/steps.sh" && grep -qF 'schematic=$TALOS_SCHEMATIC_LABEL' "$STG/steps.sh" &&
  ok "the Talos snapshot is found and labelled by version and schematic" || bad "the Talos snapshot ignores the schematic (new nodes would boot without gVisor)"
grep -qF 'ignore_changes = [image, ssh_keys]' "$STG/tofu/cluster/main.tf" && ok "a new snapshot never replaces running nodes" || bad "a new snapshot could replace the nodes"
ut="$STG/ops/upgrade-talos.sh"
grep -qF '"$schematic" == "$TALOS_SCHEMATIC"' "$ut" && grep -qF 'stopping before the next node' "$ut" &&
  ok "upgrade-talos.sh upgrades a node whose schematic differs, and checks it before the next node" || bad "upgrade-talos.sh compares the version only"
# Backlog O-54: upgrade-talos.sh with a fake talosctl and kubectl (one node, stg-1). Its node wait
# fails twice as through the tunnel after a reboot ("Unable to connect to the server: EOF"), then
# answers; the edge pod of the node answers TLS through a fake port-forward to openssl s_server.
# upgrade-talos.sh needs GNU timeout (coreutils, as in the tools image; Kimi review of the fix).
if command -v openssl >/dev/null && command -v jq >/dev/null && command -v timeout >/dev/null && openssl x509 -help 2>&1 | grep checkhost >/dev/null; then
  FU="$TMP/upgrade" && mkdir -p "$FU/ops" "$FU/talos" "$FU/charts/ruum" "$FU/bin" "$FU/fake"
  cp "$ut" "$FU/ops/upgrade-talos.sh" && cp "$STG/versions.env" "$FU/versions.env" && cp "$STG/talos/schematic.yaml" "$FU/talos/"
  cp "$STG/charts/ruum/values.yaml" "$FU/charts/ruum/values.yaml"
  printf '#!/bin/sh\nexit 0\n' >"$FU/ops/check-capacity.sh"
  cat >"$FU/bin/talosctl" <<'FAKE'
#!/usr/bin/env bash
# talosctl -n IP <command>: the node is old until "upgrade" ran.
. "$FAKE_DIR/../versions.env"
shift 2
up=0; [[ -f "$FAKE_DIR/upgraded" ]] && up=1
case "$1" in
  version) printf 'Client:\n\tTag: %s\nServer:\n\tTag: %s\n' "$TALOS_VERSION" "$([[ $up == 1 ]] && echo "$TALOS_VERSION" || echo v0.0.1)" ;;
  get) s=old; [[ $up == 1 ]] && s="$TALOS_SCHEMATIC"
       printf '{"spec":{"metadata":{"name":"schematic","version":"%s"}}}\n' "$s"
       [[ $up == 1 ]] && for e in $FAKE_EXT; do printf '{"spec":{"metadata":{"name":"siderolabs/%s","version":"1"}}}\n' "$e"; done ;;
  etcd) [[ "$2" == members ]] && printf 'NODE ID\na\nb\nc\n' ;;
  upgrade) touch "$FAKE_DIR/upgraded" ;;
esac
exit 0
FAKE
  cat >"$FU/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_DIR/calls"
case "$*" in
  "get nodes "*) echo "stg-1=10.20.1.11" ;;
  "get pods -A "*) ;;
  "-n data get cluster pg "*) printf pg-1 ;;
  "-n data get pod pg-1 "*) printf stg-2 ;;
  "wait --for=condition=Ready node/stg-1 "*)
    [[ -z "${FAKE_NODE_HANG:-}" ]] || { echo $$ >"$FAKE_DIR/hang.pid"; exec sleep 300; }
    [[ -z "${FAKE_NODE_OK:-}" ]] || exit 0
    n=$(( $(cat "$FAKE_DIR/node-waits" 2>/dev/null || echo 0) + 1 )); echo "$n" >"$FAKE_DIR/node-waits"
    [[ $n -gt 2 ]] || { echo "Unable to connect to the server: EOF" >&2; exit 1; } ;;
  "-n data wait "*) ;;
  "-n edge get pods "*) printf ruum-edge-x1 ;;
  "-n edge wait "*) ;;
  "-n edge port-forward pod/ruum-edge-x1 :8443") echo "Forwarding from 127.0.0.1:$FAKE_TLS_PORT -> 8443"; exec sleep 60 ;;
  *) echo "fake kubectl: unexpected: $*" >&2; exit 9 ;;
esac
FAKE
  chmod +x "$FU/bin/"* "$FU/ops/upgrade-talos.sh"
  fu_ext="$(sed -n 's#^ *- siderolabs/\([a-z0-9-]*\) *$#\1#p' "$STG/talos/schematic.yaml" | tr '\n' ' ')"
  # tls_server CN: openssl s_server with a self-signed certificate for CN on a free port (FU_PORT).
  tls_server() {
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=$1" -addext "subjectAltName=DNS:$1" \
      -keyout "$FU/key.pem" -out "$FU/cert.pem" >/dev/null 2>&1
    FU_PORT=$(( 20000 + RANDOM % 20000 ))
    openssl s_server -quiet -accept "$FU_PORT" -cert "$FU/cert.pem" -key "$FU/key.pem" </dev/null >/dev/null 2>&1 &
    FU_PID=$!
    sleep 1
  }
  upg() { rm -f "$FU/fake/"*; env PATH="$FU/bin:$PATH" FAKE_DIR="$FU/fake" FAKE_EXT="$fu_ext" FAKE_TLS_PORT="$FU_PORT" RUUM_UPGRADE_RETRY_PAUSE=0.2 \
    RUUM_STAGING_WORK="$FU" "$@" timeout 120 bash "$FU/ops/upgrade-talos.sh"; }
  tls_server staging.ruum.space
  expect 0 "upgrade-talos.sh retries kubectl wait while the API forward is down, then checks the edge (backlog O-54)" upg
  [[ "$(cat "$FU/fake/node-waits" 2>/dev/null)" == 3 ]] && ok "upgrade-talos.sh waited for the node three times (two connection failures)" || bad "upgrade-talos.sh did not retry the node wait: $(cat "$FU/fake/node-waits" 2>/dev/null)"
  grep -qF 'edge pod ruum-edge-x1 is ready and answers with a certificate for staging.ruum.space' "$TMP/out" &&
    ok "upgrade-talos.sh checks that the node's edge pod is ready and answers with a certificate" || bad "upgrade-talos.sh did not check the edge pod: $(tail -3 "$TMP/out")"
  grep -qF -- '-n edge wait --for=condition=Ready pod/ruum-edge-x1' "$FU/fake/calls" && ok "upgrade-talos.sh waits for the edge pod's readiness" || bad "upgrade-talos.sh does not wait for the edge pod's readiness"
  kill "$FU_PID" 2>/dev/null; wait "$FU_PID" 2>/dev/null
  tls_server other.example
  expect 1 "upgrade-talos.sh stops when the node's edge answers without a certificate for the public host" upg RUUM_UPGRADE_EDGE_SECONDS=2
  grep -qF 'stopping before the next node' "$TMP/out" && ok "... and says it stops before the next node" || bad "upgrade-talos.sh's edge failure message: $(tail -2 "$TMP/out")"
  kill "$FU_PID" 2>/dev/null; wait "$FU_PID" 2>/dev/null
  FU_PORT=1
  expect 1 "upgrade-talos.sh stops when the node's edge does not answer TLS" upg RUUM_UPGRADE_EDGE_SECONDS=2
  # Kimi, review of the fix: retry never sleeps past its limit (a pause of 30 s, a limit of 3 s;
  # the node is Ready at once, so only the edge check retries).
  t0=$SECONDS
  expect 1 "upgrade-talos.sh stops at its limit even when the retry pause is longer" upg RUUM_UPGRADE_EDGE_SECONDS=3 RUUM_UPGRADE_RETRY_PAUSE=30 FAKE_NODE_OK=1
  [[ $((SECONDS - t0)) -le 15 ]] && ok "... in $((SECONDS - t0)) s (limit 3 s, pause 30 s)" || bad "upgrade-talos.sh slept past its limit: $((SECONDS - t0)) s for a limit of 3 s"
  # Kimi re-check of O-53: an edge port that accepts the connection and never answers TLS.
  # retry's limit is a hard limit (3 s here, plus timeout's 5 s for a kill), so the script stops
  # in time instead of waiting for ever (upg's own timeout of 120 s would give exit 124).
  if command -v python3 >/dev/null; then
    FU_PORT=$(( 20000 + RANDOM % 20000 ))
    python3 -c 'import socket, sys
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1]))); s.listen(64)
held = []
while True: held.append(s.accept()[0])' "$FU_PORT" &
    FU_PID=$!
    sleep 1
    t0=$SECONDS
    expect 1 "upgrade-talos.sh stops when the node's edge accepts TCP and never answers TLS (Kimi re-check of O-53)" upg RUUM_UPGRADE_EDGE_SECONDS=3
    [[ $((SECONDS - t0)) -le 15 ]] && grep -qF 'stopping before the next node' "$TMP/out" &&
      ok "... within its limit ($((SECONDS - t0)) s for 3 s), with the message that it stops" || bad "upgrade-talos.sh against a stalled edge: $((SECONDS - t0)) s for a limit of 3 s: $(tail -2 "$TMP/out")"
    kill "$FU_PID" 2>/dev/null; wait "$FU_PID" 2>/dev/null
    # Review of the Kimi re-check fix: retry's timeout runs a try in a process group of its own,
    # so a Ctrl-C reaches only the script. An INT to the script (here while the node wait hangs)
    # must stop the try and the script at once, not after the try's limit (600 s here). python3
    # restores the default INT action, which bash gives up for a command in the background.
    rm -f "$FU/fake/"*
    env PATH="$FU/bin:$PATH" FAKE_DIR="$FU/fake" FAKE_EXT="$fu_ext" FAKE_NODE_HANG=1 RUUM_STAGING_WORK="$FU" \
      python3 -c 'import os, signal, sys; signal.signal(signal.SIGINT, signal.SIG_DFL); os.execvp(sys.argv[1], sys.argv[1:])' \
      bash "$FU/ops/upgrade-talos.sh" >"$TMP/out" 2>&1 &
    sp=$!
    for _ in $(seq 1 100); do [[ -s "$FU/fake/hang.pid" ]] && break; sleep 0.1; done
    hp="$(cat "$FU/fake/hang.pid" 2>/dev/null)"
    t0=$SECONDS
    kill -INT "$sp" 2>/dev/null
    for _ in $(seq 1 150); do kill -0 "$sp" 2>/dev/null || break; sleep 0.1; done
    if kill -0 "$sp" 2>/dev/null; then
      bad "upgrade-talos.sh did not stop on INT during a retry try ($((SECONDS - t0)) s)"; kill -KILL "$sp" 2>/dev/null
      [[ -n "$hp" ]] && kill -KILL "$hp" 2>/dev/null
    else
      wait "$sp"; src=$?
      sleep 0.5
      [[ -n "$hp" && $src -eq 130 ]] && ! kill -0 "$hp" 2>/dev/null &&
        ok "upgrade-talos.sh stops at once on INT during a retry try, and the try ends with it ($((SECONDS - t0)) s, exit $src)" ||
        bad "upgrade-talos.sh on INT during a retry try: exit $src, hung kubectl ${hp:-never started} $(kill -0 "$hp" 2>/dev/null && echo 'still runs')"
    fi
    [[ -n "$hp" ]] && kill -KILL "$hp" 2>/dev/null
  else
    echo "== upgrade-talos.sh against a stalled edge: skipped (no python3)"
  fi
else
  echo "== upgrade-talos.sh with fakes: skipped (no openssl with x509 -checkhost, no jq, or no timeout)"
fi

# Backlog O-53: the load balancer's health checks ask the edge's own paths (charts/ruum
# _helpers.tpl) for the public host; port 80 goes to the Service ruum-edge-http.
lbsvc() { awk -v r="resource \"hcloud_load_balancer_service\" \"$1\" {" '$0 == r {on=1} on && /^}/ {print; exit} on' "$STG/tofu/cluster/main.tf"; }
ready_path="$(sed -n '/define "ruum.edgeReadyPath"/{n;p;}' "$STG/charts/ruum/templates/_helpers.tpl")"
alive_path="$(sed -n '/define "ruum.edgeAlivePath"/{n;p;}' "$STG/charts/ruum/templates/_helpers.tpl")"
public_host="$(sed -n 's/^  public: *\([a-z0-9.-]*\) *$/\1/p' "$STG/charts/ruum/values.yaml")"
lbsvc https | tr -s ' ' | grep -qxF ' protocol = "http"' && lbsvc https | grep -qE "^ +path += \"$ready_path\"$" && lbsvc https | grep -qE '^ +tls += true$' &&
  lbsvc https | grep -qE "^ +domain += \"$public_host\"" && lbsvc https | grep -qE '^ +destination_port += 30443$' &&
  ok "the load balancer checks port 443 over HTTPS on $ready_path for $public_host (backlog O-53)" || bad "the load balancer's port 443 health check is not HTTPS on the edge's ready path"
lbsvc http | grep -qE '^ +destination_port += 30081$' && lbsvc http | grep -qE '^ +port += 30081$' && lbsvc http | grep -qE "^ +path += \"$alive_path\"$" && ! lbsvc http | grep -qE '^ +tls += true' &&
  ok "the load balancer sends port 80 to ruum-edge-http (30081) and checks $alive_path over HTTP" || bad "the load balancer's port 80 service or health check"
lbsvc https | grep -qE '^ +protocol += "tcp"$' && [[ "$(lbsvc https | grep -cE '^ +protocol += "tcp"$')" == 1 ]] && [[ "$(lbsvc http | grep -cE '^ +protocol += "tcp"$')" == 1 ]] &&
  ok "no TCP health check is left (the services stay TCP with the proxy protocol)" || bad "a TCP health check is left on the load balancer"
# Backlog O-55: blob-copy reads the bucket that tofu makes, at the endpoint of its location.
grep -qF 'minio_server = "${var.location}.your-objectstorage.com"' "$STG/tofu/cluster/versions.tf" && grep -qF 'TF_VAR_location="$HCLOUD_LOCATION"' "$STG/steps.sh" &&
  grep -qxF "  sourceEndpoint: https://$HCLOUD_LOCATION.your-objectstorage.com" "$STG/charts/platform/values.yaml" &&
  ok "blob-copy's source endpoint is the location of the tofu buckets ($HCLOUD_LOCATION, backlog O-55)" || bad "blob-copy's source endpoint is not the location where tofu makes the blob bucket"
# Card S3-EP: virtual-hosted requests, the style Hetzner documents for presigned URLs; the server
# builds the bucket host from the endpoint (2026-12-01: before that every PUT answered 404).
grep -qF '{ name: RUUM_S3_FORCE_PATH_STYLE, value: "false" }' "$STG/charts/ruum/templates/server.yaml" &&
  grep -qF 'url.set_host(Some(&format!("{}.{host}", self.bucket)))' "$ROOT/crates/ruum-core/src/blobs/object.rs" &&
  ok "the server uses virtual-hosted object storage requests with the bucket in the host (card S3-EP)" ||
  bad "the server's object storage request style is not the virtual-hosted one with a bucket host"
grep -qF -- '/app/ruum-server storage-check' "$STG/ops/status-steps.sh" &&
  ok "status.sh --checks writes and reads one blob and one static file through the server (card S3-EP)" ||
  bad "no object storage check through the server in status.sh --checks"
# Backlog O-56: the server reads and writes both buckets at the endpoint of their location.
sv="$STG/charts/ruum/templates/server.yaml"
grep -qF "{ name: RUUM_S3_ENDPOINT, value: \"https://$HCLOUD_LOCATION.your-objectstorage.com\" }" "$sv" &&
  grep -qF "{ name: RUUM_S3_REGION, value: $HCLOUD_LOCATION }" "$sv" &&
  ok "the server's object storage endpoint and region are the location of the tofu buckets ($HCLOUD_LOCATION, backlog O-56)" ||
  bad "the server's object storage endpoint or region is not the location where tofu makes the buckets"
bb="$(awk '/^variable "bucket_blobs"/ {on=1} on && /default/ {gsub(/[" ]/, "", $3); print $3; exit}' "$STG/tofu/cluster/variables.tf")"
grep -qxF "  source: $bb" "$STG/charts/platform/values.yaml" && ok "blob-copy copies the blob bucket of tofu ($bb)" || bad "blob-copy's source is not tofu's bucket_blobs ($bb)"
rc="$STG/k8s/manifests/runtimeclass.yaml"
grep -qx 'handler: runsc' "$rc" && grep -qx '  name: gvisor' "$rc" && ok "the runtime class gvisor uses the handler runsc" || bad "no runtime class gvisor with handler runsc"
gl="$(grep -nF 'ops/gvisor-check.sh" --class-only' "$STG/k8s/apply.sh" | cut -d: -f1)" rl="$(grep -nF 'manifests/runtimeclass.yaml' "$STG/k8s/apply.sh" | cut -d: -f1)"
[[ -n "$gl" && -n "$rl" && "$gl" -lt "$rl" ]] && ok "apply.sh applies the runtime class only after every node runs the gVisor extension" || bad "apply.sh applies the runtime class before the extension check"
awk '/^  name: ruum-apps$/ {on=1} on && /enforce: restricted/ {print; exit}' "$STG/k8s/manifests/namespaces.yaml" | grep -q . && ok "ruum-apps is a restricted namespace" || bad "ruum-apps is not restricted"
# Backlog S-83: ruum-apps admits only gVisor pods without a token; the control pod is elsewhere.
va="$STG/k8s/manifests/apps-admission.yaml"
grep -qF "object.spec.runtimeClassName == 'gvisor'" "$va" && grep -qF 'object.spec.automountServiceAccountToken == false' "$va" &&
  [[ "$(grep -cF 'kubernetes.io/metadata.name: ruum-apps' "$va")" == 4 ]] && [[ "$(grep -cF 'validationActions: [Deny]' "$va")" == 2 ]] && [[ "$(grep -cF 'failurePolicy: Fail' "$va")" == 2 ]] &&
  ok "the admission policy of ruum-apps refuses a pod without gVisor or with a token (fails closed)" || bad "apps-admission.yaml"
al="$(grep -nF 'manifests/apps-admission.yaml' "$STG/k8s/apply.sh" | cut -d: -f1)" sl="$(grep -nF 'log "secrets, one per consumer"' "$STG/k8s/apply.sh" | cut -d: -f1)"
[[ -n "$al" && -n "$rl" && -n "$sl" && "$rl" -lt "$al" && "$al" -lt "$sl" ]] && ok "apply.sh applies the admission policy after the runtime class, before anything else" || bad "apply.sh does not apply apps-admission.yaml in its place"
gc="$STG/ops/gvisor-check.sh"
grep -qx 'CONTROL_NS=ops' "$gc" && grep -qF '[[ -n "$class" ]] || ns="$CONTROL_NS"' "$gc" && ok "the control pod without gVisor runs in ops, not in ruum-apps" || bad "gvisor-check.sh runs its control pod in ruum-apps"
grep -qF 'kubectl create --dry-run=server' "$gc" && grep -qF 'the positive' "$gc" && ok "gvisor-check.sh proves the admission rule live, with a positive control" || bad "gvisor-check.sh does not check the admission rule"
# Backlog S-89 (I6-20): the sandbox supervisor's shape only: the ServiceAccount ruum-sandbox, the
# projected token of the audience ruum-supervisor (600 s), no Secret volume, no valueFrom or envFrom,
# one init container ruum-supervisor, a read-only supervisor volume, the termination message from
# the file; checked live with dry runs and a positive control.
grep -qF 'resources: ["pods", "pods/ephemeralcontainers"]' "$va" && grep -qF "object.spec.serviceAccountName == 'ruum-sandbox'" "$va" &&
  grep -qF "v.projected.sources[0].serviceAccountToken.audience == 'ruum-supervisor'" "$va" && grep -qF "v.projected.sources[0].serviceAccountToken.expirationSeconds == 600" "$va" &&
  grep -qF "c.env.all(e, !has(e.valueFrom))" "$va" && grep -qF "size(c.envFrom) == 0" "$va" &&
  grep -qF "object.spec.initContainers[0].name == 'ruum-supervisor'" "$va" && grep -qF "m.name != 'ruum-bin' || (has(m.readOnly) && m.readOnly == true)" "$va" &&
  grep -qF "c.terminationMessagePolicy == 'File'" "$va" && ! grep -qF "v.secret" "$va" &&
  ok "the admission policy of ruum-apps admits only the supervisor's shape (no Secret, no valueFrom, the supervisor's token)" || bad "apps-admission.yaml does not hold the supervisor's shape"
grep -qF 'refused "with a projected token of the API' "$gc" && grep -qF 'refused "that mounts a Secret"' "$gc" &&
  grep -qF 'refused "that takes a value of a Secret"' "$gc" && grep -qF 'refused "with envFrom"' "$gc" &&
  grep -qF 'refused "with a writable supervisor volume"' "$gc" && grep -qF 'refused "with another ServiceAccount"' "$gc" &&
  grep -qF "in the shape of the sandbox supervisor passes the admission rules (the positive control)" "$gc" &&
  ok "gvisor-check.sh proves the pod rules live (token, Secret, envFrom, supervisor volume, account, positive control)" || bad "gvisor-check.sh does not check the pod rules"
# The sandbox probe of netpol-probe.sh is a pod in ruum-apps, so it must have the supervisor's shape
# (I6-20), or the admission policy refuses it and every sandbox path reads "nothing".
np="$STG/ops/netpol-probe.sh"
grep -qF 'runtimeClassName: "gvisor"' "$np" && grep -qF 'serviceAccountName: "ruum-sandbox"' "$np" && grep -qF 'automountServiceAccountToken: false' "$np" &&
  grep -qF 'serviceAccountToken: {path: "token", audience: "ruum-supervisor", expirationSeconds: 600}' "$np" &&
  grep -qF '.name = "ruum-supervisor" | .command = ["true"] | .volumeMounts = [{name: "ruum-bin", mountPath: "/ruum/bin"}]' "$np" &&
  grep -qF '{name: "ruum-bin", mountPath: "/ruum/bin", readOnly: true}' "$np" && grep -qF -- '--overrides="$sb_spec"' "$np" &&
  ok "netpol-probe.sh starts its sandbox probe in the supervisor's shape (the admission rules of ruum-apps)" || bad "netpol-probe.sh's sandbox probe lacks the supervisor's shape, so ruum-apps refuses it"
grep -qF 'want yes "$r" - create tokenreviews.authentication.k8s.io' "$STG/ops/rbac-check.sh" && grep -qF 'want yes "$r" "$APPS_NS" get pods log' "$STG/ops/rbac-check.sh" &&
  ok "rbac-check.sh live checks the runtime driver's rights" || bad "rbac-check.sh does not check the runtime driver"
grep -qF 'for verb in create get list watch patch update delete deletecollection; do want no "$r" "$APPS_NS" "$verb" secrets; done' "$STG/ops/rbac-check.sh" &&
  grep -qF 'patch_refused "$r" "$APPS_NS"' "$STG/ops/rbac-check.sh" &&
  ok "rbac-check.sh live refuses every Secret verb to the runtime driver and tries a no-op patch (S-89)" || bad "rbac-check.sh does not refuse every Secret verb to the runtime driver"
# S-89: no Secret in ruum-apps at all, checked live.
grep -qF 'resources: ["secrets"]' "$va" && grep -qF 'expression: "false"' "$va" &&
  ok "the admission policy of ruum-apps admits no Secret" || bad "apps-admission.yaml admits Secrets in ruum-apps"
grep -qF 'refused_secret "named for an instance (Opaque)"' "$gc" && grep -qF 'refused_secret "of the type kubernetes.io/service-account-token"' "$gc" &&
  ok "gvisor-check.sh proves the Secret rule live (an Opaque Secret, a token Secret)" || bad "gvisor-check.sh does not check the Secret rule of ruum-apps"
# Card EGRESS-1: the internet of apps is on only together with its live check, whose success line
# release.sh requires.
grep -qE '^  control: true$' "$STG/charts/ruum/values.yaml" && grep -qF 'ops/egress-check.sh' "$STG/status.sh" &&
  grep -qF "'^egress-check: (all checks passed" "$STG/release.sh" &&
  ok "egress.control is on and the release needs ops/egress-check.sh" || bad "egress.control is on without its live check in the release"
for i in ruum-gateway ruum-egress; do
  [[ "$(grep -cE "^ +- \{ image: $i, file: " "$ROOT/.github/workflows/images.yml")" == 2 ]] && ok "images.yml builds, scans and attests $i" || bad "images.yml does not publish $i"
done
grep -qF 'cargo build --release --locked -p ruum-gateway' "$ROOT/deploy/images/ruum-gateway.Dockerfile" && grep -qE '^FROM gcr\.io/distroless/cc-debian12:nonroot@sha256:[a-f0-9]{64}$' "$ROOT/deploy/images/ruum-gateway.Dockerfile" &&
  ok "the gateway image: a release build on a distroless base pinned by digest" || bad "the gateway Dockerfile"
# shellcheck source=../ops/image-check.sh
( . "$STG/ops/image-check.sh"
  [[ "ghcr.io/nemecec/ruum-gateway@sha256:$(printf '%064d' 3)" =~ $RUUM_APP_IMAGE_RE && "ghcr.io/nemecec/ruum-egress@sha256:$(printf '%064d' 4)" =~ $RUUM_APP_IMAGE_RE ]] || exit 1
  [[ "ghcr.io/nemecec/ruum-server@sha256:$(printf '%064d' 0)" =~ $RUUM_APP_IMAGE_RE || "ghcr.io/nemecec/ruum-gateway:main" =~ $RUUM_APP_IMAGE_RE ]] && exit 1
  [[ "ghcr.io/nemecec/ruum-gateway@sha256:$(printf '%064d' 3)" =~ $RUUM_IMAGE_RE ]] && exit 1
  exit 0 ) && ok "RUUM_APP_IMAGE_RE takes the gateway and egress images by digest, nothing else (and the server pattern never takes them)" || bad "RUUM_APP_IMAGE_RE"
dc="$STG/ops/deploy-chart.sh"
grep -qF 'ghcr_tag_lookup "nemecec/ruum-$kind" "$commit"' "$dc" && grep -qF 'cosign_verify_provenance "$ref" || die "no valid provenance attestation for $ref"' "$dc" &&
  grep -qF 'images: { server: $server, edge: $edge, gateway: $gateway, egress: $egress, runtimeApi: $rtapi }' "$dc" &&
  ok "deploy-chart.sh takes the gateway and egress images from the tag <commit>, checks their provenance and passes them to helm" || bad "deploy-chart.sh does not resolve or check the app runtime images"
grep -qF 'only one of ruum-gateway and ruum-egress has the tag' "$dc" && ok "deploy-chart.sh stops when only one of the two images exists" || bad "deploy-chart.sh deploys half the app runtime"
# Review of I-6, 2 and Kimi 5: a lookup error stops the deploy, a release without the app runtime
# over one with it needs a rollback, and the revision label must be the commit.
grep -qF 'not deploying, so a failed lookup never removes the app runtime' "$dc" && ! grep -qF 'ghcr_digest "nemecec/ruum-$kind" "$commit" 2>/dev/null || true' "$dc" &&
  ok "deploy-chart.sh stops on a registry error of the app runtime images (never treats it as 'no image')" || bad "deploy-chart.sh treats a registry error as a commit without the app runtime"
la="$(grep -nF 'live="$(kubectl -n ruum get configmap ruum-release' "$dc" | head -1 | cut -d: -f1)"
lg="$(grep -nF 'live_gateway="$(kubectl -n ruum get configmap ruum-release -o jsonpath='"'"'{.data.gateway}'"'"'' "$dc" | head -1 | cut -d: -f1)"
lh="$(grep -nE '^[[:space:]]*helm upgrade --install' "$dc" | head -1 | cut -d: -f1)"
[[ -n "$la" && -n "$lg" && -n "$lh" && "$lg" -gt "$la" && "$lg" -lt "$lh" ]] && grep -qF 'this deploy would delete the gateway and the egress proxy' "$dc" && grep -qF '[[ $rollback != 0 ]] ||' "$dc" &&
  ok "deploy-chart.sh refuses to drop a live app runtime unless it is a rollback (under the lock, before helm)" || bad "deploy-chart.sh can drop the live app runtime ($la $lg $lh)"
grep -qF 'rev="$(ghcr_revision "$ref")"' "$dc" && grep -qF '[[ "$rev" == "$commit" ]] || die' "$dc" &&
  ok "deploy-chart.sh requires the revision label of the gateway and egress images to be the commit" || bad "deploy-chart.sh does not check the revision of the app runtime images"
# The GHCR helpers against a fake curl: a missing package or tag is status 3, an error is 1, the
# digest is the manifest's SHA-256, and the revision is read through verified digests only.
FG2="$TMP/fake-ghcr"
mkdir -p "$FG2/bin" "$FG2/srv"
cat >"$FG2/bin/curl" <<'FAKE'
#!/usr/bin/env bash
# Serves $FAKE_GHCR/<URL path with / as _>; <file>.code gives another status; $FAKE_GHCR/down
# is a network error.
out="" fmt="" url="" cfg=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    -w) fmt="$2"; shift 2 ;;
    -K) cfg=1; shift 2 ;;
    -H) shift 2 ;;
    https://*) url="$1"; shift ;;
    *) shift ;;
  esac
done
[[ $cfg == 0 ]] || cat >/dev/null
[[ -f "$FAKE_GHCR/down" ]] && { echo "curl: (6) Could not resolve host" >&2; printf '%s' "${fmt//%\{http_code\}/000}"; exit 6; }
case "$url" in
  https://ghcr.io/token*) img="${url#*repository:}"; img="${img%%:pull*}"; f="$FAKE_GHCR/token_${img//\//_}" ;;
  *) p="${url#https://ghcr.io/}"; f="$FAKE_GHCR/${p//\//_}" ;;
esac
if [[ -f "$f.code" ]]; then code="$(cat "$f.code")"; body=/dev/null
elif [[ -f "$f" ]]; then code=200; body="$f"
else code=404; body=/dev/null; fi
if [[ -n "$out" ]]; then cat "$body" >"$out"; else cat "$body"; fi
fmt="${fmt//%\{http_code\}/$code}"
printf "$fmt"
FAKE
chmod +x "$FG2/bin/curl"
sha() { if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }
srv="$FG2/srv"
gimg="nemecec/ruum-gateway"
gc="$(printf '%040d' 7)"
echo '{"token":"fake-token"}' >"$srv/token_${gimg//\//_}"
printf '{"config":{"Labels":{"org.opencontainers.image.revision":"%s","space.ruum.runtime-api":"/app/ruum-runtime-api"}}}' "$gc" >"$TMP/cfg.json"
cfgd="sha256:$(sha "$TMP/cfg.json")"
cp "$TMP/cfg.json" "$srv/v2_${gimg//\//_}_blobs_$cfgd"
printf '{"schemaVersion":2,"config":{"digest":"%s"}}' "$cfgd" >"$TMP/man.json"
mand="sha256:$(sha "$TMP/man.json")"
cp "$TMP/man.json" "$srv/v2_${gimg//\//_}_manifests_$mand"
printf '{"schemaVersion":2,"manifests":[{"digest":"sha256:%064d","platform":{"os":"unknown","architecture":"unknown"}},{"digest":"%s","platform":{"os":"linux","architecture":"amd64"}}]}' 0 "$mand" >"$TMP/idx.json"
idxd="sha256:$(sha "$TMP/idx.json")"
cp "$TMP/idx.json" "$srv/v2_${gimg//\//_}_manifests_$idxd"
cp "$TMP/idx.json" "$srv/v2_${gimg//\//_}_manifests_$gc"
ghcr_try() { ( PATH="$FG2/bin:$PATH" FAKE_GHCR="$srv"; export FAKE_GHCR; . "$STG/ops/image-check.sh"; "$@" ); }
got="$(ghcr_try ghcr_tag_lookup "$gimg" "$gc")" && [[ "$got" == "$idxd" ]] &&
  ok "ghcr_tag_lookup prints the digest of the tag's manifest" || bad "ghcr_tag_lookup: got '$got', want $idxd"
expect 3 "ghcr_tag_lookup: a missing tag is 'no image' (status 3)" ghcr_try ghcr_tag_lookup "$gimg" "$(printf '%040d' 8)"
echo 403 >"$srv/token_nemecec_ruum-egress.code"
expect 3 "ghcr_tag_lookup: a denied token (missing or private package) is 'no image' (status 3)" ghcr_try ghcr_tag_lookup nemecec/ruum-egress "$gc"
echo 500 >"$srv/token_nemecec_ruum-egress.code"
expect 1 "ghcr_tag_lookup: a server error of the token endpoint is an error (status 1)" ghcr_try ghcr_tag_lookup nemecec/ruum-egress "$gc"
echo 429 >"$srv/v2_${gimg//\//_}_manifests_$gc.code"
expect 1 "ghcr_tag_lookup: a rate-limited manifest is an error (status 1)" ghcr_try ghcr_tag_lookup "$gimg" "$gc"
rm -f "$srv/v2_${gimg//\//_}_manifests_$gc.code"
touch "$srv/down"
expect 1 "ghcr_tag_lookup: a network error is an error (status 1)" ghcr_try ghcr_tag_lookup "$gimg" "$gc"
rm -f "$srv/down"
got="$(ghcr_try ghcr_revision "ghcr.io/$gimg@$idxd")" && [[ "$got" == "$gc" ]] &&
  ok "ghcr_revision reads the revision label through the index, the linux/amd64 manifest and the config" || bad "ghcr_revision: got '$got', want $gc"
got="$(ghcr_try ghcr_revision "ghcr.io/$gimg@$mand")" && [[ "$got" == "$gc" ]] &&
  ok "ghcr_revision also reads a plain image manifest" || bad "ghcr_revision of a manifest: got '$got'"
got="$(ghcr_try ghcr_label "ghcr.io/$gimg@$idxd" space.ruum.runtime-api)" && [[ "$got" == /app/ruum-runtime-api ]] &&
  ok "ghcr_label reads another label the same way (the runtime API's, card RT-DEPLOY)" || bad "ghcr_label: got '$got'"
got="$(ghcr_try ghcr_label "ghcr.io/$gimg@$idxd" space.ruum.nothing)" && [[ -z "$got" ]] &&
  ok "ghcr_label prints nothing for a label the image does not have" || bad "ghcr_label of a missing label: got '$got'"
printf '{"config":{"Labels":{"org.opencontainers.image.revision":"%040d"}}}' 9 >"$srv/v2_${gimg//\//_}_blobs_$cfgd"
expect 1 "ghcr_revision refuses a config that does not match its digest" ghcr_try ghcr_revision "ghcr.io/$gimg@$idxd"
cp "$TMP/cfg.json" "$srv/v2_${gimg//\//_}_blobs_$cfgd"
cp "$TMP/man.json" "$srv/v2_${gimg//\//_}_manifests_$idxd"
expect 1 "ghcr_revision refuses a manifest that does not match its digest" ghcr_try ghcr_revision "ghcr.io/$gimg@$idxd"
for n in STG_PG_RUUM_GATEWAY_PASSWORD STG_GATEWAY_TOKEN_KEY STG_EGRESS_CONTROL_TOKEN STG_EGRESS_CONTROL_CA STG_EGRESS_CONTROL_PROXY STG_EGRESS_CONTROL_CLIENT STG_REGISTRY_SWEEP_PASSWORD; do
  grep -qF "add $n " "$STG/secrets-init.sh" && grep -qx "$n" <<<"$(bash "$STG/secrets-push.sh" --list)" || bad "$n is not generated by secrets-init.sh and sent by secrets-push.sh"
done
# The KEK of the tenant keys (staging 2026-12-02): generated once, sent, required, and written by
# apply.sh as the raw 32 bytes of the Secret ruum/ruum-local-kek, never into ruum-server-env.
grep -qF 'add STG_RUUM_LOCAL_KEK "$(openssl rand -base64 32 | tr -d' "$STG/secrets-init.sh" && grep -qx STG_RUUM_LOCAL_KEK <<<"$(bash "$STG/secrets-push.sh" --list)" &&
  sed -n '/^required=(/,/)$/p' "$STG/secrets-push.sh" | grep -qw STG_RUUM_LOCAL_KEK &&
  ok "secrets-init.sh generates STG_RUUM_LOCAL_KEK (32 random bytes) and secrets-push.sh requires and sends it" || bad "STG_RUUM_LOCAL_KEK is not generated, required and sent"
awk '/^\{$/ { block = "" } { block = block $0 "\n" } /\} \| secret ruum ruum-server-env/ { printf "%s", block }' "$STG/k8s/apply.sh" | grep -q 'KEK' &&
  bad "the KEK goes into ruum-server-env (an env value)" || ok "the KEK is not in ruum-server-env"
# Kimi review of fix/kek-hsts: the KEK is in no process environment (finding 1), and apply.sh
# fails closed and writes it create-only and immutable (finding 2). The fd-3 reader at the top of
# apply.sh and the KEK block run with a fake kubectl that saves the environment it would get.
sed -n '/^# The KEK of the tenant keys comes on file descriptor 3/,/^fi$/p' "$STG/k8s/apply.sh" >"$TMP/kek-fd.sh"
sed -n '/^unset kek_in kek_now$/,/^fi$/p' "$STG/k8s/apply.sh" >>"$TMP/kek-fd.sh"
sed -n '/^# The KEK of the tenant keys (a file in the server pods/,/^unset kek_now kek_in$/p' "$STG/k8s/apply.sh" >"$TMP/kek-apply.sh"
# kek_run <value on fd 3, or -none-> <answer of `get`, or -fail->: also KEK_ENV=<value> puts it
# in the environment, and $TMP/kek-exists makes `create` answer AlreadyExists.
kek_run() {
  printf '%s' "$2" >"$TMP/kek-now"
  rm -f "$TMP/kek-created" "$TMP/kek-applied" "$TMP"/kek-env.*
  local script='
    set -euo pipefail
    TMP="$3"
    die() { echo "die: $*" >&2; exit 1; }
    log() { echo "$*"; }
    k() { env >"$TMP/kek-env.$RANDOM$RANDOM"
      case "$*" in
      "-n ruum get secret ruum-local-kek --ignore-not-found -o jsonpath={.metadata.name}:{.data.kek}")
        [[ "$(cat "$TMP/kek-now")" != -fail- ]] || { echo "Error from server: etcdserver: request timed out" >&2; return 1; }
        cat "$TMP/kek-now" ;;
      "create -f -")
        cat >"$TMP/kek-created"
        [[ ! -e "$TMP/kek-exists" ]] || { echo "Error from server (AlreadyExists): secrets \"ruum-local-kek\" already exists" >&2; return 1; } ;;
      *apply*) cat >/dev/null; touch "$TMP/kek-applied" ;;
      *) echo "unexpected kubectl $*" >&2; exit 9 ;;
    esac; }
    . "$1"
    env >"$TMP/kek-env.self"
    . "$2"'
  if [[ "$1" == -none- ]]; then
    env kek_in=exported-by-the-caller kek_now=exported-by-the-caller ${KEK_ENV:+STG_RUUM_LOCAL_KEK="$KEK_ENV"} bash -c "$script" _ "$TMP/kek-fd.sh" "$TMP/kek-apply.sh" "$TMP" 3<&-
  else
    env kek_in=exported-by-the-caller kek_now=exported-by-the-caller ${KEK_ENV:+STG_RUUM_LOCAL_KEK="$KEK_ENV"} bash -c "$script" _ "$TMP/kek-fd.sh" "$TMP/kek-apply.sh" "$TMP" 3< <(printf '%s\n' "$1")
  fi
}
# A KEK whose 32 raw bytes are printable, so a grep finds them as well as the base64.
kraw="$(openssl rand -hex 16)"
kv="$(printf '%s' "$kraw" | base64 | tr -d '\n')"
kek_leak() { grep -lF -e "$kraw" -e "$kv" "$TMP"/kek-env.* 2>/dev/null; }
if [[ -s "$TMP/kek-fd.sh" && -s "$TMP/kek-apply.sh" ]] && kek_run "$kv" "" >"$TMP/kek.out" 2>&1 &&
  grep -qx '  kek: '"$kv" "$TMP/kek-created" && grep -qx 'immutable: true' "$TMP/kek-created" && grep -qx 'kind: Secret' "$TMP/kek-created" &&
  [[ "$(sed -n 's/^  kek: //p' "$TMP/kek-created" | base64 -d | wc -c | tr -d ' ')" == 32 && ! -e "$TMP/kek-applied" ]]; then
  ok "apply.sh creates the KEK Secret once: immutable, 32 bytes, with kubectl create (never apply)"
else bad "apply.sh does not create the KEK Secret immutable and create-only"; sed 's/^/     /' "$TMP/kek.out" | head -5; fi
[[ -n "$(ls "$TMP"/kek-env.* 2>/dev/null)" && -z "$(kek_leak)" ]] &&
  ok "no kubectl child and not apply.sh itself has the KEK (raw or base64) in its environment" || bad "the KEK is in a process environment: $(kek_leak)"
kek_run "$kv" "ruum-local-kek:$kv" >"$TMP/kek.out" 2>&1 && [[ ! -e "$TMP/kek-created" && ! -e "$TMP/kek-applied" ]] && ok "apply.sh leaves the same KEK as it is" || bad "apply.sh rewrites an unchanged KEK"
other="$(openssl rand -base64 32 | tr -d '\n')"
expect 1 "apply.sh refuses to replace the KEK in the cluster with another one" kek_run "$kv" "ruum-local-kek:$other"
grep -qF 'holds another KEK' "$TMP/out" || bad "apply.sh stopped on another KEK for another reason"
[[ ! -e "$TMP/kek-created" && ! -e "$TMP/kek-applied" ]] || bad "apply.sh wrote the KEK Secret before it refused"
expect 1 "apply.sh refuses a KEK Secret without the key kek" kek_run "$kv" "ruum-local-kek:"
grep -qF "has no key 'kek'" "$TMP/out" || bad "apply.sh stopped on a Secret without kek for another reason"
expect 1 "apply.sh stops when the Secret cannot be read (not 'not found')" kek_run "$kv" -fail-
grep -qF 'cannot read the Secret ruum/ruum-local-kek' "$TMP/out" && [[ ! -e "$TMP/kek-created" && ! -e "$TMP/kek-applied" ]] &&
  ok "after a read error apply.sh writes nothing" || bad "apply.sh wrote the KEK Secret after a read error, or stopped for another reason"
touch "$TMP/kek-exists"
expect 1 "apply.sh stops when another run created the Secret first (AlreadyExists)" kek_run "$kv" ""
rm -f "$TMP/kek-exists"
grep -qF 'could not create the Secret ruum/ruum-local-kek' "$TMP/out" && [[ -e "$TMP/kek-created" && ! -e "$TMP/kek-applied" ]] &&
  ok "after AlreadyExists apply.sh stops and does not fall back to apply" || bad "apply.sh applied the KEK Secret after AlreadyExists, or stopped for another reason"
expect 1 "apply.sh refuses a run without the KEK on fd 3" kek_run -none- ""
grep -qF 'did not come on file descriptor 3' "$TMP/out" || bad "apply.sh stopped without the KEK for another reason"
KEK_ENV="$kv" expect 1 "apply.sh refuses STG_RUUM_LOCAL_KEK in its environment" kek_run -none- ""
grep -qF 'is set in the environment' "$TMP/out" || bad "apply.sh stopped on the KEK in its environment for another reason"
expect 1 "apply.sh refuses an empty KEK" kek_run "" ""
expect 1 "apply.sh refuses a KEK of 16 bytes" kek_run "$(openssl rand -base64 16 | tr -d '\n')" ""
expect 1 "apply.sh refuses a KEK that is not base64" kek_run "$(printf '%043d=' 0 | tr 0 '*')" ""
for f in "$TMP"/kek.out "$TMP"/out; do
  grep -qF -e "$kv" -e "$kraw" -e "$other" "$f" && bad "the KEK value is printed ($f)"
done
grep -q 'STG_RUUM_LOCAL_KEK' <<<"$(sed -n '/^set -euo pipefail$/,/^HERE=/p' "$STG/k8s/apply.sh")" &&
  ok "apply.sh reads the KEK before its first child process" || bad "apply.sh does not read the KEK at its top"
# steps.sh: read_secrets keeps the KEK in a shell variable that is not exported (also when the
# caller had exported it), and the platform step hands it to apply.sh on fd 3.
{ sed -n '/^UNEXPORTED_SECRET_NAMES=/p' "$STG/steps.sh"; sed -n '/^read_secrets() {$/,/^}$/p' "$STG/steps.sh"; } >"$TMP/rs.sh"
rs_out="$(STG_RUUM_LOCAL_KEK=stale line=stale name=stale allowed=stale bash -c 'export line name allowed; 
  . "$1"
  printf "STG_RUUM_LOCAL_KEK=%s\nSTG_PG_SPICEDB_PASSWORD=pw\n__END__\n" "$2" | { read_secrets STG_RUUM_LOCAL_KEK STG_PG_SPICEDB_PASSWORD; [[ "$STG_RUUM_LOCAL_KEK" == "$2" ]] && echo held; env | grep -c -e "$2" -e "^STG_RUUM_LOCAL_KEK=" -e "$3" || true; env | grep -c "^STG_PG_SPICEDB_PASSWORD=pw$" || true; }' _ "$TMP/rs.sh" "$kv" "$kraw")"
[[ "$rs_out" == $'held\n0\n1' ]] && ok "steps.sh read_secrets holds the KEK unexported (no child environment has it) and still exports the others" ||
  bad "steps.sh read_secrets: the KEK is exported or lost ($(tr '\n' ' ' <<<"$rs_out"))"
# Kimi review of REPORT-5, finding 1: the gateway's telemetry credential reaches apply.sh on file
# descriptor 4 and the Secret ruum/ruum-gateway-telemetry, never a process environment.
sed -n "/^# The gateway's telemetry credential comes on file descriptor 4/,/^fi$/p" "$STG/k8s/apply.sh" >"$TMP/gwt-fd.sh"
sed -n '/^unset gwt_in$/,/^fi$/p' "$STG/k8s/apply.sh" | head -n 6 >>"$TMP/gwt-fd.sh"
sed -n "/^# The gateway's credential for the core's internal browser-telemetry/,/^unset gwt_in$/p" "$STG/k8s/apply.sh" >"$TMP/gwt-apply.sh"
# gwt_run <value on fd 4, or -none->: GWT_ENV=<value> also puts it in the environment.
gwt_run() {
  rm -f "$TMP"/gwt-env.* "$TMP/gwt-secret"
  local script='
    set -euo pipefail
    TMP="$3"
    die() { echo "die: $*" >&2; exit 1; }
    secret() { env >"$TMP/gwt-env.$RANDOM"; [[ "$1 $2" == "ruum ruum-gateway-telemetry" ]] || exit 9; cat >"$TMP/gwt-secret"; }
    . "$1"
    env >"$TMP/gwt-env.self"
    . "$2"'
  if [[ "$1" == -none- ]]; then
    env gwt_in=exported-by-the-caller ${GWT_ENV:+STG_GATEWAY_TELEMETRY_TOKEN="$GWT_ENV"} bash -c "$script" _ "$TMP/gwt-fd.sh" "$TMP/gwt-apply.sh" "$TMP" 4<&-
  else
    env gwt_in=exported-by-the-caller bash -c "$script" _ "$TMP/gwt-fd.sh" "$TMP/gwt-apply.sh" "$TMP" 4< <(printf '%s\n' "$1")
  fi
}
gwt="$(openssl rand -hex 24)"
if [[ -s "$TMP/gwt-fd.sh" && -s "$TMP/gwt-apply.sh" ]] && gwt_run "$gwt" >"$TMP/gwt.out" 2>&1 && grep -qx "token=$gwt" "$TMP/gwt-secret"; then
  ok "apply.sh writes the telemetry credential from fd 4 into ruum/ruum-gateway-telemetry"
else bad "apply.sh does not write the telemetry credential from fd 4"; sed 's/^/     /' "$TMP/gwt.out" | head -5; fi
grep -lF "$gwt" "$TMP"/gwt-env.* >/dev/null 2>&1 && bad "the telemetry credential is in a process environment" ||
  ok "neither apply.sh nor the Secret writer has the telemetry credential in its environment"
expect 1 "apply.sh refuses a run without the telemetry credential on fd 4" gwt_run -none-
grep -qF 'did not come on file descriptor 4' "$TMP/out" || bad "apply.sh stopped without the telemetry credential for another reason"
GWT_ENV="$gwt" expect 1 "apply.sh refuses STG_GATEWAY_TELEMETRY_TOKEN in its environment" gwt_run -none-
grep -qF 'is set in the environment' "$TMP/out" || bad "apply.sh stopped on the credential in its environment for another reason"
expect 1 "apply.sh refuses a short telemetry credential" gwt_run "short"
grep -qF -e "$gwt" "$TMP/gwt.out" "$TMP/out" && bad "the telemetry credential is printed"
grep -q 'STG_GATEWAY_TELEMETRY_TOKEN' <<<"$(sed -n '/^set -euo pipefail$/,/^HERE=/p' "$STG/k8s/apply.sh")" &&
  ok "apply.sh reads the telemetry credential before its first child process" || bad "apply.sh does not read the telemetry credential at its top"
rs_out="$(bash -c '. "$1"
  printf "STG_GATEWAY_TELEMETRY_TOKEN=%s\n__END__\n" "$2" | { read_secrets STG_GATEWAY_TELEMETRY_TOKEN; [[ "$STG_GATEWAY_TELEMETRY_TOKEN" == "$2" ]] && echo held; env | grep -c -e "$2" || true; }' _ "$TMP/rs.sh" "$gwt")"
[[ "$rs_out" == $'held\n0' ]] && ok "steps.sh read_secrets holds the telemetry credential unexported" ||
  bad "steps.sh read_secrets: the telemetry credential is exported or lost ($(tr '\n' ' ' <<<"$rs_out"))"
grep -qF "4< <(printf '%s\n' \"\${STG_GATEWAY_TELEMETRY_TOKEN:-}\")" "$STG/steps.sh" &&
  ok "the platform step hands the telemetry credential to apply.sh on fd 4" || bad "the platform step does not pass the telemetry credential on fd 4"
# Card JOBS-1 (backlog O-83): the job scheduler's credential the same way, on file descriptor 5, into
# the Secret ruum/ruum-runtime-jobs.
sed -n "/^# The job scheduler's credential comes on file descriptor 5/,/^fi$/p" "$STG/k8s/apply.sh" >"$TMP/jobs-fd.sh"
sed -n '/^unset jobs_in$/,/^fi$/p' "$STG/k8s/apply.sh" | head -n 6 >>"$TMP/jobs-fd.sh"
sed -n "/^# The credential of the job scheduler (card JOBS-1/,/^unset jobs_in$/p" "$STG/k8s/apply.sh" >"$TMP/jobs-apply.sh"
jobs_run() { # jobs_run <value on fd 5, or -none->; JOBS_ENV=<value> also puts it in the environment
  rm -f "$TMP"/jobs-env.* "$TMP/jobs-secret"
  local script='
    set -euo pipefail
    TMP="$3"
    die() { echo "die: $*" >&2; exit 1; }
    secret() { env >"$TMP/jobs-env.secret"; [[ "$1 $2" == "ruum ruum-runtime-jobs" ]] || exit 9; cat >"$TMP/jobs-secret"; }
    . "$1"
    env >"$TMP/jobs-env.self"
    . "$2"'
  if [[ "$1" == -none- ]]; then
    env jobs_in=exported-by-the-caller ${JOBS_ENV:+STG_RUNTIME_JOBS_TOKEN="$JOBS_ENV"} bash -c "$script" _ "$TMP/jobs-fd.sh" "$TMP/jobs-apply.sh" "$TMP" 5<&-
  else
    env jobs_in=exported-by-the-caller bash -c "$script" _ "$TMP/jobs-fd.sh" "$TMP/jobs-apply.sh" "$TMP" 5< <(printf '%s\n' "$1")
  fi
}
jt="$(openssl rand -hex 24)"
if [[ -s "$TMP/jobs-fd.sh" && -s "$TMP/jobs-apply.sh" ]] && jobs_run "$jt" >"$TMP/jobs.out" 2>&1 && grep -qx "token=$jt" "$TMP/jobs-secret"; then
  ok "apply.sh writes the job scheduler's credential from fd 5 into ruum/ruum-runtime-jobs"
else bad "apply.sh does not write the job scheduler's credential from fd 5"; sed 's/^/     /' "$TMP/jobs.out" | head -5; fi
grep -lF "$jt" "$TMP"/jobs-env.* >/dev/null 2>&1 && bad "the job scheduler's credential is in a process environment" ||
  ok "neither apply.sh nor the Secret writer has the job scheduler's credential in its environment"
expect 1 "apply.sh refuses a run without the job scheduler's credential on fd 5" jobs_run -none-
grep -qF 'did not come on file descriptor 5' "$TMP/out" || bad "apply.sh stopped without the job scheduler's credential for another reason"
JOBS_ENV="$jt" expect 1 "apply.sh refuses STG_RUNTIME_JOBS_TOKEN in its environment" jobs_run -none-
grep -qF 'is set in the environment' "$TMP/out" || bad "apply.sh stopped on the job scheduler's credential in its environment for another reason"
expect 1 "apply.sh refuses a short credential of the job scheduler" jobs_run "short"
grep -qF -e "$jt" "$TMP/jobs.out" "$TMP/out" && bad "the job scheduler's credential is printed"
grep -q 'STG_RUNTIME_JOBS_TOKEN' <<<"$(sed -n '/^set -euo pipefail$/,/^HERE=/p' "$STG/k8s/apply.sh")" &&
  ok "apply.sh reads the job scheduler's credential before its first child process" || bad "apply.sh does not read the job scheduler's credential at its top"
rs_out="$(bash -c '. "$1"
  printf "STG_RUNTIME_JOBS_TOKEN=%s\n__END__\n" "$2" | { read_secrets STG_RUNTIME_JOBS_TOKEN; [[ "$STG_RUNTIME_JOBS_TOKEN" == "$2" ]] && echo held; env | grep -c -e "$2" || true; }' _ "$TMP/rs.sh" "$jt")"
[[ "$rs_out" == $'held\n0' ]] && ok "steps.sh read_secrets holds the job scheduler's credential unexported" ||
  bad "steps.sh read_secrets: the job scheduler's credential is exported or lost ($(tr '\n' ' ' <<<"$rs_out"))"
grep -qF "5< <(printf '%s\n' \"\${STG_RUNTIME_JOBS_TOKEN:-}\")" "$STG/steps.sh" &&
  ok "the platform step hands the job scheduler's credential to apply.sh on fd 5" || bad "the platform step does not pass the job scheduler's credential on fd 5"
# Kimi re-check of fix/kek-hsts, finding 1: a variable that holds the KEK must not inherit a
# caller's export (a plain assignment keeps it, a local inherits it). An env spy on PATH saves the
# environment of every grep, tail, tr, head and openssl that lib.sh stg_secret_stream and
# secrets-init.sh start, with the names that hold the value exported by the caller.
mkdir -p "$TMP/envspy"
for t in grep tail tr head openssl; do
  real="$(type -P "$t")"
  printf '#!/bin/sh\nenv >>"$ENVSPY_OUT"\nexec %s "$@"\n' "$real" >"$TMP/envspy/$t"
  chmod +x "$TMP/envspy/$t"
done
{ sed -n '/^stg_secret() {$/,/^}$/p' "$STG/lib.sh"; sed -n '/^stg_secret_stream() {$/,/^}$/p' "$STG/lib.sh"; } >"$TMP/stream.sh"
printf 'STG_RUUM_LOCAL_KEK=%s\nSTG_PG_SPICEDB_PASSWORD=pw\n' "$kv" >"$TMP/spy-secrets.env"
: >"$TMP/envspy.out"
n=n v=v line=line value=value name=name ENVSPY_OUT="$TMP/envspy.out" STG_SECRETS="$TMP/spy-secrets.env" PATH="$TMP/envspy:$PATH" \
  bash -c 'export n v line value name; . "$1"; stg_secret_stream STG_RUUM_LOCAL_KEK STG_PG_SPICEDB_PASSWORD STG_ACME_EMAIL >/dev/null' _ "$TMP/stream.sh"
[[ -s "$TMP/envspy.out" ]] && ! grep -qF "$kv" "$TMP/envspy.out" &&
  ok "lib.sh stg_secret_stream hands the KEK to no child environment, also with its locals exported by the caller" || bad "lib.sh stg_secret_stream leaks the KEK into a child environment"
cp /dev/null "$TMP/spy-init.env"
: >"$TMP/envspy.out"
name=name value=value ENVSPY_OUT="$TMP/envspy.out" RUUM_SECRETS_FILE="$TMP/spy-init.env" PATH="$TMP/envspy:$PATH" \
  bash -c 'export name value; bash "$1"' _ "$STG/secrets-init.sh" >"$TMP/init.out" 2>&1
ikek="$(sed -n 's/^STG_RUUM_LOCAL_KEK=//p' "$TMP/spy-init.env")"
[[ -n "$ikek" && -s "$TMP/envspy.out" ]] && ! grep -qF "$ikek" "$TMP/envspy.out" "$TMP/init.out" &&
  ok "secrets-init.sh hands the new KEK to no child environment and prints it nowhere, also with its locals exported by the caller" ||
  bad "secrets-init.sh leaks the new KEK (or made none: $(head -c 200 "$TMP/init.out"))"
grep -qF 'bash "$HERE/k8s/apply.sh" "$generation" "$restore_from" 3< <(printf '"'"'%s\n'"'"' "${STG_RUUM_LOCAL_KEK:-}")' "$STG/steps.sh" &&
  ok "steps.sh platform hands the KEK to apply.sh on file descriptor 3" || bad "steps.sh platform does not hand the KEK on fd 3"
grep -h 'STG_RUUM_LOCAL_KEK' "$STG/steps.sh" "$STG/k8s/apply.sh" | grep -v '^ *#' | grep -E 'export |--from-literal|-e STG_|env STG_' &&
  bad "steps.sh or apply.sh exports the KEK or puts it on a command line" || ok "steps.sh and apply.sh never export the KEK or put it on a command line"
grep -qF 'STG_GATEWAY_S3' "$STG/secrets-init.sh" "$STG/secrets-push.sh" "$STG/steps.sh" "$STG/k8s/apply.sh" && bad "a gateway S3 credential is still made or sent (decision 0008-4: the gateway holds no key)" || ok "the gateway's secrets are generated and sent; it has no S3 credential (decision 0008-4)"
grep -qF 'STG_EGRESS_DENY="$(egress_deny)"' "$STG/steps.sh" && ok "steps.sh platform computes EGRESS_DENY from the Hetzner API" || bad "EGRESS_DENY is not computed"
# Review of I-6, Kimi 4: each API answer is checked; a short list stops the step.
awk '/^egress_deny_from\(\) \{$/,/^\}$/' "$STG/steps.sh" >"$TMP/egress-deny.sh"
ed_nodes='{"servers":[{"public_net":{"ipv4":{"ip":"198.51.100.1"},"ipv6":null}},{"public_net":{"ipv4":{"ip":"198.51.100.2"},"ipv6":null}},{"public_net":{"ipv4":{"ip":"198.51.100.3"},"ipv6":null}}]}'
ed_lbs='{"load_balancers":[{"public_net":{"ipv4":{"ip":"198.51.100.9"},"ipv6":{"ip":"2001:db8::9"}}}]}'
ed_bb='{"servers":[{"public_net":{"ipv4":{"ip":"203.0.113.10"},"ipv6":{"network":"2001:db8:1::/64"}}}]}'
edf() { ( die() { echo "die: $*" >&2; exit 1; }; . "$TMP/egress-deny.sh"; egress_deny_from "$@" ); }
got="$(edf "$ed_nodes" "$ed_lbs" "$ed_bb" 3)" &&
  [[ "$got" == "10.20.0.0/16,10.244.0.0/16,10.96.0.0/12,198.51.100.1,198.51.100.2,198.51.100.3,198.51.100.9,2001:db8:1::/64,2001:db8::9,203.0.113.10" ]] &&
  ok "EGRESS_DENY: the cluster ranges, every node, the load balancer and the build server" || bad "EGRESS_DENY from fixtures: '$got'"
expect 1 "EGRESS_DENY stops when the API lists fewer nodes than NODE_COUNT" edf "$(jq -c '.servers |= .[:2]' <<<"$ed_nodes")" "$ed_lbs" "$ed_bb" 3
expect 1 "EGRESS_DENY stops when a node has no public IPv4 address" edf "$(jq -c '.servers[1].public_net.ipv4 = null' <<<"$ed_nodes")" "$ed_lbs" "$ed_bb" 3
expect 1 "EGRESS_DENY stops without a load balancer" edf "$ed_nodes" '{"load_balancers":[]}' "$ed_bb" 3
expect 1 "EGRESS_DENY stops when the load balancer has no IPv6 address" edf "$ed_nodes" "$(jq -c '.load_balancers[0].public_net.ipv6 = null' <<<"$ed_lbs")" "$ed_bb" 3
expect 1 "EGRESS_DENY stops without the build server" edf "$ed_nodes" "$ed_lbs" '{"servers":[]}' 3
expect 1 "EGRESS_DENY stops on an answer that is not JSON (a failed request)" edf "$ed_nodes" "$ed_lbs" 'curl: (22) 503' 3
grep -qF 'nodes="$(hapi "servers?label_selector=env%3Dstaging%2Crole%3Dnode")" || die' "$STG/steps.sh" &&
  ok "EGRESS_DENY reads each Hetzner API answer on its own and stops when one fails" || bad "EGRESS_DENY masks a failed API request"
grep -qF 'k -n ruum rollout restart deployment/ruum-egress' "$STG/k8s/apply.sh" && grep -qF '"$deny_before" != "$STG_EGRESS_DENY"' "$STG/k8s/apply.sh" &&
  ok "apply.sh restarts the egress proxy when EGRESS_DENY changed (it reads the list at start)" || bad "a changed EGRESS_DENY does not reach the running egress proxy"
ap="$STG/k8s/apply.sh"
grl="$(grep -nF 'sql/ruum-gateway-grants.sql" >/dev/null' "$ap" | cut -d: -f1)" gsl="$(grep -nF 'secret ruum ruum-gateway$' "$ap" | cut -d: -f1)"
[[ -z "$gsl" ]] && gsl="$(grep -nE '\| secret ruum ruum-gateway$' "$ap" | cut -d: -f1)"
[[ -n "$grl" && -n "$gsl" && "$grl" -lt "$gsl" ]] && ok "apply.sh grants ruum_gateway its one right before the gateway gets its DSN" || bad "apply.sh writes the gateway's DSN before its grants"
grep -B2 -E '\| secret ruum ruum-gateway$' "$ap" | grep -qF 'postgres://ruum_gateway:%s@' && ok "ruum/ruum-gateway holds ruum_gateway's DSN (never ruum_app's or the owner's)" || bad "ruum/ruum-gateway does not hold ruum_gateway's DSN"
grep -qF 'for role in ruum ruum_app ruum_gateway zitadel spicedb; do' "$ap" && ok "apply.sh makes the password Secret of ruum_gateway" || bad "no password Secret for ruum_gateway"
# Backlog I6-19 and I620-3: the kubelet's PID limit on every node, and the supervisor's
# protections under gVisor in a pod of the driver's shape (admitted by a dry run first); without
# the supervisor image the step fails (no pass on silence).
gc="$STG/ops/gvisor-check.sh"
grep -qF "jq -r '.kubeletconfig.podPidsLimit // empty'" "$gc" && grep -qF 'sup_pod | kubectl create --dry-run=server' "$gc" &&
  grep -qF 'the supervisor protections under gVisor were not checked' "$gc" && grep -qF 'canary-out-<hidden secret>' "$gc" &&
  grep -qF 'echo "raw-$S" > /proc/1/fd/1' "$gc" && grep -qF "kill -STOP 1" "$gc" && grep -qF "signals-ignored" "$gc" &&
  grep -qF 'echo "raw-$S" > /proc/1/fd/1' "$STG/../../crates/ruum-runtime/tests/supervisor_sandbox.rs" &&
  ok "gvisor-check.sh checks the kubelet's PID limit and the supervisor's protections under gVisor, as the build server's runsc test does (I6-19, I620-3)" ||
  bad "gvisor-check.sh lacks the kubelet PID limit or the supervisor checks (I6-19, I620-3)"
# Kimi, run 17, findings 4 to 6: the platform step's gVisor check takes the live release's
# supervisor or says SKIP while the driver is off (it no longer fails every platform step); the
# switch reaches staging through the platform step of its own commit and is checked with that
# commit's supervisor; the app script is the same in both checks, opens /proc/1/mem only (with
# its own /proc/self/mem as the control) and passes no thread check where Node.js did not run.
grep -qF 'ops/gvisor-check.sh" --from-release' "$STG/k8s/apply.sh" && ! grep -qE 'ops/gvisor-check\.sh" >&2' "$STG/k8s/apply.sh" &&
  grep -qF 'elif [[ "${1:-}" == --from-release ]]; then' "$gc" && grep -qF 'kubectl -n ruum get deployment ruum-server --ignore-not-found -o json' "$gc" &&
  grep -qF "printf 'SKIP %s\\n'" "$gc" && grep -qF 'could not read the live release' "$gc" &&
  ok "the platform step's gVisor check uses the live release's supervisor, or SKIP while the driver is off" ||
  bad "the platform step's gVisor check fails without --supervisor-image, or passes without the live release's supervisor"
grep -qF '2. The platform step from a checkout of the switch commit' "$STG/README.md" &&
  grep -qF 'ghcr.io/nemecec/ruum-supervisor@sha256:<digest of step 8.1>' "$STG/README.md" &&
  grep -qF "shows \`tls\` and the supervisor's digest of step 8.1" "$STG/README.md" &&
  ok "README: the switch runs the platform step of its commit and checks that commit's supervisor" ||
  bad "README: the switch skips the platform step or checks another supervisor than it deploys"
sb="$STG/../../crates/ruum-runtime/tests/supervisor_sandbox.rs"
rs_script="$(sed -n '/^const SCRIPT: &str = r#"$/,/^"#;$/p' "$sb" | sed '1d;$d')"
sh_script="$(sed -n "/^read -r -d '' SUP_SCRIPT <<'SH' || true$/,/^SH$/p" "$gc" | sed '1d;$d')"
[[ -n "$rs_script" && "$rs_script" == "$sh_script" ]] && grep -qxF '( : < /proc/1/mem ) 2>/dev/null && echo mem-open || echo mem-refused' <<<"$sh_script" &&
  grep -qF 'mem-control-open' <<<"$sh_script" && grep -qF 'console.log("worker-failures=" + failed);' <<<"$sh_script" && grep -qF 'if (online + failed < 200' <<<"$sh_script" &&
  grep -qF 'workers + wfail == 200 && workers >= 1 && wfail >= 1' "$gc" &&
  grep -qF 'grep -qx mem-control-open' "$gc" && ! grep -qF 'grep -qx threads-failed' "$gc" &&
  ok "the supervisor checks run one app script (Docker test and staging), /proc/1/mem open-only with a control, every worker attempt settled" ||
  bad "the supervisor checks differ, read /proc/1/mem at address 0, or pass the thread check without Node.js"
bash -n "$STG/ops/gvisor-check.sh" && grep -qF 'the check proves nothing on this node' "$STG/ops/gvisor-check.sh" &&
  ok "gvisor-check.sh needs a control pod that sees the node's kernel (no pass on silence)" || bad "gvisor-check.sh"
sa="$STG/ops/smoke-apps.sh"
bash -n "$sa" && grep -qF 'BLOCKED' "$sa" && grep -qF 'decision 0008-5' "$sa" && ok "smoke-apps.sh reports the node22 check as blocked while the driver, builder and registry are off" || bad "smoke-apps.sh"
# HSTS of app hosts (card G-1a; stgsec S-6 is about the edge and the content host): the gateway's
# per-host header passes; none, no max-age, includeSubDomains or preload fail.
awk '/^hsts_fields\(\) \{$/,/^\}$/' "$sa" >"$TMP/hsts-app.sh"
awk '/^hsts_app\(\) \{$/,/^\}$/' "$sa" >>"$TMP/hsts-app.sh"
# hsts_head HEAD: the check on a raw response header block; hsts_try VALUES: one
# Strict-Transport-Security field per line of VALUES (none when empty).
hsts_head() { bash -c '. "$1"; hsts_app "$2"' _ "$TMP/hsts-app.sh" "$1"; }
hsts_try() {
  local h=$'HTTP/2 302\nlocation: https://x/\n' l
  if [[ -n "$1" ]]; then while IFS= read -r l; do h+="Strict-Transport-Security: $l"$'\n'; done <<<"$1"; fi
  hsts_head "$h"
}
[[ -s "$TMP/hsts-app.sh" && -z "$(hsts_try 'max-age=31536000')" && -z "$(hsts_try 'max-age=300')" &&
  -z "$(hsts_head $'HTTP/2 200\nstrict-transport-security:max-age=31536000\n')" ]] &&
  ok "smoke-apps.sh accepts the gateway's per-host HSTS (max-age=31536000)" || bad "smoke-apps.sh refuses the gateway's HSTS"
hb=0
for v in '' 'includeSubDomains' 'max-age=31536000; includeSubDomains' 'max-age=31536000; preload' 'max-age=1; IncludeSubdomains; preload' 'max-age=abc' \
  'max-age=0' 'max-age=000' 'max-age=31536000; max-age=0' $'max-age=0\nmax-age=31536000' $'max-age=31536000\nmax-age=31536000' 'max-age=0, max-age=31536000'; do
  [[ -n "$(hsts_try "$v")" ]] || { bad "smoke-apps.sh accepts the app-host HSTS '$v'"; hb=1; }
done
# Kimi re-checks 2 and 3: empty and malformed fields count as fields; whitespace before the colon
# and a folded field (continuation line) fail.
for h in $'HTTP/2 200\nStrict-Transport-Security:\nStrict-Transport-Security: max-age=31536000\n' \
  $'HTTP/2 200\nStrict-Transport-Security: max-age=31536000\nstrict-transport-security: \n' \
  $'HTTP/2 200\nStrict-Transport-Security:\n' $'HTTP/2 200\nStrict-Transport-Security:   \n' \
  $'HTTP/1.1 200 OK\nStrict-Transport-Security : max-age=31536000\n' \
  $'HTTP/1.1 200 OK\nStrict-Transport-Security: max-age=31536000\n includeSubDomains\nserver-timing: x\n' \
  $'HTTP/1.1 200 OK\nStrict-Transport-Security: max-age=31536000\n\tpreload\n'; do
  [[ -n "$(hsts_head "$h")" ]] || { bad "smoke-apps.sh accepts the header block $(printf '%q' "$h")"; hb=1; }
done
[[ $hb == 0 ]] && ok "smoke-apps.sh fails an app host without HSTS, with an empty, malformed, folded or second HSTS field, with max-age=0, with no or two max-age, or with includeSubDomains or preload"
grep -qF 'problem="$(hsts_app "$head")"' "$sa" && ok "smoke-apps.sh checks the raw header block (every HSTS field, empty ones too)" || bad "smoke-apps.sh checks extracted HSTS values, not the header block"
grep -qF 'no HSTS (ruumapps.net)' "$sa" && bad "smoke-apps.sh still wants no HSTS on app hosts" || ok "smoke-apps.sh no longer wants app hosts without HSTS"
grep -qF '[[ "$hsts" == max-age=*includeSubDomains* && "$hsts" != *preload* ]]' "$STG/ops/smoke.sh" && grep -qF 'no HSTS on $CONTENT' "$STG/ops/smoke.sh" &&
  ok "smoke.sh keeps the platform names' rule (includeSubDomains, no preload) and no HSTS on the content host" || bad "smoke.sh lost the platform names' HSTS rule"
# Card I6-13: a public node22 test app must answer 200 with the expected text (a gateway 502 or a
# redirect to the sign-in fails); the check reads only public endpoints, so no live run here.
grep -qF '[[ "$code" != 200 ]]' "$sa" && grep -qF 'STG_SMOKE_NODE22_BODY' "$sa" && grep -qF 'STG_SMOKE_NODE22_PUBLIC' "$sa" &&
  ok "the node22 smoke check wants 200 and the expected text from a public test app" || bad "the node22 smoke check does not check a public app's answer"
# Card GW-SHARED: the report handoff across two gateway pods (offline: syntax, the SKIP without a
# report host, no value printed, both orders and the frame refusal are there).
rr="$STG/ops/report-replicas-check.sh"
bash -n "$rr" && ok "report-replicas-check.sh parses" || bad "report-replicas-check.sh does not parse"
out="$(RUUM_REPORT_HOST='' RUUM_SECRETS_FILE=/nonexistent bash "$rr" 2>&1)"; rc=$?
[[ $rc == 0 && "$out" == SKIP* ]] && ok "report-replicas-check.sh skips without a report host" || bad "report-replicas-check.sh without a report host: exit $rc, $out"
grep -qF 'round "$A" "$B"' "$rr" && grep -qF 'round "$B" "$A"' "$rr" && grep -qF 'header = "Sec-Fetch-Dest: %s' "$rr" &&
  grep -qF '"$1" "$2" "$HOST" "${3:-document}"' "$rr" &&
  ok "report-replicas-check.sh checks both orders of the two pods and a frame" || bad "report-replicas-check.sh lost an order or the frame case"
grep -nE 'echo .*\$(code|cookie|csrf)|printf .*\$(code|cookie|csrf)' "$rr" >/dev/null && bad "report-replicas-check.sh prints a code, cookie or token" || ok "report-replicas-check.sh prints no code, cookie or token"
# Backlog T-326 (card REPORT-5): status.sh --checks runs it with STG_SMOKE_REPORT_HOST, and its
# offline test runs both orders, the per-pod store, the missing credential and the frame.
grep -qF 'RUUM_REPORT_HOST="$(rtapi_setting STG_SMOKE_REPORT_HOST)"' "$STG/status.sh" && grep -qF 'ops/report-replicas-check.sh' "$STG/status.sh" &&
  ok "status.sh --checks runs report-replicas-check.sh with STG_SMOKE_REPORT_HOST" || bad "status.sh --checks does not run report-replicas-check.sh"
echo "== report replicas check (backlog T-326)"
bash "$HERE/report-replicas.sh" || bad "report-replicas: tests/report-replicas.sh failed (above)"
echo "== report edge check (backlog T-348)"
bash "$HERE/report-edge.sh" || bad "report-edge: tests/report-edge.sh failed (above)"
echo "== the data cluster (card DATA-STG)"
dcr=""
if [[ -s "$TMP/platform.yaml" ]] && declare -p PNS >/dev/null 2>&1; then
  dcr="$TMP/data-cluster"; mkdir -p "$dcr"; cp "$TMP/platform.yaml" "$dcr/off.yaml"
  DCS=(--set dataCluster.enabled=true --set dataCluster.node=stg-3 --set "dataCluster.pooler.image=$(. "$STG/versions.env"; echo "$POOLER_IMAGE")")
  DCI="ghcr.io/nemecec/ruum-postgres-data@sha256:$(printf '%064d' 9)"
  dcp() { helm template platform "$STG/charts/platform" "${PNS[@]}" --set generation=202611111200 --set "deployController.image=$PCI" --set-string "deployController.commit=$PCC" "$@"; }
  expect 0 "render the data cluster" dcp "${DCS[@]}" --set "dataCluster.image=$DCI"; cp "$TMP/out" "$dcr/on.yaml"
  expect 1 "charts/platform refuses the data cluster without its image" dcp "${DCS[@]}"
  expect 1 "charts/platform refuses its image by tag" dcp "${DCS[@]}" --set dataCluster.image=ghcr.io/nemecec/ruum-postgres-data:main
  expect 1 "charts/platform refuses two instances on one volume" dcp "${DCS[@]}" --set "dataCluster.image=$DCI" --set dataCluster.instances=2
fi
bash "$HERE/data-cluster.sh" $dcr || bad "data-cluster: tests/data-cluster.sh failed (above)"
VOL='{"address":"hcloud_volume.data[0]","mode":"managed","type":"hcloud_volume","change":{"actions":["create"],"before":null,"after":{"name":"ruum-staging-data","size":20,"labels":{"env":"staging","managed-by":"tofu"}},"after_unknown":{"server_id":true}}}'
expect 0 "accepts the volume of the data cluster" bash "$cp" "$(mutate vol ".resource_changes += [$VOL]")"
expect 3 "refuses a volume with another name" bash "$cp" "$(mutate volname ".resource_changes += [$VOL | .change.after.name = \"other\"]")"
expect 3 "refuses a volume of 100 GB" bash "$cp" "$(mutate volbig ".resource_changes += [$VOL | .change.after.size = 100]")"
expect 3 "refuses a volume on a server outside the plan" bash "$cp" "$(mutate volsrv ".resource_changes += [$VOL | .change.after.server_id = 4242 | .change.after_unknown = {}]")"
expect 3 "refuses deleting the volume of the data cluster (the switch off again)" bash "$cp" "$(mutate voldel ".resource_changes += [$VOL | .change.before = .change.after | .change.after = null | .change.actions = [\"delete\"]]")"
expect 3 "refuses replacing it, also with --allow-replace" bash "$cp" "$(mutate volrep ".resource_changes += [$VOL | .change.before = .change.after | .change.actions = [\"delete\", \"create\"]]")" --allow-replace
jq '.pricing.volume = {price_per_gb_month: {net: "0.0572", gross: "0.0709280"}}' "$FIX/pricing.json" >"$TMP/pricing-vol.json"
bash "$STG/price.sh" "$TMP/pricing-vol.json" "$(mutate volprice '.planned_values.root_module.resources += [{"type":"hcloud_volume","values":{"name":"ruum-staging-data","size":20,"location":"fsn1"}}]')" >"$TMP/out" 2>&1
grep -qE 'volume ruum-staging-data \(20 GB\) +1 +1\.42 +1\.42' "$TMP/out" && ok "price.sh prices the volume (EUR 1.42)" || { bad "price.sh does not price the volume"; cat "$TMP/out"; }

echo "== room for a build next to four awake apps (card CAPACITY)"
bash "$HERE/capacity.sh" || bad "capacity: tests/capacity.sh failed (above)"

echo "== connection budget of the platform cluster (backlog T-327)"
bash "$HERE/connection-budget.sh" || bad "connection-budget: tests/connection-budget.sh failed (above)"
if [[ $have_docker == 1 ]]; then
  gg="$STG/k8s/sql/ruum-gateway-grants.sql"
  pgc="ruum-stg-gw-grants-$$"
  if docker run -d --rm --name "$pgc" -e POSTGRES_PASSWORD=probe postgres:17 >/dev/null 2>"$TMP/pg.err"; then
    for _ in $(seq 1 90); do
      [[ "$(docker logs "$pgc" 2>&1 | grep -c 'ready to accept connections')" -ge 2 ]] && break
      sleep 1
    done
    pq() { docker exec -i "$pgc" psql -X -q -tA -v ON_ERROR_STOP=1 -U postgres "$@"; }
    ggrants() { docker exec -i "$pgc" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d ruum -f - <"$gg"; }
    pq -d postgres -c "create role ruum login" -c "create role ruum_app login noinherit" -c "create role ruum_gateway login noinherit" -c "create database ruum owner ruum" >/dev/null
    expect 0 "the gateway grants apply before the function exists (a fresh database)" ggrants
    pq -d ruum -c "set role ruum" -c "create table apps (slug text)" -c "insert into apps values ('plants')" \
      -c "create function ruum_app_host_lookup(a text, b text, c text default null) returns table (n bigint) language sql security definer set search_path = pg_catalog, pg_temp as \$\$ select count(*) from public.apps \$\$" \
      -c "revoke all on function ruum_app_host_lookup(text, text, text) from public" >/dev/null
    expect 0 "the gateway grants apply" ggrants
    expect 0 "the gateway grants apply again (idempotent)" ggrants
    expect 0 "ruum_gateway executes ruum_app_host_lookup" pq -d ruum -c "set role ruum_gateway" -c "select * from ruum_app_host_lookup('a', 'b')"
    expect 1 "ruum_gateway cannot read a table" pq -d ruum -c "set role ruum_gateway" -c "select * from apps"
    expect 1 "ruum_gateway cannot create a table" pq -d ruum -c "set role ruum_gateway" -c "create table x (id int)"
    pq -d ruum -c "set role ruum" -c "grant select on apps to ruum_gateway" >/dev/null
    expect 3 "the gateway grants fail when ruum_gateway can read a table" ggrants
    pq -d ruum -c "set role ruum" -c "revoke select on apps from ruum_gateway" \
      -c "create function other_definer() returns int language sql security definer as \$\$ select 1 \$\$" >/dev/null
    expect 3 "the gateway grants fail when ruum_gateway may execute another security definer function" ggrants
    pq -d ruum -c "set role ruum" -c "revoke all on function other_definer() from public" >/dev/null
    expect 0 "... and pass again once only the host lookup is left" ggrants
    # Card GW-SHARED (migration 0045): the report state functions are the gateway's too.
    pq -d ruum -c "set role ruum" \
      -c "create function ruum_gateway_report_sweep(p integer) returns bigint language sql security definer set search_path = pg_catalog, pg_temp as \$\$ select 0::bigint \$\$" \
      -c "revoke all on function ruum_gateway_report_sweep(integer) from public" >/dev/null
    expect 0 "the gateway grants apply with a report state function (migration 0045)" ggrants
    expect 0 "ruum_gateway executes ruum_gateway_report_sweep" pq -d ruum -c "set role ruum_gateway" -c "select ruum_gateway_report_sweep(1)"
    # Card REPORT-5 (migration 0046): the shared visit map's functions are the gateway's too.
    pq -d ruum -c "set role ruum" \
      -c "create function ruum_gateway_visit_sweep() returns bigint language sql security definer set search_path = pg_catalog, pg_temp as \$\$ select 0::bigint \$\$" \
      -c "revoke all on function ruum_gateway_visit_sweep() from public" >/dev/null
    expect 0 "the gateway grants apply with a visit map function (migration 0046)" ggrants
    expect 0 "ruum_gateway executes ruum_gateway_visit_sweep" pq -d ruum -c "set role ruum_gateway" -c "select ruum_gateway_visit_sweep()"
    # Card CONSENT-1 (migration 0073): the claim of a trace is the gateway's too.
    pq -d ruum -c "set role ruum" \
      -c "create function ruum_gateway_trace_claim(uuid[], bytea[], bytea[], bigint[], integer, integer) returns boolean[] language sql security definer set search_path = pg_catalog, pg_temp as \$\$ select array[true] \$\$" \
      -c "revoke all on function ruum_gateway_trace_claim(uuid[], bytea[], bytea[], bigint[], integer, integer) from public" >/dev/null
    expect 0 "the gateway grants apply with the trace claim (migration 0073)" ggrants
    expect 0 "ruum_gateway executes ruum_gateway_trace_claim" pq -d ruum -c "set role ruum_gateway" -c "select ruum_gateway_trace_claim('{}', '{}', '{}', '{}', 1, 1)"
    # Card CTRLSAFE: every other schema is closed to the role.
    pq -d ruum -c "create schema other" -c "create function other.f() returns int language sql security definer as \$\$ select 1 \$\$" >/dev/null
    expect 0 "the gateway grants apply next to a schema that ruum_gateway cannot use" ggrants
    expect 1 "ruum_gateway reaches nothing in it" pq -d ruum -c "set role ruum_gateway" -c "select other.f()"
    pq -d ruum -c "grant usage on schema other to public" >/dev/null
    expect 3 "the gateway grants fail when ruum_gateway may use another schema" ggrants
    pq -d ruum -c "drop schema other cascade" >/dev/null 2>&1
    pq -d postgres -c "grant ruum_app to ruum_gateway" >/dev/null
    expect 3 "the gateway grants fail when ruum_gateway is a member of ruum_app" ggrants
    docker rm -f -v "$pgc" >/dev/null 2>&1 # -v: its data is an anonymous volume (card OPS-10)
  else
    echo "== gateway role grants: skipped (postgres:17 did not start: $(head -c 200 "$TMP/pg.err"))"
  fi
else
  echo "== gateway role grants: skipped (no docker)"
fi

# Card ERR-1: the ERROR lines since the last deploy (ops/error-log-check.sh, status.sh --checks).
echo "== error log check (card ERR-1)"
bash "$HERE/error-log.sh" || bad "error-log: tests/error-log.sh failed (above)"

# Card EGRESS-1: the internet of apps and builds (ops/egress-check.sh).
echo "== internet check (card EGRESS-1)"
bash "$HERE/egress-check.sh" || bad "egress-check: tests/egress-check.sh failed (above)"
bash "$HERE/egress-off.sh" || bad "egress-off: tests/egress-off.sh failed (above)"

# Card REL-1: the release script (release.sh).
echo "== release script (card REL-1)"
bash "$HERE/release.sh" || bad "release: tests/release.sh failed (above)"
# Card REL-2: the netpol probe's retries and infrastructure errors (ops/netpol-probe.sh).
echo "== netpol probe retries (card REL-2)"
bash "$HERE/netpol-probe.sh" || bad "netpol-probe: tests/netpol-probe.sh failed (above)"
# Card SBX-2: its section 6, node addresses, sandbox to sandbox and build pods (S-8), and the
# policy agent that never lets unchecked packets pass (S-4).
echo "== netpol probe: isolation (card SBX-2)"
bash "$HERE/netpol-isolation.sh" || bad "netpol-isolation: tests/netpol-isolation.sh failed (above)"
grep -qF '/netpol-isolation.sh"' "$STG/ops/netpol-probe.sh" && grep -qxF '        - --fail-open=false' "$STG/k8s/manifests/kube-network-policies.yaml" &&
  ok "netpol-probe.sh runs the isolation section, and the policy agent runs with --fail-open=false" || bad "netpol-probe.sh lacks the isolation section, or the policy agent fails open"
# Card O-NATS: NATS is off the platform; ops/nats-remove.sh takes its workload away in the platform
# step, before the platform chart drops its network policies, and its volume only by hand.
echo "== NATS off staging (card O-NATS)"
bash "$HERE/nats-remove.sh" || bad "nats-remove: tests/nats-remove.sh failed (above)"
nats_left="$(grep -rilE 'nats/nats|NATS_(CHART|RUUM|URL)|nats-auth|nats\.nats' "$STG" "$ROOT/deploy/dev" "$ROOT/scripts" --include=* 2>/dev/null | grep -vE '/(ops|tests)/nats-remove\.sh$|/tests/run\.sh$|/README\.md$' || true)"
[[ -z "$nats_left" ]] && ! grep -q 'NATS' <<<"$(bash "$STG/secrets-push.sh" --list)" && ! grep -q 'NATS' "$STG/secrets-init.sh" "$STG/steps.sh" &&
  ok "nothing installs NATS, and its password is in no secret list" || bad "NATS is still in: $nats_left"
nr="$(grep -nF 'bash "$STG/ops/nats-remove.sh" workload' "$STG/k8s/apply.sh" | cut -d: -f1)" nh="$(grep -nE '^helmfile ' "$STG/k8s/apply.sh" | head -1 | cut -d: -f1)"
[[ -n "$nr" && -n "$nh" && "$nr" -lt "$nh" ]] && ! grep -v '^ *#' "$STG/k8s/apply.sh" | grep -q 'nats-remove.sh" volume' &&
  ok "apply.sh removes the NATS workload before the platform chart, and never its volume" || bad "apply.sh: the NATS workload does not go before the first helmfile call, or its volume goes too"
# Card CTRLSAFE: who reaches the edge, the SpiceDB migration Job, where the registry goes, the time
# that the deploy controller needs to stop (tests/platform-safe.sh).
echo "== platform rules (card CTRLSAFE)"
safe=""
if declare -F dcp >/dev/null; then
  safe="$TMP/platform-safe"; mkdir -p "$safe"; cp "$TMP/ruum.yaml" "$safe/ruum.yaml"
  for r in "platform" "again" "digest --set spicedb.image=authzed/spicedb:v1.56.2@sha256:$(printf '%064d' 7)" "changed --set spicedb.migrateResources.limits.memory=300Mi"; do
    # shellcheck disable=SC2086 # the words of $r are arguments
    set -- $r; f="$1"; shift
    expect 0 "render charts/platform ($f)" dcp "$@"; cp "$TMP/out" "$safe/$f.yaml"
  done
  for v in 10.20.1.0/24 10.20.1.256 ""; do expect 1 "charts/platform refuses '$v' as the load balancer's address" dcp --set-string "loadBalancerIP=$v"; done
fi
bash "$HERE/platform-safe.sh" ${safe:+"$safe"} || bad "platform-safe: tests/platform-safe.sh failed (above)"
# Card SBX-1: the first-sandbox checks (ops/first-sandbox-check.sh, README "Turning the Kubernetes
# runtime driver on" step 10).
echo "== first-sandbox check (card SBX-1)"
bash "$HERE/first-sandbox.sh" || bad "first-sandbox: tests/first-sandbox.sh failed (above)"
# Card OPS-9: restarts after a changed Secret or CA, Zitadel's token, the restore test, the workflows.
echo "== card OPS-9"
bash "$HERE/ops9.sh" || bad "ops9: tests/ops9.sh failed (above)"
# Card I6-15: one pod per app deployment across the server replicas (ops/one-pod-check.sh).
echo "== one-pod check (card I6-15)"
bash "$HERE/one-pod.sh" || bad "one-pod: tests/one-pod.sh failed (above)"

# Card APP-HEAL: the staging check of a lost app image (ops/image-heal-check.sh), offline with a
# fake kubectl and curl (tests/image-heal.sh).
echo "== image heal check (card APP-HEAL)"
bash "$HERE/image-heal.sh" || bad "image-heal: tests/image-heal.sh failed (above)"
bash "$HERE/always-on.sh" || bad "always-on: tests/always-on.sh failed (above)"
bash "$HERE/runtime-api-check.sh" || bad "runtime-api-check: tests/runtime-api-check.sh failed (above)"
bash "$HERE/jobs-check.sh" || bad "jobs-check: tests/jobs-check.sh failed (above)"
# Card OPS-12: a test app without a place in its space, a first call that fails, which apps the checks
# wake; what the clean-up of images on the nodes may remove.
echo "== card OPS-12"
bash "$HERE/app-call.sh" || bad "app-call: tests/app-call.sh failed (above)"
bash "$HERE/image-gc.sh" || bad "image-gc: tests/image-gc.sh failed (above)"
# Backlog T-242 (card REPORT-4): the live report headers of the edge (ops/report-headers-check.sh).
echo "== report headers check (backlog T-242)"
bash "$HERE/report-headers.sh" || bad "report-headers: tests/report-headers.sh failed (above)"
# Card OPS-8: the gVisor check on a flaky admin tunnel (leftover pods, retried reads, read errors).
echo "== gvisor check on a flaky tunnel (card OPS-8)"
bash "$HERE/gvisor-check.sh" || bad "gvisor-check: tests/gvisor-check.sh failed (above)"
# Card RT-GATE: the runtime API's caller network check stays on in the deploy: no file of the
# staging deploy names the test-only value (tests/runtime-network.sh, and its own self-test).
echo "== runtime API caller network (card RT-GATE)"
bash "$HERE/runtime-network.sh" --self-test || bad "runtime-network: the self-test of tests/runtime-network.sh failed (above)"
bash "$HERE/runtime-network.sh" "$STG" || bad "runtime-network: the staging deploy turns the runtime API's caller network check off (above)"

# Card RT-DEPLOY (backlog T-253, T-271, T-272): the runtime API on staging.
echo "== the runtime API on staging (card RT-DEPLOY)"
# The key set script: the test vector of RFC 8037 appendix A (x and the RFC 7638 thumbprint),
# the same values as the server's test the_staging_key_set_script_matches_the_servers_kid.
jw="$(printf 'nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A' | bash "$STG/k8s/ed25519-jwks.sh" 2>&1)"
[[ "$(jq -r '.keys[0].x' <<<"$jw" 2>/dev/null)" == 11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo &&
  "$(jq -r '.keys[0].kid' <<<"$jw" 2>/dev/null)" == kPrK_qmxVWaYVA9wwBF6Iuo3vVzz7TxHCTwXBygrS4k &&
  "$(jq -r '.keys | length' <<<"$jw" 2>/dev/null)" == 1 && "$jw" != *nWGxne* ]] &&
  ok "k8s/ed25519-jwks.sh: the RFC 8037 vector's x and kid, and no seed in the output" || bad "k8s/ed25519-jwks.sh: wrong key set for the RFC 8037 vector: $jw"
expect 1 "k8s/ed25519-jwks.sh refuses a seed that is not 32 bytes" bash -c "printf 'c2hvcnQ' | bash '$STG/k8s/ed25519-jwks.sh'"
grep -qF 'add STG_RUUM_WORKLOAD_TOKEN_KEY "$(rand_b64url 32)"' "$STG/secrets-init.sh" && ok "secrets-init.sh makes the workload token key (no console step)" || bad "secrets-init.sh does not make STG_RUUM_WORKLOAD_TOKEN_KEY"
grep -qxF 'STG_RUUM_WORKLOAD_TOKEN_KEY' <(bash "$STG/secrets-push.sh" --list) && grep -qE 'required=\(.*' "$STG/secrets-push.sh" &&
  sed -n '/^required=(/,/)$/p' "$STG/secrets-push.sh" | grep -qF STG_RUUM_WORKLOAD_TOKEN_KEY && ok "secrets-push.sh sends and requires the workload token key" || bad "secrets-push.sh does not require STG_RUUM_WORKLOAD_TOKEN_KEY"
grep -qF 'secret ruum ruum-workload-token-key' "$STG/k8s/apply.sh" && grep -qF 'create configmap ruum-runtime-api-jwks' "$STG/k8s/apply.sh" &&
  ok "k8s/apply.sh makes the workload key Secret and the runtime API's public key sets" || bad "k8s/apply.sh misses the workload key Secret or the key set ConfigMap"
# Card RT-SEC (backlog T-276): a key rotation without a hand restart, the new key accepted before
# it signs. k8s/jwks-rotate.sh: the set to publish (with real key sets of two seeds).
ka="$(printf 'nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A' | bash "$STG/k8s/ed25519-jwks.sh")"
kb="$(printf 'AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA' | bash "$STG/k8s/ed25519-jwks.sh")"
kid_a="$(jq -r '.keys[0].kid' <<<"$ka")" kid_b="$(jq -r '.keys[0].kid' <<<"$kb")"
kab="$(jq -c --argjson b "$kb" '{keys: ($b.keys + .keys)}' <<<"$ka")"
kc="$(printf 'ISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0-P0A' | bash "$STG/k8s/ed25519-jwks.sh")" kid_c="$(jq -r '.keys[0].kid' <<<"$kc")"
kabc="$(jq -c --argjson a "$ka" --argjson c "$kc" '{keys: ($a.keys + .keys + $c.keys)}' <<<"$kb")"
k4="$(jq -c '.keys[0] as $k | {keys: [range(4) | $k + {kid: "old-\(.)"}]}' <<<"$ka")"
rot() { bash "$STG/k8s/jwks-rotate.sh" "$@" | jq -c '[.rotating, .kid, [.jwks.keys[].kid]]'; }
[[ -n "$kid_a" && -n "$kid_b" && "$kid_a" != "$kid_b" ]] &&
  [[ "$(rot "$ka" "" "")" == "[false,\"$kid_a\",[\"$kid_a\"]]" ]] &&
  [[ "$(rot "$ka" "$ka" "$ka")" == "[false,\"$kid_a\",[\"$kid_a\"]]" ]] &&
  [[ "$(rot "$kb" "$ka" "$ka")" == "[true,\"$kid_b\",[\"$kid_b\",\"$kid_a\"]]" ]] &&
  [[ "$(rot "$kb" "" "$ka")" == "[true,\"$kid_b\",[\"$kid_b\",\"$kid_a\"]]" ]] &&
  [[ "$(rot "$kb" "$kab" "$kb")" == "[false,\"$kid_b\",[\"$kid_b\",\"$kid_a\"]]" ]] &&
  [[ "$(rot "$ka" "$kab" "$kb")" == "[true,\"$kid_a\",[\"$kid_a\",\"$kid_b\"]]" ]] &&
  [[ "$(rot "$kc" "$kab" "$kb")" == "[true,\"$kid_c\",[\"$kid_c\",\"$kid_b\"]]" ]] &&
  [[ "$(rot "$kc" "$kab" "$kb" keep)" == "[true,\"$kid_c\",[\"$kid_c\",\"$kid_b\",\"$kid_a\"]]" ]] &&
  [[ "$(rot "$kb" "$kabc" "$kb")" == "[false,\"$kid_b\",[\"$kid_b\",\"$kid_a\"]]" ]] &&
  [[ "$(rot "$kb" "$kabc" "$kb" keep)" == "[false,\"$kid_b\",[\"$kid_b\",\"$kid_a\",\"$kid_c\"]]" ]] &&
  ok "k8s/jwks-rotate.sh: a new seed publishes the new key next to the signing one; after it, the old key stays until the next rotation" ||
  bad "k8s/jwks-rotate.sh: wrong key set or rotation flag"
expect 1 "k8s/jwks-rotate.sh refuses a new set without exactly one key" bash -c "bash '$STG/k8s/jwks-rotate.sh' '$kab' '' '' >/dev/null || exit 1"
expect 5 "k8s/jwks-rotate.sh refuses a rotation that must keep more than 4 keys" bash "$STG/k8s/jwks-rotate.sh" "$kb" "$k4" "$ka" keep
expect 2 "k8s/jwks-rotate.sh refuses an unknown fourth argument" bash "$STG/k8s/jwks-rotate.sh" "$kb" "$ka" "$ka" drop
! grep -qE '[0-9A-Za-z_-]{43}' <(bash "$STG/k8s/jwks-rotate.sh" "$kb" "$ka" "$ka" | jq -r '.jwks.keys[] | del(.x, .kid) | tostring') &&
  ok "k8s/jwks-rotate.sh publishes public key fields only" || bad "k8s/jwks-rotate.sh output has an unexpected long value"
# The order in k8s/apply.sh: the key sets (step 1), the wait for the runtime API (step 2), then the
# Secrets with the signing keys and the restart of the signers (step 3).
ln_of() { grep -nF -- "$1" "$STG/k8s/apply.sh" | head -1 | cut -d: -f1; }
o1="$(ln_of 'k -n ruum create configmap ruum-runtime-api-jwks')" o2="$(ln_of 'wait_runtime_api_kids "${rotated_kids[@]}"')"
ow="$(ln_of 'wait_sandbox_keys "${rotated_kids[@]}"')"
o3="$(ln_of '"$STG_PG_RUUM_GATEWAY_PASSWORD" "$STG_GATEWAY_TOKEN_KEY" | secret ruum ruum-gateway')" o4="$(ln_of '| secret ruum ruum-workload-token-key')"
o5="$(ln_of 'restart_signers "w:$(jq')" o0="$(ln_of 'restart_signers "w:$signing_workload_kid')" oa="$(ln_of 'rotation_lock ruum_lock_acquire')"
[[ -n "$oa" && -n "$o0" && -n "$o1" && -n "$o2" && -n "$o3" && -n "$o4" && -n "$o5" ]] && [[ -n "$ow" ]] && (( oa < o0 && o0 < o1 && o1 < o2 && o2 < ow && ow < o3 && o3 < o4 && o4 < o5 )) &&
  ok "k8s/apply.sh rotates in order: publish the new key, wait until the runtime API loaded it, then the signing Secrets and the restart" ||
  bad "k8s/apply.sh: the key rotation is out of order ($o0 $o1 $o2 $o3 $o4 $o5)"
awk '/^signing_jwks\(\) \{/ { on = 1 } on { print } on && /^\}/ { exit }' "$STG/k8s/apply.sh" >"$TMP/signing-jwks.sh"
grep -q 'ed25519-jwks.sh' "$TMP/signing-jwks.sh" && ! grep -qE '<<<|mktemp|>"\$' "$TMP/signing-jwks.sh" &&
  ok "k8s/apply.sh reads the live signing seed through pipes only (no here-string, no file)" || bad "k8s/apply.sh may write the live seed to a file"
# The wait of step 2 with a fake kubectl (Kimi review of RT-SEC, finding 3): only the newest
# "loaded" line of a Ready pod counts; a pod that is not Ready (Pending), a Deployment without a
# pod and an older line do not pass; no runtime API at all passes.
awk '/^(pods_lack|runtime_api_lacks|wait_runtime_api_kids|wait_sandbox_keys)\(\) \{/ { on = 1 } on { print } on && /^\}/ { on = 0 }' "$STG/k8s/apply.sh" >"$TMP/wait-kids.sh"
wait_case() { # wait_case <deployment name or empty> <pods json> <ready> <log> <kid> [<core's log> [<core's volume>]]: exit status of the wait
  ( FAKE_DEP="$1" FAKE_PODS="$2" FAKE_READY="$3" FAKE_LOG="$4" FAKE_CORE="${6-}" FAKE_VOL="${7-other}"
    k() { case "$*" in
      *"get deployment ruum-runtime-api"*) printf '%s' "$FAKE_DEP" ;;
      *"get pods -l app=ruum-runtime-api -o json"*) printf '%s' "$FAKE_PODS" ;;
      *"get deployment ruum-server"*) printf '{"spec":{"template":{"spec":{"volumes":[{"name":"%s"}]}}}}' "$FAKE_VOL" ;;
      *"get pods -l app=ruum-server -o json"*) printf '{"items":[{"metadata":{"name":"srv-1"},"status":{"phase":"Running"}}]}' ;;
      *"get pod srv-1 "*) printf True ;;
      *"logs srv-1 "*) printf '%s\n' "$FAKE_CORE" ;;
      *"get pod "*) printf '%s' "$FAKE_READY" ;;
      *"logs "*) printf '%s\n' "$FAKE_LOG" ;;
      *) return 1 ;;
    esac; }
    die() { exit 1; }; log() { :; }
    export APPLY_KEY_WAIT_SECONDS=0 APPLY_KEY_WAIT_PAUSE=0
    . "$TMP/wait-kids.sh"
    wait_runtime_api_kids "$5" >/dev/null 2>&1 )
}
one_pod='{"items":[{"metadata":{"name":"rt-1"},"status":{"phase":"Running"}}]}'
pending='{"items":[{"metadata":{"name":"rt-1"},"status":{"phase":"Pending"}}]}'
line() { printf '{"fields":{"message":"the key sets are loaded","workload_kids":"%s","user_kids":"U"}}' "$1"; }
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line "OLD,NEW")" NEW && r1=0 || r1=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line "OLD,NEW")"$'\n'"$(line OLD)" NEW && r2=0 || r2=1
wait_case deployment.apps/ruum-runtime-api "$pending" False "$(line "OLD,NEW")" NEW && r3=0 || r3=1
wait_case deployment.apps/ruum-runtime-api '{"items":[]}' True "" NEW && r4=0 || r4=1
wait_case "" '{"items":[]}' True "" NEW && r5=0 || r5=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line "OLD,-NEW")" -NEW && r6=0 || r6=1
# The core too, for a workload key only (review of RT-SEC, change 2).
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" w:NEW "$(line OLD)" workload-key && c1=0 || c1=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" w:NEW "" workload-key && c2=0 || c2=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" w:NEW "$(line "OLD,NEW")" workload-key && c3=0 || c3=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" u:NEW "$(line OLD)" workload-key && c4=0 || c4=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" w:NEW "" && c5=0 || c5=1
[[ "$c1$c2$c3$c4$c5" == 11000 ]] &&
  ok "k8s/apply.sh waits for every ruum-server pod too before a new workload key signs (not for a user-token key, nor a core without the key)" ||
  bad "k8s/apply.sh: the wait for the core is wrong (results $c1$c2$c3$c4$c5, want 11000)"
# A user-token key: the core of card APP-KEYS (volume app-user-published) too, by its own line;
# the workload line does not count for it.
app_line() { printf '{"fields":{"message":"the app key set is loaded","user_kids":"%s"}}' "$1"; }
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" u:NEW "$(app_line OLD)" app-user-published && u1=0 || u1=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" u:NEW "$(line NEW)" app-user-published && u2=0 || u2=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" u:NEW "$(app_line "NEW,OLD")"$'\n'"$(line W)" app-user-published && u3=0 || u3=1
wait_case deployment.apps/ruum-runtime-api "$one_pod" True "$(line NEW)" w:NEW "$(app_line OLD)" app-user-published && u4=0 || u4=1
[[ "$u1$u2$u3$u4" == 1100 ]] &&
  ok "k8s/apply.sh waits for every ruum-server pod to have a new user-token key for the sandboxes" ||
  bad "k8s/apply.sh: the wait for the sandboxes' keys at the core is wrong (results $u1$u2$u3$u4, want 1100)"
# Without the runtime API's Deployment the core still counts (independent review of APP-KEYS): the
# chart renders the core first, and that core gives the sandboxes their keys.
wait_case "" '{"items":[]}' True "" u:NEW "$(app_line OLD)" app-user-published && n1=0 || n1=1
wait_case "" '{"items":[]}' True "" u:NEW "$(app_line "NEW,OLD")" app-user-published && n2=0 || n2=1
wait_case "" '{"items":[]}' True "" w:NEW "$(line OLD)" workload-key && n3=0 || n3=1
wait_case "" '{"items":[]}' True "" w:NEW "$(line "OLD,NEW")" workload-key && n4=0 || n4=1
wait_case "" '{"items":[]}' True "" u:NEW "" workload-key && n5=0 || n5=1
[[ "$n1$n2$n3$n4$n5" == 10100 ]] &&
  ok "k8s/apply.sh waits for the core's keys also while the runtime API has no Deployment" ||
  bad "k8s/apply.sh: the wait for the core without a runtime API is wrong (results $n1$n2$n3$n4$n5, want 10100)"
# Then the time of the sandboxes' next poll, only for a user-token key and such a core.
sandbox_wait() { # sandbox_wait <core's volume> <kid>...: the seconds it sleeps, or none
  ( vol="$1"; shift
    k() { case "$*" in *"get deployment ruum-server"*) printf '{"spec":{"template":{"spec":{"volumes":[{"name":"%s"}]}}}}' "$vol" ;; *) return 1 ;; esac; }
    die() { exit 1; }; log() { :; }; sleep() { printf 'slept %s' "$1"; }
    . "$TMP/wait-kids.sh"
    wait_sandbox_keys "$@" )
}
[[ "$(sandbox_wait app-user-published w:A u:B)" == "slept 90" && -z "$(sandbox_wait app-user-published w:A)" && -z "$(sandbox_wait workload-key u:B)" ]] &&
  ok "k8s/apply.sh waits 90 s for the running sandboxes before a new user-token key signs" || bad "k8s/apply.sh: the wait for the running sandboxes is wrong"
[[ "$r1$r2$r3$r4$r5$r6" == 011100 ]] &&
  ok "k8s/apply.sh waits for every runtime API pod (Ready, its newest loaded line); a pending pod, no pod, an older line do not pass" ||
  bad "k8s/apply.sh: the wait for the runtime API is wrong (results $r1$r2$r3$r4$r5$r6, want 011100)"
# The restart of the signers with a fake kubectl whose one annotation is a file: the kids are
# recorded only after a restart that finished, so an interrupted rotation restarts at the next run.
awk '/^restart_signers\(\) \{/ { on = 1 } on { print } on && /^\}/ { exit }' "$STG/k8s/apply.sh" >"$TMP/restart-signers.sh"
restart_case() { # restart_case <recorded kids or empty> <wanted kids> [the call that fails]: "<status> <restarts> <recorded kids>"
  local st=0
  printf '%s' "$1" >"$TMP/kids-now"; : >"$TMP/kids-restarts"
  ( FAIL="${3:-none}"
    k() {
      local all="$*"
      case "$all" in *"$FAIL"*) return 1 ;; esac
      case "$*" in
        *"get deployment ruum-server "*) jq -nc --arg v "$(cat "$TMP/kids-now")" '{metadata: {annotations: (if $v == "" then null else {"ruum.space/signing-kids": $v} end)}}' ;;
        *"get deployment ruum-gateway "*) : ;;
        *"rollout restart "*) echo x >>"$TMP/kids-restarts" ;;
        *"rollout status "*) : ;;
        *"annotate "*) printf '%s' "${all##*signing-kids=}" >"$TMP/kids-now" ;;
        *) return 1 ;;
      esac; }
    die() { exit 1; }; log() { :; }; hold_rotation_lock() { [[ "$FAIL" != lock ]] || exit 1; }
    . "$TMP/restart-signers.sh"
    restart_signers "$2" "$2" ) >/dev/null 2>&1 || st=1
  printf '%s %s %s' "$st" "$(wc -l <"$TMP/kids-restarts" | tr -d ' ')" "$(cat "$TMP/kids-now")"
}
[[ "$(restart_case A A)" == "0 0 A" && "$(restart_case A B)" == "0 1 B" && "$(restart_case "" B)" == "0 1 B" ]] &&
  ok "k8s/apply.sh restarts a signer unless its pods are known to run with the key (no record: restart)" || bad "k8s/apply.sh: the restart of the signers is wrong"
[[ "$(restart_case A B 'rollout restart')" == "1 0 A" && "$(restart_case A B 'rollout status')" == "1 1 A" &&
  "$(restart_case A B 'get deployment')" == "1 0 A" && "$(restart_case A B annotate)" == "1 1 A" && "$(restart_case "" B 'rollout status')" == "1 1 " &&
  "$(restart_case A B lock)" == "1 0 A" ]] &&
  ok "k8s/apply.sh: a restart that did not finish is not recorded, so the next run restarts the signer" || bad "k8s/apply.sh records an unfinished restart"
# The whole rotation section of k8s/apply.sh (from the seed check to the release of its lock),
# against a fake cluster in files: a kubectl that keeps the Lease with its resourceVersion, the
# ConfigMap, the two Secrets, the annotations and the key each signer's pods run with, and a
# runtime API that logs what the ConfigMap holds. It writes one line per change to $C/events. The
# hook runs once in the wait of step 2.
awk '/^\[\[ -n "\$\{STG_RUUM_WORKLOAD_TOKEN_KEY:-\}" \]\]/ { on = 1 } on { print } on && /^trap - EXIT/ { exit }' "$STG/k8s/apply.sh" |
  sed -e '/STG_GATEWAY_TELEMETRY_TOKEN/d' -e '/gwt_in/d' -e '/STG_RUNTIME_JOBS_TOKEN/d' -e '/jobs_in/d' >"$TMP/rotation.sh"
C="$TMP/rot-cluster"
cat >"$TMP/rot-kubectl.sh" <<'ROTK'
kubectl() {
  local all="$*" n rv d v
  case "$all" in
    *"get lease "*) [[ -s "$C/lease" ]] && cat "$C/lease" ;;
    *"-n ruum create -f -") [[ ! -s "$C/lease" ]] || { echo "AlreadyExists" >&2; return 1; }
      jq '.metadata.resourceVersion = "1"' >"$C/lease" ;;
    *"-n ruum replace -f -") n="$(cat)"; rv="$(jq -r .metadata.resourceVersion "$C/lease")"
      [[ "$(jq -r .metadata.resourceVersion <<<"$n")" == "$rv" ]] || { echo Conflict >&2; return 1; }
      jq --arg v "$((rv + 1))" '.metadata.resourceVersion = $v' <<<"$n" >"$C/lease" ;;
    *"get secret ruum-workload-token-key"*) if [[ -e "$C/bad-secret" ]]; then cat "$C/bad-secret"; elif [[ -s "$C/secret-$5" ]]; then jq -nc --arg v "$(base64 <"$C/secret-$5" | tr -d '\n')" '{data: {"token-key": $v}}'; fi ;;
    *"get secret "*) [[ ! -s "$C/secret-$5" ]] || jq -nc --arg v "$(base64 <"$C/secret-$5" | tr -d '\n')" '{data: {"token-key": $v}}' ;;
    *"get configmap "*) [[ ! -s "$C/cm" ]] || cat "$C/cm" ;;
    *"create configmap ruum-runtime-api-jwks"*)
      for v in "$@"; do case "$v" in
        --from-literal=workload.json=*) n="${v#*workload.json=}" ;; --from-literal=user.json=*) d="${v#*user.json=}" ;; esac; done
      jq -nc --arg w "$n" --arg u "$d" '{data: {"workload.json": $w, "user.json": $u}}' ;;
    *"apply -f -") cat >"$C/cm"; echo "$WHO publish $(kids)" >>"$C/events" ;;
    *"get deployment ruum-runtime-api"*) echo deployment.apps/ruum-runtime-api ;;
    *"get deployment "*) d="$5"; [[ "$d" != ruum-server || ! -e "$C/bad-server" ]] || { cat "$C/bad-server"; return 0; }
      jq -nc --arg v "$(cat "$C/kids-$d" 2>/dev/null)" --arg s "$(cat "$C/since-$d" 2>/dev/null)" '{metadata: {annotations: (if $v == "" then null else {"ruum.space/signing-kids": $v, "ruum.space/signing-since": $s} end)}, spec: {template: {spec: {volumes: [{name: "workload-key"}]}}}}' ;;
    *"get pods -l app=ruum-server"*) if [[ -e "$C/bad-pods" ]]; then cat "$C/bad-pods"; else echo '{"items":[{"metadata":{"name":"srv-1"},"status":{"phase":"Running"}}]}'; fi ;;
    *"get pod srv-1"*) printf True ;;
    *"logs srv-1"*) [[ -e "$C/old-core" ]] || echo "the key sets are loaded $(kids)" ;;
    *"get pods -l app=ruum-runtime-api"*) echo '{"items":[{"metadata":{"name":"rt-1"},"status":{"phase":"Running"}}]}' ;;
    *"get pod rt-1"*) printf True ;;
    *"logs rt-1"*) [[ -e "$C/old-runtime" ]] || echo "the key sets are loaded $(kids)" ;;
    *"rollout restart deployment/"*) [[ ! -e "$C/fail-restart" ]] || return 1
      d="${all##*deployment/}"
      cp "$C/secret-ruum-workload-token-key" "$C/runs-$d-w"; cp "$C/secret-ruum-gateway" "$C/runs-$d-u"
      echo "$WHO restart $d" >>"$C/events" ;;
    *"rollout status "*) : ;;
    *"annotate deployment/"*) d="${all#*deployment/}"; printf '%s' "${all##*signing-kids=}" >"$C/kids-${d%% *}"
      v="${all#*signing-since=}"; printf '%s' "${v%% *}" >"$C/since-${d%% *}" ;;
    *"delete secret "*) : ;;
    *) echo "fake kubectl: $all" >&2; return 1 ;;
  esac
}
k() { kubectl "$@"; }
kids() { jq -r '[(.data["workload.json"], .data["user.json"]) | fromjson | .keys[].kid] | join(",")' "$C/cm"; }
secret() { local v; v="$(sed -n 's/^token-key=//p')"; [[ -z "$v" ]] || { printf '%s' "$v" >"$C/secret-$2"; echo "$WHO secret $2" >>"$C/events"; }; }
log() { case "$*" in "key rotation: waiting"*) [[ -z "${HOOK:-}" ]] || { local h="$HOOK"; HOOK=""; eval "$h"; } ;; esac; }
die() { echo "$*" >&2; exit 1; }
ROTK
rot_run() { # rot_run <who> <workload seed> [hook]: one platform step's rotation section; its exit status
  env C="$C" WHO="$1" STG_RUUM_WORKLOAD_TOKEN_KEY="$2" HOOK="${3:-}" STG_GATEWAY_TOKEN_KEY="$seed_u" STG_PG_RUUM_GATEWAY_PASSWORD=x \
    STG_EGRESS_CONTROL_TOKEN=x APPLY_KEY_WAIT_SECONDS=0 APPLY_KEY_WAIT_PAUSE=0 HERE="$STG/k8s" STG="$STG" TMP="$TMP" bash -c '
    set -euo pipefail; . "$STG/ops/deploy-lock.sh"; . "$TMP/rot-kubectl.sh"; . "$TMP/rotation.sh"' >"$C/out-$1" 2>&1
}
rot_reset() { # rot_reset <seed of the live Secret> <seed the signers run with> <recorded kid or empty>
  rm -rf "$C"; mkdir -p "$C"; : >"$C/events"
  printf '%s' "$1" >"$C/secret-ruum-workload-token-key"; printf '%s' "$seed_u" >"$C/secret-ruum-gateway"
  printf '%s' "$2" >"$C/runs-ruum-server-w"
  jq -nc --arg w "$(jq -c --argjson b "$kb" '{keys: (.keys + $b.keys)}' <<<"$ka")" --arg u "$ku" '{data: {"workload.json": $w, "user.json": $u}}' >"$C/cm"
  [[ -z "$3" ]] || { printf 'w:%s u:%s' "$3" "$kid_u" >"$C/kids-ruum-server"; printf 'u:%s' "$kid_u" >"$C/kids-ruum-gateway"
    echo 1000 >"$C/since-ruum-server"; echo 1000 >"$C/since-ruum-gateway"; }
}
seed_a=nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A seed_b=AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA
seed_c=ISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0-P0A seed_u=QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVpbXF1eX2A
ku="$(printf '%s' "$seed_u" | bash "$STG/k8s/ed25519-jwks.sh")" kid_u="$(jq -r '.keys[0].kid' <<<"$ku")"
kid_c="$(printf '%s' "$seed_c" | bash "$STG/k8s/ed25519-jwks.sh" | jq -r '.keys[0].kid')"
runs() { cat "$C/runs-ruum-server-w"; }
free() { [[ "$(jq -r '.spec.holderIdentity' "$C/lease")" == "" ]]; }
rot_reset "$seed_a" "$seed_a" "$kid_a"
rot_run one "$seed_b" && [[ "$(runs)" == "$seed_b" && "$(cat "$C/kids-ruum-server")" == "w:$kid_b u:$kid_u" ]] && free &&
  [[ "$(cut -d' ' -f2,3 "$C/events" | sed 's/^publish .*/publish/' | tr '\n' ';')" == "publish;secret ruum-gateway;secret ruum-workload-token-key;restart ruum-server;" ]] &&
  ok "key rotation: publish, signing Secrets, restart of the signer whose key changed, and the lock is free after it" || bad "key rotation: wrong steps: $(tr '\n' ';' <"$C/events") $(tail -3 "$C/out-one")"
rot_reset "$seed_b" "$seed_a" ""
rot_run one "$seed_b" && [[ "$(runs)" == "$seed_b" && "$(cat "$C/kids-ruum-server")" == "w:$kid_b u:$kid_u" ]] &&
  ok "key rotation: Secret B, a signer that still runs with A and no record: the next step restarts it" || bad "key rotation: a signer without a record keeps its old key: $(tail -3 "$C/out-one")"
rot_reset "$seed_a" "$seed_a" "$kid_a"; touch "$C/fail-restart"
rot_run one "$seed_b" && r1=0 || r1=1
f1="$(free && echo free)"; rm "$C/fail-restart"; : >"$C/events"
rot_run two "$seed_c" && r2=0 || r2=1
[[ "$r1$r2$f1" == 10free && "$(sed -n 1p "$C/events")" == "two restart ruum-server" && "$(sed -n 2p "$C/events")" == "two publish $kid_c,$kid_b,$kid_a,$kid_u" && "$(runs)" == "$seed_c" ]] &&
  ok "key rotation: a stopped one is finished (restart) before the next one publishes, and it freed the lock" || bad "key rotation: a stopped one is not finished first ($r1$r2$f1): $(tr '\n' ';' <"$C/events")"
# Quick rotations (independent Kimi review of RT-SEC, finding 3): A to B to C at once keeps A,
# whose tokens may still be valid; once the signers ran 20 minutes with C, a plain step drops it.
rot_reset "$seed_a" "$seed_a" "$kid_a"
rot_run one "$seed_b" && rot_run two "$seed_c" && r1=0 || r1=1
p2="$(kids_of() { jq -r '.data["workload.json"] | fromjson | [.keys[].kid] | join(",")' "$C/cm"; }; kids_of
  echo $(( $(date -u +%s) - 1100 )) | tee "$C/since-ruum-server" >"$C/since-ruum-gateway"; rot_run three "$seed_c"; kids_of
  echo $(( $(date -u +%s) - 1300 )) | tee "$C/since-ruum-server" >"$C/since-ruum-gateway"; rot_run four "$seed_c"; kids_of)"
[[ "$r1" == 0 && "$p2" == "$kid_c,$kid_b,$kid_a"$'\n'"$kid_c,$kid_b,$kid_a"$'\n'"$kid_c,$kid_b" ]] &&
  ok "key rotation: two quick rotations keep the first key until its tokens are over (20 minutes)" || bad "key rotation: a key is dropped too early or never ($r1): $p2"
# Four keys whose tokens may still be valid: a fifth is refused before any change; the same
# rotation passes once the signers ran 20 minutes with their key (Kimi review 4 of RT-SEC).
four_keys() { rot_reset "$seed_b" "$seed_b" "$kid_b"
  jq -nc --arg w "$(jq -c --argjson b "$kb" --argjson o "$k4" '{keys: ($b.keys + .keys + $o.keys[0:2])}' <<<"$ka")" --arg u "$ku" '{data: {"workload.json": $w, "user.json": $u}}' >"$C/cm"; cp "$C/cm" "$C/cm-before"; }
four_keys; date -u +%s | tee "$C/since-ruum-server" >"$C/since-ruum-gateway"
rot_run one "$seed_c" && r1=0 || r1=1
[[ "$r1" == 1 && ! -s "$C/events" && "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_b" ]] && cmp -s "$C/cm" "$C/cm-before" && free && f1=unchanged || f1=changed
echo 1000 | tee "$C/since-ruum-server" >"$C/since-ruum-gateway"
rot_run two "$seed_c" && r2=0 || r2=1
[[ "$r1$r2$f1" == 10unchanged && "$(runs)" == "$seed_c" && "$(sed -n 1p "$C/events")" == "two publish $kid_c,$kid_b,$kid_u" ]] &&
  ok "key rotation: a fifth key is refused while four may be in use, and passes after 20 minutes" || bad "key rotation: the limit of four keys is wrong ($r1$r2$f1): $(tr '\n' ';' <"$C/events") $(tail -3 "$C/out-two")"
# A Deployment ruum-server that cannot be read never counts as a core without the workload key.
f1=""
for bad_doc in 'not json' '{}' '[]' '{"spec":{"template":{"spec":{"volumes":"bad"}}}}' '{"spec":{"template":{"spec":{"volumes":["bad"]}}}}' \
  '{"spec":{"template":{"spec":{"volumes":false}}}}' '{"spec":{"template":{"spec":{"volumes":null}}}}' '{"spec":{"template":{"spec":{"volumes":[{"name":""}]}}}}'; do
  rot_reset "$seed_a" "$seed_a" "$kid_a"; printf '%s' "$bad_doc" >"$C/bad-server"
  rot_run one "$seed_b" && f1+=passed
  [[ "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_a" ]] && ! grep -qE 'secret|publish|restart' "$C/events" || f1+=changed
done
[[ -z "$f1" ]] && ok "key rotation: an unreadable Deployment ruum-server stops it before any key changes" || bad "key rotation: goes on with an unreadable Deployment ruum-server ($f1)"
# The same for a signing Secret that exists but cannot be read: it is not a first install.
f1=""
for bad_doc in 'not json' '[]' '{}' '{"data":{}}' '{"data":{"token-key":7}}' '{"data":{"token-key":""}}'; do
  rot_reset "$seed_a" "$seed_a" "$kid_a"; printf '%s' "$bad_doc" >"$C/bad-secret"
  rot_run one "$seed_b" && f1+=passed
  [[ ! -s "$C/events" && "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_a" ]] || f1+=changed
done
rot_reset "$seed_a" "$seed_a" "$kid_a"; rm "$C/secret-ruum-workload-token-key"
rot_run one "$seed_b" && [[ "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_b" ]] || f1+=first-install
[[ -z "$f1" ]] && ok "key rotation: an unreadable signing Secret stops it before any change; an absent one is a first install" || bad "key rotation: an unreadable signing Secret ($f1): $(tail -3 "$C/out-one")"
# An existing ConfigMap that cannot be read is not "no keys": a plain step and a rotation stop.
f1="" kj="$(jq -c . <<<"$ka")"
for bad_doc in '{}' '{"data":{}}' '{"data":{"workload.json":null,"user.json":null}}' '{"data":{"workload.json":false,"user.json":"x"}}' 'not json' \
  "$(jq -nc --arg u "$ku" '{data: {"workload.json": "{\"keys\":false}", "user.json": $u}}')" "$(jq -nc --arg u "$ku" '{data: {"workload.json": "{\"keys\":[]}", "user.json": $u}}')" \
  "$(jq -nc --arg w "$(jq -c '.keys += [{}]' <<<"$kj")" --arg u "$ku" '{data: {"workload.json": $w, "user.json": $u}}')" \
  "$(jq -nc --arg w "$(jq -c '.keys[0].x = "short"' <<<"$kj")" --arg u "$ku" '{data: {"workload.json": $w, "user.json": $u}}')"; do
  for seed in "$seed_a" "$seed_b"; do
    rot_reset "$seed_a" "$seed_a" "$kid_a"; printf '%s' "$bad_doc" >"$C/cm"
    rot_run one "$seed" && f1+=passed
    [[ ! -s "$C/events" && "$(cat "$C/cm")" == "$bad_doc" && "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_a" ]] || f1+=changed
  done
done
[[ -z "$f1" ]] && ok "key rotation: an unreadable ConfigMap of the key sets stops the step before any change" || bad "key rotation: an unreadable ConfigMap ($f1): $(tail -3 "$C/out-one")"
# A pod list with an odd entry never counts as "every pod has the key".
f1=""
for bad_doc in 'not json' '{}' '{"items":[{"metadata":{"name":" "},"status":{"phase":"Running"}}]}' '{"items":[{"metadata":{"name":"srv-1"},"status":{"phase":"Running"}},{"metadata":{"name":" "},"status":{"phase":"Running"}}]}' \
  '{"items":[{"metadata":{"name":"srv-1"},"status":{"phase":"Running"}},{"metadata":{"name":"srv-2"}}]}' '{"items":[]}'; do
  rot_reset "$seed_a" "$seed_a" "$kid_a"; printf '%s' "$bad_doc" >"$C/bad-pods"
  rot_run one "$seed_b" && f1+=passed
  [[ "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_a" ]] && ! grep -qE 'secret|publish|restart' "$C/events" || f1+=changed
done
[[ -z "$f1" ]] && ok "key rotation: an odd or empty list of the core's pods stops it before any key changes" || bad "key rotation: an odd pod list ($f1): $(tail -3 "$C/out-one")"
# Another holder's Lease that cannot be judged is never taken; a released or expired one is.
f1="" now_l="$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)"
for spec in '{"holderIdentity":"other","leaseDurationSeconds":900,"renewTime":"soon"}' '{"holderIdentity":"other","leaseDurationSeconds":900}' "{\"holderIdentity\":\"other\",\"renewTime\":\"$now_l\"}" \
  "{\"holderIdentity\":\"other\",\"leaseDurationSeconds\":\"900\",\"renewTime\":\"$now_l\"}" "{\"holderIdentity\":false,\"leaseDurationSeconds\":900,\"renewTime\":\"$now_l\"}" 'false' \
  "{\"holderIdentity\":\"other\",\"leaseDurationSeconds\":900,\"renewTime\":\"$now_l\"}"; do
  rot_reset "$seed_a" "$seed_a" "$kid_a"; jq -nc --argjson s "$spec" '{metadata: {resourceVersion: "7"}, spec: $s}' >"$C/lease"; cp "$C/lease" "$C/lease-before"
  rot_run one "$seed_b" && f1+=passed
  [[ ! -s "$C/events" ]] && cmp -s "$C/lease" "$C/lease-before" || f1+=changed
done
for spec in '{"holderIdentity":""}' '{}' '{"holderIdentity":"other","leaseDurationSeconds":900,"renewTime":"2026-01-01T00:00:00.000000Z"}'; do
  rot_reset "$seed_a" "$seed_a" "$kid_a"; jq -nc --argjson s "$spec" '{metadata: {resourceVersion: "7"}, spec: $s}' >"$C/lease"
  rot_run one "$seed_b" || f1+=refused
done
[[ -z "$f1" ]] && ok "key rotation: a Lease that is held or cannot be read is not taken; a released or expired one is" || bad "key rotation: the Lease ($f1): $(tail -3 "$C/out-one")"
# A core that did not load the new key stops the rotation before the signing Secrets.
rot_reset "$seed_a" "$seed_a" "$kid_a"; touch "$C/old-core"
rot_run one "$seed_b" && r1=0 || r1=1
[[ "$r1" == 1 && "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_a" ]] && ! grep -qE 'secret|restart' "$C/events" && grep -q 'srv-1' "$C/out-one" &&
  ok "key rotation: a core that does not name the key stops it before any key changes" || bad "key rotation: goes on without the core ($r1): $(tail -3 "$C/out-one")"
rot_reset "$seed_b" "$seed_b" ""; touch "$C/old-runtime"
rot_run one "$seed_b" && r1=0 || r1=1
rot_run two "$seed_c" && r2=0 || r2=1
[[ "$r1$r2" == 01 && ! -e "$C/kids-ruum-server" && "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_b" ]] && ! grep -q restart "$C/events" &&
  ok "key rotation: with a runtime API that does not name its keys a plain step passes without a restart, and a rotation stops before any key changes" || bad "key rotation: wrong next to an older runtime API ($r1$r2)"
# Two platform steps at once: the second starts in the first one's wait and is refused before it
# changes anything; a step that lost the lock stops before it writes a signing Secret.
export -f rot_run; export seed_u STG TMP
rot_reset "$seed_a" "$seed_a" "$kid_a"
rot_run one "$seed_b" "rot_run two $seed_c && echo ran >\$C/second || echo refused >\$C/second" && r1=0 || r1=1
[[ "$r1" == 0 && "$(cat "$C/second")" == refused && "$(runs)" == "$seed_b" ]] && ! grep -q '^two ' "$C/events" && grep -q 'key rotation lock' "$C/out-two" &&
  ok "key rotation: a second platform step is refused before it changes anything" || bad "key rotation: two platform steps overlap ($r1): $(tr '\n' ';' <"$C/events")"
rot_reset "$seed_a" "$seed_a" "$kid_a"
rot_run one "$seed_b" 'jq ".spec.holderIdentity = \"other\"" "$C/lease" >"$C/lease2"; mv "$C/lease2" "$C/lease"' && r1=0 || r1=1
[[ "$r1" == 1 && "$(cat "$C/secret-ruum-workload-token-key")" == "$seed_a" && "$(jq -r .spec.holderIdentity "$C/lease")" == other ]] && ! grep -q secret "$C/events" &&
  ok "key rotation: a step that lost the lock stops before the signing Secrets and leaves the other's lock" || bad "key rotation: a step that lost the lock goes on ($r1)"
grep -qF "'the key sets are loaded'" "$STG/k8s/apply.sh" && grep -qF '"the key sets are loaded"' "$ROOT/crates/ruum-runtime-api/src/keys.rs" &&
  grep -qF '"the key sets are loaded"' "$ROOT/crates/ruum-server/src/wiring.rs" &&
  ok "k8s/apply.sh waits for the runtime API's and the core's own log line of the loaded key sets" || bad "the log line k8s/apply.sh waits for differs from crates/ruum-runtime-api/src/keys.rs or crates/ruum-server/src/wiring.rs"
# The core before the runtime API (T-272 point 2): step 3a with the live runtime API's image, then
# step 3b with this commit's; on a rollback the other way round (review of RT-DEPLOY, 1); the live
# record is read under the lock.
dc="$STG/ops/deploy-chart.sh"
l3a="$(grep -nF 'values "$tmp/values-core.json" "$live_rtapi" core-first' "$dc" | cut -d: -f1)"
l3a2="$(grep -nF 'rollout "$tmp/values-core.json" "the core"' "$dc" | cut -d: -f1)"
l3b="$(grep -nF 'values "$tmp/values.json" "$rtapi"' "$dc" | cut -d: -f1)"
lrd="$(grep -nF "live_rtapi=\"\$(kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.runtimeApi}'" "$dc" | cut -d: -f1)"
llk="$(grep -nF 'ruum_lock_acquire "$holder"' "$dc" | head -1 | cut -d: -f1)"
[[ -n "$l3a" && -n "$l3a2" && -n "$l3b" && -n "$lrd" && -n "$llk" && "$llk" -lt "$lrd" && "$lrd" -lt "$l3a" && "$l3a" -lt "$l3a2" && "$l3a2" -lt "$l3b" ]] &&
  ok "deploy-chart.sh rolls out the core (with the live runtime API) before the new runtime API, under the lock" || bad "deploy-chart.sh does not roll out the core first ($llk $lrd $l3a $l3a2 $l3b)"
grep -qF 'lost the deploy lock after step 3a' "$dc" && ok "deploy-chart.sh renews the lock between the two steps" || bad "deploy-chart.sh does not renew the lock between the two steps"
# The runtime API only from an image that holds it (its label), and a live one is removed only
# on a stated rollback (review of RT-DEPLOY, 1).
grep -qF 'label="$(ghcr_label "$gateway" space.ruum.runtime-api)" || die' "$dc" && grep -qF '[[ "$label" == /app/ruum-runtime-api ]]' "$dc" &&
  grep -qxF 'LABEL space.ruum.runtime-api="/app/ruum-runtime-api"' "$ROOT/deploy/images/ruum-gateway.Dockerfile" &&
  ok "deploy-chart.sh runs the runtime API only from a ruum-gateway image whose label names its binary (the Dockerfile sets it)" || bad "deploy-chart.sh does not check that the image holds the runtime API"
lrg="$(grep -nF 'if [[ -z "$rtapi" && -n "$live_rtapi" ]]; then' "$dc" | cut -d: -f1)"
[[ -n "$lrg" && "$lrg" -gt "$lrd" && "$lrg" -lt "$l3a" ]] && grep -qF 'only a rollback (--rollback) to a commit from before card RT-DEPLOY removes the runtime API' "$dc" &&
  ok "deploy-chart.sh removes a live runtime API only on a rollback (under the lock, before helm)" || bad "deploy-chart.sh can remove a live runtime API on a deploy"
# The same as behaviour: step 3 of deploy-chart.sh (from the rollout function to the end) with a
# fake helm: the order of the two steps both ways, the revision a failed step 3b goes back to
# (also on a retry after step 3a: Kimi review of RT-DEPLOY, 7), a history that cannot be read, a
# first install, a lost lock.
rb="$TMP/rtapi-rollback"; mkdir -p "$rb/bin"
cat >"$rb/bin/helm" <<'EOF'
#!/usr/bin/env bash
prev="" rev="" f=""
for a in "$@"; do
  [[ "$prev" == --revision ]] && rev="$a"
  [[ "$prev" == --values ]] && f="$a"
  prev="$a"
done
case "$1" in
  history) echo "helm history" >>"$RB/calls"
    case "$(cat "$RB/history")" in notfound) echo 'Error: release: not found' >&2; exit 1 ;; down) echo 'Error: the server is down' >&2; exit 1 ;; *) cat "$RB/history" ;; esac ;;
  get) if [[ -n "$rev" ]]; then cat "$RB/values-$rev"; else cat "$RB/values-live"; fi ;;
  upgrade) echo "helm upgrade $(basename "$f") $(jq -c '{s: .images.server, r: .images.runtimeApi, st: .deployStep} + (if .server.peerTenantAlsoInternal then {p: true} else {} end) + (if .jobs == null or .jobs.scheduler == null then {} else {j: "\(.jobs.scheduler)/\(.jobs.accept)"} end)' "$f")" >>"$RB/calls"
    [[ "$f" == */values-last.json ]] && exit "$(cat "$RB/fail3c" 2>/dev/null || echo 0)"
    [[ "$f" == */values.json ]] && exit "$(cat "$RB/fail3b")"; exit 0 ;;
  rollback) echo "helm rollback $3" >>"$RB/calls"; exit "$(cat "$RB/rollback-rc")" ;;
esac
EOF
printf '#!/usr/bin/env bash\nexit 0\n' >"$rb/bin/kubectl"; chmod +x "$rb/bin/helm" "$rb/bin/kubectl"
awk '/^# rollout <values file> <what>/ {on=1} on && /^kubectl -n ruum get configmap ruum-release -o jsonpath=.\{\.data\.commit\}/ {exit} on' "$dc" >"$rb/part.sh"
H2='[{"revision":40,"status":"superseded"},{"revision":41,"status":"failed"},{"revision":42,"status":"deployed"}]'
echo '{"commit":"c-older","deployStep":""}' >"$rb/values-40"; echo '{"commit":"c-live"}' >"$rb/values-42"
echo '{"commit":"c-live","images":{"server":"live-server","runtimeApi":"old-rt"}}' >"$rb/values-live"; cp "$rb/values-live" "$rb/values-live-plain"
rbn=0
# The scheduled jobs (card JOBS-1) stay out of these cases (JOBS unset); the ones below set JOBS (this
# release's: true or false) and LIVE_JOBS (ruum-release).
rbrun() { # rbrun <history> <fail3b> <rollback rc> [<lock rc> [<rollback mode> [<live rt> [<this rt>]]]]
  rbn=$((rbn + 1))
  printf '%s' "$1" >"$rb/history"; echo "$2" >"$rb/fail3b"; echo "$3" >"$rb/rollback-rc"; : >"$rb/calls"; mkdir -p "$rb/tmp$rbn"
  RB="$rb" LOCK_RC="${4:-0}" RBK="${5:-0}" LRT="${6-old-rt}" TRT="${7-new-rt}" PATH="$rb/bin:$PATH" bash -c 'set -euo pipefail
    die() { echo "DIE $*" >&2; exit 1; }; values() { jq -n --argjson p "$peer_compat" --arg r "$2" --arg st "${3:-}" "{images: {server: \"this-server\", runtimeApi: \$r}, deployStep: \$st, server: {peerTenantAlsoInternal: \$p}} + (if \"${JOBS:-}\" == \"\" then {} else {jobs: {scheduler: $jobs_scheduler, accept: $jobs_accept}} end)" >"$1"; }
    jobs="${JOBS:-false}" jobs_scheduler="${JOBS:-false}" jobs_accept="${JOBS:-false}" live_jobs="${LIVE_JOBS:-}"
    ghcr_label() { [[ "$2" == space.ruum.peer-tenant-listener ]] || return 1; case "$1" in down*) return 1 ;; before*) : ;; *) echo 8496 ;; esac; }; peer_compat=false
    ruum_lock_renew() { return "$LOCK_RC"; }
    STG=/x; tmp="$1"; holder=h; commit=c-this; rollback=$RBK; live_rtapi=$LRT; rtapi=$TRT; source "$2"' _ "$rb/tmp$rbn" "$rb/part.sh" >"$rb/out" 2>&1
}
rbcalls() { tr '\n' '|' <"$rb/calls"; }
rbrun "$H2" 0 0
[[ "$(rbcalls)" == 'helm history|helm upgrade values-core.json {"s":"this-server","r":"old-rt","st":"core-first"}|helm upgrade values.json {"s":"this-server","r":"new-rt","st":""}|' ]] &&
  ok "a deploy: step 3a is this core with the live runtime API, step 3b this runtime API (fake helm)" || bad "the deploy order: $(rbcalls) $(cat "$rb/out")"
rbrun "$H2" 1 0
grep -qF 'helm rollback 42' "$rb/calls" && grep -qF 'went back to revision 42' "$rb/out" &&
  ok "a failed step 3b goes back to the revision before the deploy, skipping a failed one (fake helm)" || bad "a failed step 3b does not go back: $(rbcalls) $(cat "$rb/out")"
echo '{"commit":"c-this","deployStep":"core-first"}' >"$rb/values-42"
rbrun "$H2" 1 0
grep -qF 'helm rollback 40' "$rb/calls" &&
  ok "a retry after step 3a (the newest revision is this commit's half-changed pair) goes back to the release before it (Kimi 7)" || bad "a retry after step 3a goes back to: $(rbcalls) $(cat "$rb/out")"
echo '{"commit":"c-other","deployStep":"core-first"}' >"$rb/values-42"
rbrun "$H2" 1 0
grep -qF 'helm rollback 40' "$rb/calls" &&
  ok "a deploy after another commit's step 3a stopped goes back to the full release before it (Kimi re-check 1)" || bad "after another commit's step 3a: $(rbcalls) $(cat "$rb/out")"
echo '{"commit":"c-other","deployStep":"core-first"}' >"$rb/values-40"
rbrun "$H2" 0 0
grep -qF 'no full release in the helm history' "$rb/out" && ! grep -q 'helm upgrade' "$rb/calls" &&
  ok "a history without a full release that does not reach revision 1 stops before step 3a (never 'first')" || bad "a truncated history: $(rbcalls) $(cat "$rb/out")"
echo '{"commit":"c-this","deployStep":"core-first"}' >"$rb/values-1"; echo '{"commit":"c-this","deployStep":"core-first"}' >"$rb/values-2"
rbrun '[{"revision":1,"status":"superseded"},{"revision":2,"status":"deployed"}]' 1 0
grep -qF 'on this first install' "$rb/out" &&
  ok "a first install that stopped after step 3a (history from revision 1, step 3a only) is still a first install" || bad "an interrupted first install: $(rbcalls) $(cat "$rb/out")"
echo '{"commit":"c-older","deployStep":""}' >"$rb/values-40"
echo '{"commit":"c-live"}' >"$rb/values-42"
rbrun "$H2" 1 1
grep -qF 'the state of ruum is unknown' "$rb/out" && ok "a failed rollback after step 3b says the state is unknown" || bad "a failed rollback after step 3b: $(cat "$rb/out")"
rbrun down 0 0
grep -qF 'cannot read helm history ruum' "$rb/out" && ! grep -q 'helm upgrade' "$rb/calls" &&
  ok "a helm history that cannot be read stops before step 3a" || bad "an unreadable helm history: $(rbcalls) $(cat "$rb/out")"
rbrun '[{"revision":3,"status":"failed"}]' 0 0
grep -qF 'gave no deployed revision' "$rb/out" && ! grep -q 'helm upgrade' "$rb/calls" &&
  ok "a helm history without a deployed revision stops before step 3a" || bad "a history without a deployed revision: $(rbcalls) $(cat "$rb/out")"
rbrun notfound 1 0
grep -qF 'on this first install helm goes back to step 3a when its own rollback works' "$rb/out" && ! grep -q 'helm rollback' "$rb/calls" &&
  ok "a failed step 3b of a first install says the core runs alone" || bad "a failed first install: $(rbcalls) $(cat "$rb/out")"
rbrun "$H2" 0 0 1
grep -qF 'lost the deploy lock after step 3a: the new core runs next to the old runtime API' "$rb/out" && [[ "$(grep -c 'helm upgrade' "$rb/calls")" == 1 ]] && ! grep -q 'helm rollback' "$rb/calls" &&
  ok "a lost lock after step 3a changes nothing more and says the core runs next to the old runtime API" || bad "a lost lock after step 3a: $(rbcalls) $(cat "$rb/out")"
# A rollback to a commit from before RT-DEPLOY: first the live core without the runtime API (the
# live release's own values), then this commit's core (review of RT-DEPLOY, 1).
rbrun "$H2" 0 0 0 1 old-rt ''
[[ "$(rbcalls)" == 'helm history|helm upgrade values-rtapi.json {"s":"live-server","r":"","st":"runtime-api-first","j":"false/false"}|helm upgrade values.json {"s":"this-server","r":"","st":""}|' ]] &&
  ok "a rollback: step 3a is the live core with this commit's runtime API (none before RT-DEPLOY), step 3b this core (fake helm)" || bad "the rollback order: $(rbcalls) $(cat "$rb/out")"
rbrun "$H2" 0 0 1 1 new-rt old-rt
grep -qF 'lost the deploy lock after step 3a: the live core runs next to the runtime API of c-this (old-rt)' "$rb/out" &&
  ok "a lost lock in a rollback after step 3a says which pair runs" || bad "a lost lock in a rollback: $(cat "$rb/out")"
rbrun "$H2" 0 0 0 0 new-rt new-rt
[[ "$(rbcalls)" == 'helm upgrade values.json {"s":"this-server","r":"new-rt","st":""}|' ]] &&
  ok "a redeploy whose runtime API is live takes one step (fake helm)" || bad "a redeploy: $(rbcalls) $(cat "$rb/out")"
# A runtime API from before the peer/tenant listener (its image has no label): the core keeps the
# route on 8493 while one runs next to it, in both directions (independent Kimi review of
# RT-SEC, finding 1).
rbrun "$H2" 0 0 0 0 before-rt new-rt
[[ "$(rbcalls)" == 'helm history|helm upgrade values-core.json {"s":"this-server","r":"before-rt","st":"core-first","p":true}|helm upgrade values.json {"s":"this-server","r":"new-rt","st":"","p":true}|helm upgrade values-last.json {"s":"this-server","r":"new-rt","st":""}|' ]] &&
  ok "a deploy over an older runtime API keeps peer/tenant on 8493 in steps 3a and 3b, and step 3c takes it off" || bad "the deploy over an older runtime API: $(rbcalls) $(cat "$rb/out")"
echo 1 >"$rb/fail3c"
rbrun "$H2" 0 0 0 0 before-rt new-rt && r1=0 || r1=1
[[ "$r1" == 1 ]] && grep -qF 'still answers peer/tenant on 8493 too (backlog T-275); run deploy.sh again' "$rb/out" && ! grep -q 'helm rollback' "$rb/calls" &&
  ok "a failed step 3c says that the release runs and what is left" || bad "a failed step 3c ($r1): $(rbcalls) $(cat "$rb/out")"
rm "$rb/fail3c"
rbrun "$H2" 0 0 0 1 new-rt before-rt
[[ "$(rbcalls)" == 'helm history|helm upgrade values-before.json {"s":"live-server","r":"old-rt","st":"peer-tenant-compat","p":true}|helm upgrade values-rtapi.json {"s":"live-server","r":"before-rt","st":"runtime-api-first","p":true,"j":"false/false"}|helm upgrade values.json {"s":"this-server","r":"before-rt","st":""}|' ]] &&
  ok "a rollback to an older runtime API gives the live core peer/tenant on 8493 before that runtime API starts" || bad "the rollback to an older runtime API: $(rbcalls) $(cat "$rb/out")"
rbrun "$H2" 0 0 0 0 down-rt new-rt && r1=0 || r1=1
[[ "$r1" == 1 ]] && ! grep -q 'helm upgrade' "$rb/calls" &&
  ok "a registry error while reading the runtime API's label stops before step 3a" || bad "a registry error in step 3 ($r1): $(rbcalls)"
# The label of the server image decides whether the chart gives it the TLS control port of the egress
# proxies (integration of run 44), in every values file.
awk '/^egress_control_tls\(\) \{/ {on=1} on {print} on && /^}/ {exit}' "$dc" >"$rb/egress.sh"
awk '/^values\(\) \{/ {on=1} on {print} on && /^}/ {exit}' "$dc" >>"$rb/egress.sh"
egl() { # egl <image>: the server values of deploy-chart.sh for this image
  bash -c 'set -euo pipefail; die() { echo "DIE $*" >&2; exit 1; }
    ghcr_label() { [[ "$2" == space.ruum.egress-control ]] || return 1; case "$1" in down) return 1 ;; before) : ;; odd) echo 1 ;; *) echo tls ;; esac; }
    source "$2"; server="$1" edge=e gateway=g egress=x supervisor=s commit=c previous_value=p acme="" acme_email="" peer_compat=false jobs_enabled=true jobs_scheduler=true jobs_accept=true
    egress_tls="$(egress_control_tls "$server")" || exit 1
    values "$3" rt; jq -c .server "$3"' _ "$1" "$rb/egress.sh" "$rb/egress-values.json" 2>&1
}
[[ "$(egl now)" == '{"peerTenantAlsoInternal":false,"egressControlTls":true}' && "$(egl before)" == '{"peerTenantAlsoInternal":false,"egressControlTls":false}' ]] &&
  [[ "$(egl down)" == *"cannot read the labels"* && "$(egl odd)" == *"an odd space.ruum.egress-control label"* ]] &&
  grep -qxF 'LABEL space.ruum.egress-control="tls"' "$ROOT/deploy/images/ruum-server.Dockerfile" && grep -qxF 'egress_tls="$(egress_control_tls "$server")" || exit 1' "$dc" &&
  ok "a release gives the TLS control port only to a server image that says it knows it" || bad "the egress control label: now $(egl now), before $(egl before), down $(egl down), odd $(egl odd)"
# The scheduled jobs (card JOBS-1, backlog O-83): j is "<the scheduler in the runtime API>/<ruum-server
# takes jobs>". ruum-server takes them only after a step in which this runtime API has the scheduler.
jobs_case() { # jobs_case <what> <calls after the history> <JOBS> <LIVE_JOBS> <rbrun arguments>
  local what="$1" want="$2" j="$3" l="$4"; shift 4
  JOBS="$j" LIVE_JOBS="$l" rbrun "$@" || true
  [[ "$(sed '/^helm history$/d; s/^helm upgrade values-\{0,1\}//; s/\.json {.*"j":"\(.*\)"}$/:\1/; s/\.json {.*/:-/' "$rb/calls" | sed 's/^:/full:/' | tr '\n' ' ')" == "$want " ]] && ok "$what" || bad "$what: $(rbcalls) $(cat "$rb/out")"
}
jobs_case "jobs go on in a deploy: the scheduler first (3a, 3b), ruum-server takes them in step 3c" \
  "core:true/false full:true/false last:true/true" true "" "$H2" 0 0 0 0 old-rt new-rt
jobs_case "jobs go on without a new runtime API image: two steps too" "full:true/false last:true/true" true off "$H2" 0 0 0 0 new-rt new-rt
jobs_case "a deploy after one that stopped before step 3c takes the last step" "full:true/false last:true/true" true scheduler "$H2" 0 0 0 0 new-rt new-rt
jobs_case "jobs that are on stay on in every step" "core:true/true full:true/true" true on "$H2" 0 0 0 0 old-rt new-rt
jobs_case "jobs that are on: a redeploy takes one step" "full:true/true" true on "$H2" 0 0 0 0 new-rt new-rt
# Kimi review 2 of JOBS-1, finding 1: off in the other order, also in a deploy and a redeploy.
jobs_case "jobs go off in a deploy: ruum-server stops taking them first (3a), then the scheduler goes (3b)" "core:true/false full:false/false" false on "$H2" 0 0 0 0 old-rt new-rt
jobs_case "jobs go off with the same runtime API: two steps too" "jobs-off:true/false full:false/false" false on "$H2" 0 0 0 0 new-rt new-rt
jobs_case "a failed last step of that goes back to the release before the deploy" "jobs-off:true/false full:false/false helm rollback 42" false on "$H2" 1 0 0 0 new-rt new-rt
jobs_case "jobs that are off stay off in one step" "full:false/false" false off "$H2" 0 0 0 0 new-rt new-rt
echo '{"commit":"c-live","images":{"server":"live-server","runtimeApi":"new-rt"},"jobs":{"enabled":true,"scheduler":true,"accept":true}}' >"$rb/values-live"
jobs_case "a rollback to a runtime API without the scheduler: the live core stops taking jobs first" \
  "before:true/false rtapi:false/false full:false/false" false on "$H2" 0 0 0 1 new-rt old-rt
jobs_case "a rollback to a runtime API with the scheduler keeps jobs on" "rtapi:true/true full:true/true" true on "$H2" 0 0 0 1 new-rt old-rt
cp "$rb/values-live-plain" "$rb/values-live"
jobs_case "a failed step 3b leaves ruum-server without jobs and goes back" "core:true/false full:true/false helm rollback 42" true "" "$H2" 1 0 0 0 old-rt new-rt
echo 1 >"$rb/fail3c"
JOBS=true LIVE_JOBS="" rbrun "$H2" 0 0 0 0 old-rt new-rt && r1=0 || r1=1
[[ "$r1" == 1 ]] && grep -qF 'scheduled jobs are not on: an app with jobs cannot be deployed yet (card JOBS-1); run deploy.sh again' "$rb/out" &&
  ok "a failed step 3c says that jobs are not on" || bad "a failed step 3c of the jobs ($r1): $(cat "$rb/out")"
rm "$rb/fail3c"
grep -qxF 'LABEL space.ruum.job-scheduler="1"' "$ROOT/deploy/images/ruum-gateway.Dockerfile" && grep -qF 'label="$(ghcr_label "$rtapi" space.ruum.job-scheduler)" || die' "$dc" &&
  grep -qF 'jobs: { enabled: ($jobs_enabled or $jobs_scheduler), scheduler: $jobs_scheduler, accept: $jobs_accept }' "$dc" && grep -qF 'live_jobs="$(kubectl -n ruum get configmap ruum-release' "$dc" &&
  ok "the ruum-gateway image names its scheduler, and every release sets the three values of the jobs" || bad "the label or the values of the scheduled jobs are missing"
# The setting is read from this chart's values.yaml by the script's own line.
je="$(grep '^jobs_enabled="' "$dc")"
printf 'runtimeApi:\n  enabled: true\njobs:\n  # enabled: no\n  enabled: false\n\negress:\n  enabled: true\n' >"$TMP/jobs-values.yaml"
mkdir -p "$TMP/jobs-stg/charts/ruum"; cp "$TMP/jobs-values.yaml" "$TMP/jobs-stg/charts/ruum/values.yaml"
[[ "$(STG="$TMP/jobs-stg" bash -c "$je"'; echo "$jobs_enabled"')" == false && "$(STG="$STG" bash -c "$je"'; echo "$jobs_enabled"')" =~ ^(true|false)$ ]] &&
  ok "deploy-chart.sh reads jobs.enabled of the chart" || bad "deploy-chart.sh does not read jobs.enabled"
grep -qxF 'LABEL space.ruum.peer-tenant-listener="8496"' "$ROOT/deploy/images/ruum-gateway.Dockerfile" && grep -qF 'server: { peerTenantAlsoInternal: $peer, egressControlTls: $egresstls }' "$dc" &&
  ok "the ruum-gateway image names the peer/tenant listener, and every release sets server.peerTenantAlsoInternal" || bad "the label or the value of the peer/tenant listener is missing"
# The runtime API's memory limit covers the call bodies the internal gateway may hold (Kimi
# review of RT-DEPLOY, 6): HELD_BYTES_GLOBAL plus at least 128 MiB for the process.
held="$(grep -oE 'pub const HELD_BYTES_GLOBAL: usize = [0-9]+ \* 1024 \* 1024;' "$ROOT/crates/ruum-runtime-api/src/internal.rs" | grep -oE '= [0-9]+' | tr -dc '0-9')"
lim="$(sed -n '/^runtimeApi:/,/^[a-z]/p' "$STG/charts/ruum/values.yaml" | grep -oE 'limits: \{ memory: [0-9]+Mi \}' | tr -dc '0-9')"
[[ -n "$held" && -n "$lim" && "$lim" -ge $(( held + 128 )) ]] &&
  ok "the runtime API's memory limit (${lim} MiB) covers HELD_BYTES_GLOBAL (${held} MiB) and the process" || bad "the runtime API's memory limit '${lim}' is below HELD_BYTES_GLOBAL '${held}' MiB plus 128"
# The app gateway's memory limit covers its open requests, WebSockets and held requests at their
# measured worst and the bodies it reads for itself (card GW-2; charts/ruum values.yaml `gateway`,
# crates/ruum-gateway/src/own_bodies.rs), and its connection cap is above them. In hundredths of a MiB.
gwv() { sed -n '/^gateway:/,/^[a-z]/p' "$STG/charts/ruum/values.yaml" | grep -oE "^  $1: [0-9]+" | tr -dc '0-9'; }
lim="$(sed -n '/^gateway:/,/^[a-z]/p' "$STG/charts/ruum/values.yaml" | grep -oE 'limits: \{ memory: [0-9]+Mi \}' | tr -dc '0-9')"
o="$(gwv openGlobal)" w="$(gwv wsGlobal)" h="$(gwv holdGlobal)" c="$(gwv connections)"
gwb() { grep -oE "^pub const $1: usize = [0-9]+;" "$STG/../../crates/ruum-gateway/src/own_bodies.rs" | grep -oE '[0-9]+;' | tr -dc '0-9'; }
t="$(gwb TELEMETRY_BODIES)" s="$(gwb SESSION_BODIES)" r="$(gwb REPORT_BODIES)" d="$(gwb SIGN_IN_BODIES)"
[[ -n "$lim" && -n "$o" && -n "$w" && -n "$h" && -n "$c" && -n "$t" && -n "$s" && -n "$r" && -n "$d" &&
   $(( o * 110 + w * 60 + h * 20 + c * 2 + t * 30 + s * 10 + r * 2000 + d * 5 + 6400 )) -le $(( lim * 100 )) && "$c" -gt $(( o + w + h + t + s + r + d )) ]] &&
  ok "the app gateway's memory limit (${lim} MiB) covers $o open requests, $w WebSockets, $h held requests and $(( t + s + r + d )) bodies of its own at their worst; $c connections are above them" ||
  bad "the app gateway's memory limit '${lim}' MiB or its connections '$c' do not cover $o open requests, $w WebSockets, $h held requests and '$t' '$s' '$r' '$d' bodies of its own"
# The key set script keeps the seed out of files (review of RT-DEPLOY, 4).
! grep -qE 'mktemp|>"\$|<<<' "$STG/k8s/ed25519-jwks.sh" && ok "k8s/ed25519-jwks.sh writes no file and uses no here-string" || bad "k8s/ed25519-jwks.sh writes the seed to a file"
# The check fails when the app runtime runs without the runtime API, and the binding path's
# BLOCKED has its own last line.
grep -qF "the app runtime runs but the runtime API's Service ruum/ruum-runtime-api is missing" "$STG/ops/runtime-api-check.sh" &&
  grep -qF 'runtime-api-check: all checks passed (binding path BLOCKED)' "$STG/ops/runtime-api-check.sh" &&
  ok "runtime-api-check.sh: no success line without the runtime API, a BLOCKED binding path says so" || bad "runtime-api-check.sh passes without the runtime API or hides a BLOCKED binding path"
# The real-cluster checks: syntax, and the release needs their success line (fail closed).
expect 0 "ops/runtime-api-check.sh parses" bash -n "$STG/ops/runtime-api-check.sh"
grep -qF 'ops/runtime-api-check.sh' "$STG/status.sh" && grep -qF "'^runtime-api-check: all checks passed( \\(binding path BLOCKED\\))?$'" "$STG/release.sh" &&
  ok "status.sh --checks runs ops/runtime-api-check.sh and release.sh needs its success line" || bad "the release does not run or require the runtime API check"
# Card APPS-STG: node22 apps run on staging, so the release's checks run the node22 smoke check and
# the runtime API's sandbox checks for real (T-280); empty turns them back to BLOCKED.
grep -qxF '  export RUUM_STAGING_SMOKE_NODE22_READY="${RUUM_STAGING_SMOKE_NODE22_READY-1}"' "$STG/status.sh" &&
  ok "status.sh --checks runs the node22 smoke and sandbox checks by default (RUUM_STAGING_SMOKE_NODE22_READY=1)" || bad "status.sh does not turn on the node22 checks"
grep -qF 'check runtime-api "$out" "$T_SERVER_INT" open' "$STG/ops/netpol-probe.sh" && grep -qF 'for t in "$S_INT" "$S_SRV_POD" "$S_GW"; do check sandbox "$out" "$t" closed; done' "$STG/ops/netpol-probe.sh" &&
  ok "the netpol probe checks that sandboxes never reach 8493 and that the runtime API does" || bad "the netpol probe misses the runtime API paths"
# Card RT-SEC (backlog T-275): the probe proves that only the runtime API reaches the peer tenant
# listener, and that the edge, the gateway and a sandbox are refused (Service and pod address).
np="$STG/ops/netpol-probe.sh"
grep -qF 'check runtime-api "$out" "$T_PEER" open' "$np" && grep -qF 'check edge "$out" "$T_PEER" closed' "$np" && grep -qF 'check edge "$out" "$S_PEER_POD" closed' "$np" &&
  grep -qF 'check gateway "$out" "$T_PEER" closed' "$np" && grep -qF 'check gateway "$out" "$S_PEER_POD" closed' "$np" &&
  grep -qF 'check sandbox "$out" "$S_PEER_POD" closed' "$np" && grep -qF 'T_PEER=ruum-server-peer-tenant.ruum.svc.cluster.local:8496' "$np" &&
  ok "the netpol probe proves that the edge, the gateway and a sandbox cannot reach the peer tenant listener, and the runtime API can" || bad "the netpol probe misses a peer tenant listener path"

# Card INFRA-48: images.yml waits for the pushed digest before it attests it. The step's own script runs here
# with a fake docker, which finds the digest at try $FOUND_AT. The order of the steps, the scan before the
# push and the rights of the jobs: tests/workflows.sh (card CISAFE).
im="$ROOT/.github/workflows/images.yml"
bash "$HERE/workflows.sh" || bad "workflows: tests/workflows.sh failed (above)"
bash "$HERE/honest-checks.sh" || bad "honest-checks: tests/honest-checks.sh failed (above)"
dw="$(mktemp -d)"
awk '/- name: Wait for the pushed digest/ {on = 1} on && /^        run: \|/ {body = 1; next} body && !/^          / {exit} body {print substr($0, 11)}' "$im" >"$dw/step.sh"
printf '#!/usr/bin/env bash\necho "$*" >>"$DW/calls"\n[[ "$(wc -l <"$DW/calls")" -ge $FOUND_AT ]] || { echo "ERROR: not found" >&2; exit 1; }\n' >"$dw/docker"
printf '#!/usr/bin/env bash\n' >"$dw/sleep"
chmod +x "$dw/docker" "$dw/sleep"
digest_wait() { : >"$dw/calls"; rc=0; out="$(PATH="$dw:$PATH" DW="$dw" FOUND_AT="$1" IMAGE=ghcr.io/x/y DIGEST="$2" bash -e "$dw/step.sh" 2>&1)" || rc=$?; calls="$(wc -l <"$dw/calls" | tr -d ' ')"; }
d="sha256:$(printf '%064d' 0)"
digest_wait 3 "$d"
[[ "$rc:$calls" == 0:3 && "$out" != *"not found"* ]] && grep -qxF "buildx imagetools inspect ghcr.io/x/y@$d" "$dw/calls" && ok "images.yml: a digest that comes at the third try goes on to the attestation" || bad "images.yml: the wait for a late digest (exit $rc, $calls tries): $out"
digest_wait 99 "$d"
[[ "$rc:$calls" == 1:6 && "$out" == *"not found"*"did not become readable on ghcr.io"* ]] && ok "images.yml: a digest that never comes fails the job" || bad "images.yml: a digest that never comes (exit $rc, $calls tries): $out"
digest_wait 1 "main"
[[ "$rc:$calls" == 1:0 ]] && ok "images.yml: what is no digest fails at once" || bad "images.yml: took a tag for a digest (exit $rc)"
rm -rf "$dw"

if [[ $failed == 0 ]]; then echo "staging tests: all passed"; else echo "staging tests: FAILED"; fi
exit "$failed"

#!/usr/bin/env bash
# One pod per app instance (card I6-15): after a deploy, every deployment of an app has at most
# one pod in ruum-apps, across all ruum-server replicas. Read-only. In the tools container with
# the admin kubeconfig (as ops/first-sandbox-check.sh):
#
#   deploy/staging/tool.sh bash deploy/staging/ops/one-pod-check.sh [--app <app uuid>]
#
#   --app   only the pods of this app (for example the test app of ops/first-sandbox-check.sh)
#
# It lists the pods with the runtime driver's labels (ruum.managed=ruum-runtime; an app cannot
# write its pod's labels) that are not ending (no deletionTimestamp; any phase but Succeeded and
# Failed, so Unknown counts) and groups them by tenant, deployment and environment (ruum.tenant, ruum.deployment, ruum.env).
# A group with more than one pod FAILS, with its deployment, environment, the number of pods and
# of instances (ruum.instance): two instances are two replicas' starts (the bug of I6-15), two
# pods of one instance are two runs at once. Names of tenants and apps are not printed, only IDs.
#
# Exit 0: every group has one pod (also when no app runs). Exit 1: a group with more. Exit 2: the
# pods could not be read, or a counted pod lacks a well-formed tenant, deployment, environment or
# instance label (fails closed, never a pass).
set -uo pipefail
NS="${RUUM_APPS_NAMESPACE:-ruum-apps}"
app=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --app)
      [[ $# -ge 2 && "$2" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] || {
        echo "one-pod-check: --app needs an app UUID (lower case)" >&2
        exit 2
      }
      app="$2"
      shift 2
      ;;
    *)
      echo "one-pod-check: unknown argument (usage: one-pod-check.sh [--app <app uuid>])" >&2
      exit 2
      ;;
  esac
done
for t in kubectl jq; do
  command -v "$t" >/dev/null || { echo "one-pod-check: $t is missing" >&2; exit 2; }
done
SEL="ruum.managed=ruum-runtime"
[[ -n "$app" ]] && SEL="$SEL,ruum.app=$app"
json="$(kubectl -n "$NS" get pods -l "$SEL" -o json 2>/dev/null)" || {
  echo "  FAIL: the pods of $NS could not be read"
  exit 2
}
report="$(jq -r '
  def uuid: type == "string" and test("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$");
  if (.items | type) != "array" then error("no pod list") else . end
  | [.items[]
     | select(.metadata.deletionTimestamp == null)
     # Only the ended phases are left out: Pending, Running, Unknown (a lost node may still run
     # the pod) and a missing phase count.
     | select(.status.phase != "Succeeded" and .status.phase != "Failed")
     | .metadata.labels as $l
     | if ($l | type) == "object" and ($l["ruum.tenant"] | uuid) and ($l["ruum.deployment"] | uuid)
          and ($l["ruum.instance"] | uuid) and ($l["ruum.env"] == "live" or $l["ruum.env"] == "preview")
       then . else error("a pod without the driver identity labels") end
     | {key: "\($l["ruum.tenant"]) \($l["ruum.deployment"]) \($l["ruum.env"])",
        dep: $l["ruum.deployment"], env: $l["ruum.env"], instance: $l["ruum.instance"]}]
  | group_by(.key)
  | "GROUPS \(length)",
    (.[] | select(length > 1)
     | "TOO MANY deployment \(.[0].dep) env \(.[0].env): \(length) pods of \([.[].instance] | unique | length) instances")
' <<<"$json" 2>/dev/null)" || {
  echo "  FAIL: the pod list of $NS could not be read, or a pod has no identity labels"
  exit 2
}
groups="$(sed -n 's/^GROUPS //p' <<<"$report")"
[[ "$groups" =~ ^[0-9]+$ ]] || { echo "  FAIL: the pod list of $NS could not be read"; exit 2; }
if grep -q '^TOO MANY ' <<<"$report"; then
  grep '^TOO MANY ' <<<"$report" | sed 's/^TOO MANY /  FAIL: /'
  exit 1
fi
echo "  ok: one pod per deployment in $NS ($groups running)"
exit 0

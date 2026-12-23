#!/usr/bin/env bash
# Turns the internet of apps and builds off at once (card EGRESS-1; README "Internet for apps and
# builds"): an abuse, or a fault of the proxy. In the tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/egress-off.sh
#
# 1. The egress proxy goes to 0 pods: every open tunnel closes and no new one opens, within
#    seconds. An app that starts now waits, because a start registers at the proxy.
# 2. ruum-server loses its four settings of the proxy's control port and rolls: apps start and
#    answer again, without internet, and nothing registers a pod any more.
# 3. The proxy comes back. It knows no pod, so it refuses them all.
#
# It stops at the first failure and says what holds then; run it again, every step can be
# repeated. The next deploy turns the internet on again, unless egress.control is false in
# charts/ruum/values.yaml on main; until then ops/egress-check.sh fails, on purpose.
set -uo pipefail
WAIT="${RUUM_EGRESS_OFF_WAIT:-600s}"
[[ "$WAIT" =~ ^[0-9]{1,4}s$ ]] || { echo "egress-off: RUUM_EGRESS_OFF_WAIT must be seconds, such as 600s" >&2; exit 64; }
[[ $# == 0 ]] || { echo "usage: egress-off.sh" >&2; exit 64; }
k() { kubectl -n ruum "$@"; }
die() { echo "egress-off: FAILED: $*" >&2; exit 1; }
VARS=(RUUM_KUBE_EGRESS_CONTROL RUUM_KUBE_EGRESS_CONTROL_TOKEN_FILE RUUM_KUBE_EGRESS_CONTROL_CA_FILE RUUM_KUBE_EGRESS_CONTROL_CLIENT_FILE)

# How many proxies come back: those of now. An earlier run that stopped left 0: then one.
replicas="$(k get deployment ruum-egress -o 'jsonpath={.spec.replicas}')" || die "could not read deployment/ruum-egress; nothing changed"
[[ "$replicas" =~ ^[1-9][0-9]?$ ]] || replicas=1

echo "egress-off: 1. no egress proxy: every tunnel closes" >&2
k scale deployment/ruum-egress --replicas=0 >/dev/null || die "could not stop the egress proxy: the internet is still ON"
k wait --for=delete pod -l app=ruum-egress --timeout=120s >/dev/null ||
  die "the egress proxy did not end within 120 s: tunnels can still be open; run this again"

echo "egress-off: 2. ruum-server registers no pod any more" >&2
k set env deployment/ruum-server -c server "${VARS[@]/%/-}" >/dev/null ||
  die "could not change deployment/ruum-server: the internet is off, but no app starts; run this again"
k rollout status deployment/ruum-server "--timeout=$WAIT" >/dev/null ||
  die "deployment/ruum-server did not finish its rollout: the internet is off, but an app may not start; look at its pods, then run this again"
left="$(k get deployment ruum-server -o 'jsonpath={.spec.template.spec.containers[*].env[*].name}')" ||
  die "could not read deployment/ruum-server again: the internet is off, but no app may start; run this again"
[[ " $left " != *" RUUM_KUBE_EGRESS_CONTROL"* ]] ||
  die "deployment/ruum-server still has the settings of the control port: the internet is off, but no app starts; run this again"

echo "egress-off: 3. the proxy comes back and knows no pod" >&2
k scale deployment/ruum-egress "--replicas=$replicas" >/dev/null || die "could not start the egress proxy again: the internet is off and apps start; run this again"
k rollout status deployment/ruum-egress "--timeout=$WAIT" >/dev/null || die "the egress proxy did not start: the internet is off and apps start; run this again"
echo "egress-off: the internet of apps and builds is off. Set egress.control: false in deploy/staging/charts/ruum/values.yaml on main, or the next deploy turns it on again"

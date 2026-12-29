# shellcheck shell=bash
# shellcheck disable=SC2034 # fail and unrun are netpol-probe.sh's
# Section 5b of ops/netpol-probe.sh (card DATA-STG), sourced by it: the paths of the data cluster. A
# sandbox reaches the pooler and never Postgres itself; ruum-server reaches Postgres and not the pooler;
# nobody else reaches either; and Postgres reaches no service of the platform.
# The expected paths follow charts/platform/templates/data-cluster.yaml; change both together.
# Uses probe, check, pod_probe, sandbox_probe, inside, kread, kread_err and fail of netpol-probe.sh, and
# DATA_CLUSTER of versions.env: with the switch on, a missing data cluster is a FAIL, not a SKIP.

# data_out <targets...>: which targets Postgres' own container reaches (bash's /dev/tcp: a debug
# container would need a restart of the pod to go).
data_out() {
  local pod t s=""
  pod="$(kread --nonempty kubectl -n ruum-data get cluster data -o 'jsonpath={.status.currentPrimary}')" || { kread_err; return 1; }
  for t in "$@"; do s+="if timeout 3 bash -c '</dev/tcp/${t%:*}/${t##*:}' 2>/dev/null; then echo '$t open'; else echo '$t closed'; fi; "; done
  kubectl -n ruum-data exec "$pod" -c postgres -- bash -c "$s" 2>&1 </dev/null
}

data_paths() {
  local svc on out t s_pool s_data p_pool p_data s_pg s_srv s_spice s_api
  on="$(sed -n 's/^DATA_CLUSTER=//p' "$(dirname "${BASH_SOURCE[0]}")/../versions.env")"
  # Off after on keeps the cluster and its Service: nothing of it is in use, and no app reaches the pooler.
  if [[ "$on" == off ]]; then echo "SKIP the data cluster: DATA_CLUSTER is off (versions.env)"; return; fi
  if ! svc="$(kread kubectl -n ruum-data get service data-rw data-pooler --ignore-not-found -o name)"; then
    echo "FAIL the data cluster: cannot read its Services: $(kread_err)"; unrun=1; return
  fi
  if [[ "$(grep -c . <<<"$svc")" != 2 ]]; then
    echo "FAIL the data cluster: DATA_CLUSTER is '$on', and the Services data-rw and data-pooler of ruum-data are not both there"; fail=1
    return
  fi
  # Addresses: a sandbox has no DNS. The Services and the pods behind them (a policy is on the pod).
  s_data="$(kread --nonempty kubectl -n ruum-data get service data-rw -o 'jsonpath={.spec.clusterIP}')" &&
    s_pool="$(kread --nonempty kubectl -n ruum-data get service data-pooler -o 'jsonpath={.spec.clusterIP}')" &&
    p_data="$(kread --nonempty kubectl -n ruum-data get pods -l cnpg.io/cluster=data,cnpg.io/podRole=instance --field-selector=status.phase=Running -o 'jsonpath={.items[0].status.podIP}')" &&
    p_pool="$(kread --nonempty kubectl -n ruum-data get pods -l app=data-pooler --field-selector=status.phase=Running -o 'jsonpath={.items[0].status.podIP}')" &&
    s_pg="$(kread --nonempty kubectl -n data get service pg-rw -o 'jsonpath={.spec.clusterIP}')" &&
    s_srv="$(kread --nonempty kubectl -n ruum get service ruum-server-internal -o 'jsonpath={.spec.clusterIP}')" &&
    s_spice="$(kread --nonempty kubectl -n authz get service spicedb -o 'jsonpath={.spec.clusterIP}')" ||
    { echo "FAIL the data cluster: cannot read an address: $(kread_err)"; unrun=1; return; }
  s_data+=:5432 s_pool+=:5432 p_data+=:5432 p_pool+=:5432 s_pg+=:5432 s_srv+=:8493 s_spice+=:8443
  s_api="${p_data%:*}:8000"
  out="$(probe sandbox_probe sandbox-probe-data -- "$s_pool" "$p_pool" "$s_data" "$p_data" "$s_api")"
  for t in "$s_pool" "$p_pool"; do check sandbox "$out" "$t" open; done
  for t in "$s_data" "$p_data" "$s_api"; do check sandbox "$out" "$t" closed; done
  out="$(probe inside ruum app=ruum-server -- "$s_data" "$p_data" "$s_pool" "$p_pool" "$s_api")"
  for t in "$s_data" "$p_data"; do check ruum-server "$out" "$t" open; done
  for t in "$s_pool" "$p_pool" "$s_api"; do check ruum-server "$out" "$t" closed; done
  out="$(probe inside ruum app=ruum-gateway -- "$s_data" "$s_pool")"
  for t in "$s_data" "$s_pool"; do check gateway "$out" "$t" closed; done
  out="$(probe inside edge app=ruum-edge -- "$s_data" "$s_pool")"
  for t in "$s_data" "$s_pool"; do check edge "$out" "$t" closed; done
  out="$(probe pod_probe probe-data - -- "$s_data" "$s_pool" "$p_data" "$p_pool" "$s_api")"
  for t in "$s_data" "$s_pool" "$p_data" "$p_pool" "$s_api"; do check unknown-pod "$out" "$t" closed; done
  # Out of Postgres: its own port is the control, the platform is closed.
  out="$(probe data_out -- "$p_data" "$s_pg" "$s_srv" "$s_spice" 169.254.169.254:80 1.1.1.1:80)"
  check data-cluster "$out" "$p_data" open
  for t in "$s_pg" "$s_srv" "$s_spice" 169.254.169.254:80 1.1.1.1:80; do check data-cluster "$out" "$t" closed; done
}
data_paths

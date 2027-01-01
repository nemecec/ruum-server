#!/usr/bin/env bash
# What staging is now (read-only).
#
#   deploy/staging/status.sh            resources by label and their monthly price, nodes, pods,
#                                       backups, deployed commit
#   deploy/staging/status.sh --checks   also the smoke checks (ops/smoke.sh, ops/smoke-apps.sh,
#                                       ops/runtime-api-check.sh of card RT-DEPLOY,
#                                       ops/jobs-check.sh of card JOBS-1),
#                                       Zitadel drift, the object storage check (ruum-server
#                                       storage-check in the server pod: writes, reads back and
#                                       deletes one blob and one static file of a random tenant)
#                                       and the ERROR lines of ruum-server, gateway and egress
#                                       since the last deploy (ops/error-log-check.sh, card ERR-1:
#                                       counts per message kind, no values; FAIL above
#                                       RUUM_STAGING_ERRORS_MAX, default 10), and the report
#                                       headers of the edge (ops/report-headers-check.sh, backlog
#                                       T-242: /report, /r, /.ruum-report/*, the site-wide header),
#                                       and the report handoff across the two gateway pods
#                                       (ops/report-replicas-check.sh, backlog T-326), and a
#                                       report request through the edge that the gateway counts by
#                                       its client address (ops/report-edge-check.sh, backlog T-348)
#   deploy/staging/status.sh --netpol   only the network policy probe (ops/netpol-probe.sh; not
#                                       read-only: a temporary namespace and ephemeral containers;
#                                       exit 1 a wrong answer, 2 infrastructure error, 3 a check
#                                       could not run)
set -euo pipefail
# shellcheck source=lib.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"
# The cluster part needs the admin tunnel; without it the cloud part still reports.
if [[ -r "$STG_TUNNEL_KEY" && -s "$STG_TUNNEL_KNOWN_HOSTS" ]]; then
  stg_tunnel_up
else
  stg_warn "no admin tunnel (ops/tunnel-setup.sh); the cluster part will fail"
fi
if [[ "${1:-}" == --netpol ]]; then
  rc=0
  bash "$STG_HERE/tool.sh" bash "$STG_HERE/ops/netpol-probe.sh" || rc=$?
  case "$rc" in
    0) exit 0 ;;
    1) echo "status.sh --netpol: FAILED (a path got a wrong answer, or the probe did not start)" >&2 ;;
    2) echo "status.sh --netpol: INCOMPLETE (no wrong answer, an infrastructure error; run it again)" >&2 ;;
    3) echo "status.sh --netpol: FAILED (a check could not run; no path got a wrong answer)" >&2 ;;
    64) echo "status.sh --netpol: bad NETPOL_PROBE_* or KUBE_* setting (exit 64)" >&2 ;;
    *) echo "status.sh --netpol: failed (exit $rc)" >&2 ;;
  esac
  exit "$rc"
fi
stg_secret_stream "${STG_NAMES_TOFU[@]}" | stg_run ro status "$@"
if [[ "${1:-}" == --checks ]]; then
  # node22 apps run on staging (decision 0008-5, on since 2026-11-29), and the cluster registry
  # keeps app images by digest since card APPS-STG: the node22 smoke check (ops/smoke-apps.sh)
  # and the sandbox checks of ops/runtime-api-check.sh run for real (backlog T-280); release.sh
  # reads them through this script. RUUM_STAGING_SMOKE_NODE22_READY= (set and empty) prints them
  # as BLOCKED again, for a cluster where node22 apps are off.
  export RUUM_STAGING_SMOKE_NODE22_READY="${RUUM_STAGING_SMOKE_NODE22_READY-1}"
  # Each check opens the tunnel: a node API that does not answer is asked again for a minute before the
  # check is given up. Then release.sh says that the check did not run.
  export RUUM_STAGING_TUNNEL_WAIT="${RUUM_STAGING_TUNNEL_WAIT:-60}"
  rtapi_setting() { grep -E "^$1=" "${RUUM_SECRETS_FILE:-$HOME/.config/ruum/secrets.env}" 2>/dev/null | tail -n 1 | cut -d= -f2- || true; }
  # A space runs at most 4 apps at once, and an app sleeps 15 minutes after its last call (card OPS-12).
  # The checks need four: the caller, the API it calls, the egress app and the job app. So the checks that
  # take any public node22 app take the caller when there is one; the smoke app would be a fifth, and the
  # last app that a check wakes would find no place (release run 46).
  any_app="$(rtapi_setting STG_SMOKE_RTAPI_CALLER_HOST)"
  if [[ -n "$any_app" ]]; then
    if [[ -z "${RUUM_STAGING_SMOKE_NODE22:-}" ]]; then
      export RUUM_STAGING_SMOKE_NODE22="$any_app" RUUM_STAGING_SMOKE_NODE22_PUBLIC=1 RUUM_STAGING_SMOKE_NODE22_BODY=ruum-rtdeploy-caller
    fi
  else
    any_app="$(rtapi_setting STG_SMOKE_NODE22_HOST)"
  fi
  # The scheduled jobs of apps (card JOBS-1, backlog T-468): a due job starts once with two runtime API
  # pods. STG_SMOKE_JOBS_HOST is the host of testapps/node22-job (a host name, not a secret); without
  # it the part with the app SKIPs. With it the check waits for the next due time (up to 11 minutes), the
  # longest wait of a release, so it runs beside the other checks (card OPS-12). It reads and calls its
  # own app only. Its output comes below, whole, before the check that must be the last.
  jobs_out="$(mktemp)"
  bash "$STG_HERE/tool.sh" env RUUM_JOBS_HOST="$(rtapi_setting STG_SMOKE_JOBS_HOST)" \
    bash "$STG_HERE/ops/jobs-check.sh" </dev/null >"$jobs_out" 2>&1 &
  jobs_pid=$!
  stg_on_exit '[[ -z "$jobs_pid" ]] || kill "$jobs_pid" 2>/dev/null || true; rm -f "$jobs_out"'
  bash "$STG_HERE/ops/smoke.sh" || true
  # The app runtime (card I-6): DNS, on-demand TLS of app hosts, the smoke apps.
  bash "$STG_HERE/ops/smoke-apps.sh" || true
  # The report pages and the report origin (backlog T-242): Referrer-Policy and frame-ancestors
  # on /report, /report/* and /r, the gateway's own answer on /.ruum-report/*, the site-wide
  # Referrer-Policy elsewhere. Public paths only.
  bash "$STG_HERE/ops/report-headers-check.sh" || true
  # Errors are surfaced, not reported by users (card ERR-1): the ERROR lines since the last
  # deploy, per message kind, read with the observer's kubeconfig through the admin tunnel.
  bash "$STG_HERE/tool.sh" env RUUM_STAGING_ERRORS_MAX="${RUUM_STAGING_ERRORS_MAX:-10}" \
    bash "$STG_HERE/ops/error-log-check.sh" || true
  # The runtime API on the real cluster (card RT-DEPLOY): one issuer, a sandbox's own request
  # passes, a copied token from another pod is refused, no path between sandboxes, and (with
  # the two test apps) an app calls a bound API through ruum.internal. Host names only.
  bash "$STG_HERE/tool.sh" env RUUM_STAGING_SMOKE_NODE22_READY="${RUUM_STAGING_SMOKE_NODE22_READY:-}" RUUM_RTAPI_HOST="$any_app" \
    RUUM_RTAPI_CALLER_HOST="$(rtapi_setting STG_SMOKE_RTAPI_CALLER_HOST)" \
    bash "$STG_HERE/ops/runtime-api-check.sh" || true
  # The internet of apps and builds (card EGRESS-1): an app's own credential opens a public host,
  # its address alone, another pod, the platform's addresses and an undeclared host are refused.
  # STG_SMOKE_EGRESS_HOST is the host of testapps/node22-egress (a host name, not a secret).
  bash "$STG_HERE/tool.sh" env RUUM_EGRESS_HOST="$any_app" \
    RUUM_EGRESS_APP_HOST="$(rtapi_setting STG_SMOKE_EGRESS_HOST)" \
    bash "$STG_HERE/ops/egress-check.sh" || true
  # The report handoff across the two gateway replicas (card GW-SHARED, backlog T-326): a code
  # of one pod works once on the other, both orders, and a frame gets none. STG_SMOKE_REPORT_HOST
  # is the host of a public live app (a host name, not a secret); without it the check SKIPs.
  bash "$STG_HERE/tool.sh" env RUUM_REPORT_HOST="$(rtapi_setting STG_SMOKE_REPORT_HOST)" \
    bash "$STG_HERE/ops/report-replicas-check.sh" || true
  # The jobs check from above: without its last line release.sh stops, also when it crashed.
  wait "$jobs_pid" || true
  jobs_pid=""
  cat "$jobs_out"
  # A report request through the edge has a usable X-Forwarded-For (card REPORT-6, backlog T-348):
  # last, so a warning that any check above caused in the gateway's log fails it too.
  bash "$STG_HERE/tool.sh" env RUUM_REPORT_HOST="$(rtapi_setting STG_SMOKE_REPORT_HOST)" \
    bash "$STG_HERE/ops/report-edge-check.sh" || true
fi

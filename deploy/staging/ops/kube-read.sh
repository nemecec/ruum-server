# shellcheck shell=bash
# Cluster reads that survive a short drop of the admin tunnel (card OPS-8). Sourced by the checks
# in ops/ (gvisor-check.sh, runtime-api-check.sh, netpol-probe.sh); it runs nothing by itself.
#
# Release run35b (2026-12-17): the admin tunnel dropped (TLS handshake timeout, http2 client
# connection lost) while gvisor-check.sh read the log of a pod that had run to its end. The read
# gave an empty log, and the check said the pod "did not run to its end". Its own cleanup delete
# was lost too, so the next release failed with "pods gvisor-check-supervisor already exists".
# So:
# - kread retries a read that fails (and, with --nonempty, a read that answers nothing) a few
#   times with a backoff. A read that keeps failing is a read error of the check ("could not
#   read ..."), never a FAIL about the system: the caller says so and names kubectl's last error
#   line, so release.sh sees the network error (its NET_RE) and repeats the platform step.
# - pod_gone deletes a fixed-name pod by its name, waits until it is gone and reads that it is
#   gone, with the same retries. Every fixed-name probe pod goes through it before it is made.
# - pod_end and pod_ready poll a pod's phase (and Ready condition) through kread: a poll that
#   failed does not end the wait, and only a wait whose last read failed is a read error.
# - knet repeats a command (a server-side dry run) whose answer is a network error.
#
# Settings: KUBE_READ_TRIES (tries of one read, default 4), KUBE_READ_PAUSE (seconds before the
# second try, doubled for each next one, default 2) and KUBE_POLL (seconds between two polls of a
# pod, default 2). A bad setting exits 64.
#
# The last error line of a failed read is in the file $KREAD_ERR (a file, so a read in $(...)
# leaves it for the caller); kread_err prints it. kread_cleanup removes the file: call it on exit.

KUBE_READ_TRIES="${KUBE_READ_TRIES:-4}"
KUBE_READ_PAUSE="${KUBE_READ_PAUSE:-2}"
[[ "$KUBE_READ_TRIES" =~ ^[1-9][0-9]?$ ]] || { echo "KUBE_READ_TRIES must be 1-99" >&2; exit 64; }
[[ "$KUBE_READ_PAUSE" =~ ^[0-9]+$ ]] || { echo "KUBE_READ_PAUSE must be a number" >&2; exit 64; }
KUBE_POLL="${KUBE_POLL:-2}"
[[ "$KUBE_POLL" =~ ^[0-9]+$ ]] || { echo "KUBE_POLL must be a number" >&2; exit 64; }
# The network errors of kubectl and talosctl through the admin tunnel (release.sh NET_RE has the
# same ones, and repeats the platform step when its output has one).
KUBE_NET_RE='connection reset|connection refused|i/o timeout|TLS handshake timeout|Unable to connect to the server|no route to host|unexpected EOF|Connection timed out|Could not resolve|broken pipe|http2: client connection lost|net/http: request canceled|context deadline exceeded'
KREAD_ERR="$(mktemp "${TMPDIR:-/tmp}/kube-read.XXXXXX")" || { echo "kube-read: cannot make a temporary file" >&2; exit 1; }

kread_cleanup() { rm -f "$KREAD_ERR" "$KREAD_ERR.one"; }

# kread_err: the last error line of the last failed read (or of pod_gone), never empty.
kread_err() {
  local e
  e="$(grep -v '^[[:space:]]*$' "$KREAD_ERR" 2>/dev/null | tail -n 1)"
  printf '%s' "${e:-no error message}"
}

# kread [--nonempty] COMMAND...: runs COMMAND (a kubectl or talosctl read) and prints its
# standard output. A failed run (and with --nonempty, an empty answer) is tried again, at most
# KUBE_READ_TRIES times in all. Exit 1 when no try succeeded: the last error line is in
# $KREAD_ERR. Only for reads and other commands that are safe to repeat.
kread() {
  local nonempty=0 out try=1 pause="$KUBE_READ_PAUSE"
  if [[ "${1:-}" == --nonempty ]]; then nonempty=1; shift; fi
  while :; do
    if out="$("$@" 2>"$KREAD_ERR.one")" && { [[ $nonempty == 0 ]] || [[ -n "${out//[[:space:]]/}" ]]; }; then
      printf '%s\n' "$out"
      return 0
    fi
    if [[ -s "$KREAD_ERR.one" ]]; then cp "$KREAD_ERR.one" "$KREAD_ERR"
    else printf '%s answered nothing\n' "$1" >"$KREAD_ERR"
    fi
    ((try < KUBE_READ_TRIES)) || return 1
    sleep "$pause"
    try=$((try + 1))
    pause=$((pause * 2))
  done
}

# pod_gone NAMESPACE NAME: deletes the pod NAME (a leftover of an earlier run whose cleanup was
# lost), waits until it is gone, and reads that it is gone. Tried KUBE_READ_TRIES times. Exit 0
# when no pod of that name is left; exit 1 when it may still be there: the reason is in $KREAD_ERR.
pod_gone() {
  local ns="$1" name="$2" left try=1 pause="$KUBE_READ_PAUSE"
  while :; do
    : >"$KREAD_ERR.one"
    kubectl -n "$ns" delete pod "$name" --ignore-not-found --wait=true --timeout=120s >/dev/null 2>"$KREAD_ERR.one"
    if left="$(kubectl -n "$ns" get pod "$name" --ignore-not-found -o name 2>>"$KREAD_ERR.one")"; then
      [[ -z "$left" ]] && return 0
      # The delete's own error, when it has one, says more than this line.
      [[ -s "$KREAD_ERR.one" ]] || echo "the pod $ns/$name is still there after its delete" >"$KREAD_ERR.one"
    fi
    cp "$KREAD_ERR.one" "$KREAD_ERR"
    ((try < KUBE_READ_TRIES)) || return 1
    sleep "$pause"
    try=$((try + 1))
    pause=$((pause * 2))
  done
}

# net_error TEXT: whether TEXT has a network error of the admin tunnel.
net_error() { grep -Eiq -- "$KUBE_NET_RE" <<<"$1"; }

# knet COMMAND...: runs COMMAND with its standard error in its output (a server-side dry run, whose
# refusal message is the answer) and prints the output. While the output is a network error, the
# command runs again, at most KUBE_READ_TRIES times in all. The exit status is the last run's.
knet() {
  local out rc try=1 pause="$KUBE_READ_PAUSE"
  while :; do
    rc=0
    out="$("$@" 2>&1)" || rc=$?
    if ! net_error "$out" || ((try >= KUBE_READ_TRIES)); then
      printf '%s\n' "$out"
      return "$rc"
    fi
    sleep "$pause"
    try=$((try + 1))
    pause=$((pause * 2))
  done
}

# pod_end NAMESPACE NAME POLLS: waits until the pod ends (phase Succeeded or Failed), polling its
# phase every KUBE_POLL seconds at most POLLS times, and prints the last phase read. Exit 0 when
# it ended; 1 when it did not end (the phase was read); 2 when the last read of the phase failed
# ($KREAD_ERR says why).
pod_end() {
  local ns="$1" name="$2" polls="$3" i phase="" read_ok=1
  for ((i = 1; i <= polls; i++)); do
    if phase="$(kread --nonempty kubectl -n "$ns" get pod "$name" -o jsonpath='{.status.phase}')"; then
      read_ok=1
      phase="${phase//[[:space:]]/}"
      if [[ "$phase" == Succeeded || "$phase" == Failed ]]; then
        printf '%s\n' "$phase"
        return 0
      fi
    else
      read_ok=0
      phase=""
    fi
    ((i < polls)) && sleep "$KUBE_POLL"
  done
  printf '%s\n' "$phase"
  [[ $read_ok == 1 ]] && return 1
  return 2
}

# pod_ready NAMESPACE NAME POLLS: waits until the pod is Ready, polling every KUBE_POLL seconds
# at most POLLS times. Exit 0 when Ready; 1 when it ended first or was not Ready in time (read);
# 2 when the last read failed ($KREAD_ERR says why).
pod_ready() {
  local ns="$1" name="$2" polls="$3" i state read_ok=1
  for ((i = 1; i <= polls; i++)); do
    if state="$(kread --nonempty kubectl -n "$ns" get pod "$name" -o jsonpath='{.status.phase} {.status.conditions[?(@.type=="Ready")].status}')"; then
      read_ok=1
      case "$state" in
        *" True"*) return 0 ;;
        Succeeded* | Failed*) return 1 ;;
      esac
    else
      read_ok=0
    fi
    ((i < polls)) && sleep "$KUBE_POLL"
  done
  [[ $read_ok == 1 ]] && return 1
  return 2
}

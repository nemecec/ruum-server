# shellcheck shell=bash
# The ID of one run of run.sh on the build server, and whether that run is still alive (card
# OPS-10). Used by run.sh (its server part), sweep.sh and nothing else. Linux only.
#
# An ID is <key>.<boot>.<pid>.<start>: the key, the first 8 characters of the server's boot ID,
# the process group leader of the run, and that process's start time in clock ticks. Everything a
# run makes in Docker carries it in the label ruum.buildbox.run. A PID alone proves nothing: PIDs
# come back. The start time and the boot ID make the ID unique.
# shellcheck disable=SC2034
RUN_LABEL=ruum.buildbox.run
RUN_ID_RE='^[a-z0-9][a-z0-9_-]{0,47}\.[0-9a-f]{8}\.[1-9][0-9]*\.[0-9]+$'

boot_id() { cut -c1-8 /proc/sys/kernel/random/boot_id; }

# proc_stat PID: "<state> <process group> <start time>" of a process; exit 1 when it is gone. The
# name in the second field may hold spaces and brackets, so the fields count from the last ")".
proc_stat() {
  local s
  { read -r s <"/proc/$1/stat"; } 2>/dev/null || return 1
  s="${s##*) }"
  # shellcheck disable=SC2086
  set -- $s
  printf '%s %s %s\n' "$1" "$3" "${20}"
}

# run_pids ID: the processes that have the run's ID in their environment. A command's children have
# it, also one that made a session of its own (setsid) and left the process group.
run_pids() {
  local f
  for f in $(env -u BUILDBOX_RUN grep -lzxF -- "BUILDBOX_RUN=$1" /proc/[0-9]*/environ 2>/dev/null); do
    f="${f#/proc/}"
    printf '%s\n' "${f%/environ}"
  done
}

# run_tree PID: the processes below PID, at any depth. Below the leader of a run (supervise.py) that
# is all that the run started, also what left its process group and cleared its environment.
run_tree() {
  ps -A -o pid=,ppid= | awk -v root="$1" '
    { up[$1] = $2 }
    END { for (p in up) { n = 0; for (q = up[p]; q > 1 && q != root && n < 9999; n++) q = up[q]; if (q == root) print p } }'
}

# leader_live ID: whether the leader of the run (supervise.py) is there.
leader_live() {
  local boot pid start now
  [[ "$1" =~ $RUN_ID_RE ]] || return 1
  IFS=. read -r _ boot pid start <<<"$1"
  [[ "$boot" == "$(boot_id)" ]] && now="$(proc_stat "$pid")" && [[ "${now##* }" == "$start" ]]
}

# pid_file_of_run PIDFILE RUNFILE: whether the PID file belongs to the run of the run file. The same
# PID does not prove it: an older run.sh writes only the PID file, and can get the PID of a killed
# run. Its PID file is newer then; a run writes the run file last.
pid_file_of_run() {
  local pid run
  { read -r pid <"$1" && read -r run <"$2"; } 2>/dev/null || return 1
  [[ "$run" == *."$pid".* && ! "$1" -nt "$2" ]]
}

# run_live ID: whether the run may still run. An ID of another boot is over. When the leader's PID
# exists, its start time decides: a PID is not given out again while a process group has that
# number, so another process there means that the whole group is gone. The leader ends after every
# process that the run started. Only when somebody killed the leader itself (SIGKILL), two weaker
# signs are left: a process in its group, and one of run_pids. An ID that cannot be read counts as
# alive: nothing is removed on a guess.
run_live() {
  local boot pid start now
  [[ "$1" =~ $RUN_ID_RE ]] || return 0
  IFS=. read -r _ boot pid start <<<"$1"
  now="$(boot_id)" && [[ "$now" =~ ^[0-9a-f]{8}$ ]] || return 0
  [[ "$boot" == "$now" ]] || return 1
  if now="$(proc_stat "$pid")"; then
    [[ "${now##* }" != "$start" ]] || return 0
  elif kill -0 -- "-$pid" 2>/dev/null; then
    return 0
  fi
  [[ -n "$(run_pids "$1")" ]]
}

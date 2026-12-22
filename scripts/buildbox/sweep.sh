#!/usr/bin/env bash
# Removes from Docker on the build server what ended test runs left behind (card OPS-10). On
# 2026-12-22 such leftovers had filled the disk: 184 volumes with 92 GB, and 1500 images.
#
#   scripts/buildbox/sweep.sh [--dry-run] [--all]    on the server
#   sweep.sh --run <run id>                            supervise.py, when no process of that run is left
#
# run.sh calls it at the start and the end of each run and at --stop; setup.sh calls it with
# --all, which adds the slower parts. It removes only what is provably over:
#   - containers (with their anonymous volumes), networks and volumes with the label
#     ruum.buildbox.run of a run that is not alive (runid.sh). run.sh gives that label to all
#     that a run's command makes. A run that is alive is never touched, whatever its age;
#   - anonymous volumes that no container has, made before every run that is alive now began, so
#     they are of none of them; and older than SWEEP_VOLUME_HOURS (default 6, provisional), for
#     what people do by hand;
#   - with --all: images that a test suite made (label ruum.test) and pushed to its own registry on
#     127.0.0.1:<port>, when no container publishes that port any more and the image is older
#     than every run that is alive: its repository holds a UUIDv7, which has the time in it.
#     `docker rmi` without force: an image in use stays;
#   - with --all: build cache that nobody used for a week (it is only a cache).
# It never removes the Postgres, SpiceDB and data cluster of a key (label ruum.buildbox=agent):
# `run.sh <key> --stop` does that. Test containers without a run label (made by hand, or before
# this card) stay, and --all lists them: nothing proves that they are over.
#
# Exit 0; 1 when something could not be removed or read; 64 on a wrong argument.
set -uo pipefail
if ! declare -F run_live >/dev/null; then # run.sh puts runid.sh in front of this file
  # shellcheck source=runid.sh
  . "$(dirname "${BASH_SOURCE[0]}")/runid.sh"
fi
dry="" all="" only=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run) dry=1 ;;
    --all) all=1 ;;
    --run) only="${2:-}"; [[ "$only" =~ $RUN_ID_RE ]] || { echo "sweep: --run needs a run ID" >&2; exit 64; }; shift ;;
    *) echo "sweep: unknown argument $1" >&2; exit 64 ;;
  esac
  shift
done
hours="${SWEEP_VOLUME_HOURS:-6}"
[[ "$hours" =~ ^[0-9]{1,4}$ ]] || { echo "sweep: SWEEP_VOLUME_HOURS must be a number" >&2; exit 64; }
failed=0
say() { printf 'sweep: %s\n' "$*" >&2; }
unread() { say "cannot read $1: it stays"; failed=1; }
gone() { # gone WHAT COMMAND...
  local what="$1"
  shift
  if [[ -n "$dry" ]]; then say "would remove $what"; return; fi
  if "$@" >/dev/null 2>&1; then say "removed $what"; else say "could not remove $what"; failed=1; fi
}
# With --run the caller is the leader of the run and has no child left. A process that has the ID
# but is no descendant (started through another service) still counts.
if [[ -n "$only" && -n "$(run_pids "$only")" ]]; then
  say "a process with the ID $only still runs: its things stay"
  exit 0
fi
# over ID: whether the run is over. With --run only that run.
over() {
  if [[ -n "$only" ]]; then [[ "$1" == "$only" ]]; else ! run_live "$1"; fi
}
read_list() { # read_list COMMAND...: $LIST; a failed read is an error, never an empty list.
  LIST="$("$@" 2>/dev/null)" || { say "cannot read: ${*:1:3}"; failed=1; LIST=""; return 1; }
}

# oldest_live: when the oldest run that is alive began (seconds; now, when there is none). run.sh
# writes the files at the start of a run; one of an older run.sh writes only the PID.
oldest_live() {
  local f at oldest # a run without a readable ID counts as alive (run_live)
  oldest="$(date +%s)"
  for f in "$HOME"/w/.*.run "$HOME"/w/.*.pid; do
    [[ -s "$f" ]] || continue
    case "$f" in
      *.run) run_live "$(cat "$f")" || continue ;;
      *) # A run ID with this PID says more: a killed run leaves its PID file, and PIDs come back.
        ! pid_file_of_run "$f" "${f%.pid}.run" || continue
        kill -0 -- "-$(cat "$f")" 2>/dev/null || continue ;;
    esac
    at="$(stat -c %Y "$f" 2>/dev/null)" || at=0 # not readable: older than everything
    ((at >= oldest)) || oldest="$at"
  done
  printf '%s\n' "$oldest"
}

# One sweep at a time; a second one has nothing to add.
if [[ -z "$only" ]]; then
  mkdir -p "$HOME/w"
  exec 8>"$HOME/w/.sweep.lock"
  flock -n 8 || { say "another sweep runs"; exit 0; }
fi

# Containers. A container inherits the labels of its image, and `docker commit` copies a
# container's labels into an image: a label that the image has too says nothing about the run. An
# app image that a test built has the run's label as well, but its ruum.managed is the builder's,
# not the driver's: so the two labels count together.
if read_list docker ps -a --no-trunc --filter "label=$RUN_LABEL" --format '{{.ID}}'; then
  for id in $LIST; do
    info="$(docker inspect -f "{{index .Config.Labels \"$RUN_LABEL\"}} {{.Image}} {{.Name}} agent={{index .Config.Labels \"ruum.buildbox\"}} managed={{index .Config.Labels \"ruum.managed\"}}" "$id" 2>/dev/null)" || { unread "container $id"; continue; }
    read -r run image name agent managed <<<"$info"
    [[ "$agent" != agent=agent ]] || continue
    over "$run" || continue
    # An image that cannot be read leaves the question open: the container stays.
    inherited="$(docker image inspect -f "{{index .Config.Labels \"$RUN_LABEL\"}} managed={{index .Config.Labels \"ruum.managed\"}}" "$image" 2>/dev/null)" || { unread "the image of container ${name#/}"; continue; }
    [[ "$inherited" != "$run $managed" ]] || continue
    gone "container ${name#/} of the ended run $run" docker rm -f -v "$id"
  done
fi
if read_list docker network ls --no-trunc --filter "label=$RUN_LABEL" --format "{{.ID}} {{.Label \"$RUN_LABEL\"}} {{.Name}}"; then
  while read -r id run name; do
    [[ -n "$id" ]] && over "$run" && gone "network $name of the ended run $run" docker network rm "$id"
  done <<<"$LIST"
fi
if read_list docker volume ls --filter "label=$RUN_LABEL" --format "{{.Name}} {{.Label \"$RUN_LABEL\"}}"; then
  while read -r name run; do
    [[ -n "$name" ]] && over "$run" && gone "volume $name of the ended run $run" docker volume rm "$name"
  done <<<"$LIST"
fi
[[ -z "$only" ]] || exit "$failed"

# Anonymous volumes without a container.
now="$(date +%s)"
live_since="$(oldest_live)"
if read_list docker volume ls -q --filter dangling=true --filter label=com.docker.volume.anonymous; then
  for v in $LIST; do
    [[ "$v" =~ ^[0-9a-f]{64}$ ]] || continue
    made="$(docker volume inspect -f "{{.CreatedAt}} {{index .Labels \"$RUN_LABEL\"}}" "$v" 2>/dev/null)" || { unread "volume $v"; continue; }
    read -r made run <<<"$made"
    [[ -z "$run" ]] || continue # a run made it by name: above
    made="$(date -d "$made" +%s 2>/dev/null)" || { unread "the age of volume $v"; continue; }
    ((now - made >= hours * 3600 && made < live_since)) || continue
    gone "anonymous volume ${v:0:12} without a container" docker volume rm "$v"
  done
fi

# Images of test registries that are gone. The images first, then the ports in use: an image exists
# only after its registry runs, so a registry that started in between is in the second list.
# One image can have many names (`docker images` shows one of them), so each is inspected.
if [[ -n "$all" ]] && read_list docker images -aq --no-trunc --filter label=ruum.test; then
  names=""
  for id in $(sort -u <<<"$LIST"); do
    refs="$(docker image inspect -f '{{range .RepoTags}}{{println .}}{{end}}{{range .RepoDigests}}{{println .}}{{end}}' "$id" 2>/dev/null)" || { unread "test image $id"; continue; }
    refs="$(grep -E '^127\.0\.0\.1:[0-9]+/' <<<"$refs")" && names+="$refs"$'\n'
  done
  ports=" "
  readable=1
  if [[ -n "$names" ]] && read_list docker ps -aq --no-trunc; then
    for id in $LIST; do
      if p="$(docker inspect -f '{{range .HostConfig.PortBindings}}{{range .}}{{.HostPort}} {{end}}{{end}}{{range .NetworkSettings.Ports}}{{range .}}{{.HostPort}} {{end}}{{end}}' "$id" 2>/dev/null)"; then
        ports+="$p "
      elif docker inspect "$id" >/dev/null 2>&1 || ! docker version >/dev/null 2>&1; then
        readable=0 # the container is there, or the engine does not answer: the ports are not known
      fi
    done
    [[ $readable == 1 ]] || { say "cannot read the ports in use: the images stay"; failed=1; names=""; }
    gone_names=()
    while read -r ref; do
      [[ "$ref" =~ ^127\.0\.0\.1:([0-9]+)/[^@]*/([0-9a-f]{8})-([0-9a-f]{4})-7[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}(:|@) ]] || continue
      [[ "$ports" != *" ${BASH_REMATCH[1]} "* ]] || continue
      ((16#${BASH_REMATCH[2]}${BASH_REMATCH[3]} / 1000 < live_since)) || continue
      gone_names+=("$ref")
    done <<<"$names"
    n=${#gone_names[@]}
    if [[ $n != 0 && -n "$dry" ]]; then say "would remove $n image names of test registries that are gone"
    elif [[ $n != 0 ]]; then
      # In lots: one call for each name took 20 minutes for 1500. A name in use fails alone.
      if printf '%s\n' "${gone_names[@]}" | xargs -n 50 docker rmi >/dev/null 2>&1; then say "removed $n image names of test registries that are gone"
      else
        failed=1
        left=()
        for ref in "${gone_names[@]}"; do
          if docker image inspect "$ref" >/dev/null 2>&1; then left+=("$ref"); fi
        done
        say "could not remove ${#left[@]} of $n image names of test registries that are gone (a container may use them): ${left[*]:0:10}"
      fi
    fi
  fi
fi

if [[ -n "$all" ]]; then
  if [[ -n "$dry" ]]; then say "would prune build cache unused for a week"
  elif out="$(docker builder prune -f --filter until=168h 2>/dev/null | tail -n 1)"; then say "build cache unused for a week: ${out:-nothing}"
  else say "could not prune the build cache"; failed=1; fi
fi

if [[ -n "$all" ]] && read_list docker ps -a --filter label=ruum.test --format "{{.Names}} {{.Label \"$RUN_LABEL\"}}"; then
  unowned="$(awk 'NF == 1 { print $1 }' <<<"$LIST")"
  [[ -z "$unowned" ]] || say "test containers without a run label stay (look, then docker rm -f -v <name>): ${unowned//$'\n'/ }"
fi
exit "$failed"

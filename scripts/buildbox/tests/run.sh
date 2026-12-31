#!/usr/bin/env bash
# Tests of run.sh, sweep.sh and check.sh (card OPS-10). Linux only (the server part needs /proc,
# setsid, flock and GNU tools): CI's job "staging", or on the build server
#
#   scripts/buildbox/run.sh <name> <worktree> -- scripts/buildbox/tests/run.sh
#
# Offline: a fake `ssh` runs the server part here, in a folder that stands for the server's home; a
# fake docker keeps containers, networks, volumes and images in files. The fake ssh can drop a
# connection. Exit 1 on any failure.
set -uo pipefail
[[ "$(uname -s)" == Linux ]] || { echo "buildbox tests: Linux only" >&2; exit 2; }
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$(mktemp -d)"
unset BUILDBOX_RUN BUILDBOX_NAME
# The memory and the disk of the machine that runs these tests decide nothing here.
export BUILDBOX_MIN_FREE_MB=0 BUILDBOX_MIN_FREE_DISK_MB=0
# Nor do its Docker volumes, and the caller's number of compilers is not the default.
export BUILDBOX_DOCKER_SOCK="$TMP/docker.sock"
unset CARGO_BUILD_JOBS
KEYS="t$$" # the keys of this test; TMPDIR of a run is /tmp/ruum-bb-<key>
finish() {
  local f
  for f in "$TMP"/home/w/.*.pid; do [[ ! -s "$f" ]] || kill -KILL -- "-$(cat "$f")" 2>/dev/null; done
  rm -rf "$TMP" /tmp/ruum-bb-"$KEYS"*
}
trap finish EXIT
failed=0
ok() { printf 'ok   buildbox: %s\n' "$*"; }
bad() { printf 'FAIL buildbox: %s\n' "$*"; failed=1; }
is() { [[ "$1" == "$2" ]] && ok "$3" || bad "$3 (got '$1', want '$2')"; }
has() { [[ "$1" == *"$2"* ]] && ok "$3" || { bad "$3 (no '$2')"; sed 's/^/     /' <<<"$1" | tail -8; }; }

export FAKE="$TMP/fake" BOXHOME="$TMP/home"
mkdir -p "$TMP/bin" "$FAKE" "$BOXHOME/.cargo" "$BOXHOME/ruum-server/scripts" "$BOXHOME/ruum-server/deploy/dev"
: >"$BOXHOME/.cargo/env"
# The fake docker must win over the paths that the server part puts first: its label wrapper calls
# /usr/bin/docker by its full name, so the tests put the fake's path there.
cat >"$TMP/bin/docker" <<'FAKE'
#!/usr/bin/env bash
# One file per object: $FAKE/<kind>.<id> with lines key=value.
get() { sed -n "s/^$2=//p" "$FAKE/$1" 2>/dev/null | head -1; }
echo "docker $*" >>"$FAKE/calls"
[[ ! -e "$FAKE/slowdocker" ]] || sleep 1
[[ -z "${FAKE_DOCKER_FAIL:-}" && ! -e "$FAKE/fail" ]] || { [[ "$*" != $(cat "$FAKE/fail")* ]] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }; }
[[ ! -e "$FAKE/slow" || "$1" != inspect ]] || { touch "$FAKE/slow-now"; sleep 0.7; }
objects() { local f; for f in "$FAKE/$1".*; do [[ -e "$f" ]] && echo "${f##*/"$1".}"; done; }
case "$1 ${2:-}" in
  "run "*)
    run="" name="" ; for a in "$@"; do case "$a" in ruum.buildbox.run=*) run="${a#*=}" ;; esac; done
    while [[ $# -gt 0 ]]; do [[ "$1" != --name ]] || name="$2"; shift; done
    [[ -z "$name" ]] || printf 'run=%s\nname=%s\nimage=plain\n' "$run" "$name" >"$FAKE/container.$name"
    echo "$name" ;;
  "network create") for a in "$@"; do case "$a" in ruum.buildbox.run=*) run="${a#*=}" ;; esac; done
    printf 'run=%s\n' "${run:-}" >"$FAKE/network.${!#}" ;;
  "volume create") for a in "$@"; do case "$a" in ruum.buildbox.run=*) run="${a#*=}" ;; esac; done
    printf 'run=%s\n' "${run:-}" >"$FAKE/volume.${!#}" ;;
  "ps "*)
    case "$*" in
      *label=ruum.buildbox.run*) for c in $(objects container); do [[ -z "$(get "container.$c" run)" ]] || echo "$c"; done ;;
      *label=ruum.test*) for c in $(objects container); do [[ -z "$(get "container.$c" test)" ]] || echo "$c $(get "container.$c" run)"; done ;;
      *name=^/*) n="${!#}"; n="${n#name=^/}"; for c in $(objects container); do [[ "$c$" != "$n" ]] || echo "$c"; done; exit 0 ;;
      *) objects container ;;
    esac ;;
  "network ls") for n in $(objects network); do [[ -z "$(get "network.$n" run)" ]] || echo "$n $(get "network.$n" run) $n"; done ;;
  "volume ls")
    case "$*" in
      *dangling*) for v in $(objects anon); do echo "$v"; done ;;
      *) for v in $(objects volume); do [[ -z "$(get "volume.$v" run)" ]] || echo "$v $(get "volume.$v" run)"; done ;;
    esac ;;
  "volume inspect") echo "$(get "anon.${!#}" made) $(get "anon.${!#}" run)" ;;
  "volume rm") rm "$FAKE/anon.$3" 2>/dev/null || rm "$FAKE/volume.$3" ;;
  "network rm") rm "$FAKE/network.$3" ;;
  "image inspect") [[ "$*" != *unreadableimage* ]] || exit 1; [[ "$*" != *RepoDigests* ]] || { cut -d' ' -f2- "$FAKE/imagelist" | grep "^${!#} " | cut -d' ' -f2; exit 0; }
    [[ "${!#}" != unreadable ]] || exit 1; echo "$(get "image.${!#}" run) managed=$(get "image.${!#}" managed)"; exit 0 ;;
  "images "*) [[ -e "$FAKE/imagelist" ]] && { case "$*" in *label=ruum.test*) grep '^test ' "$FAKE/imagelist" ;; *) cat "$FAKE/imagelist" ;; esac; } | cut -d' ' -f2; exit 0 ;;
  "rmi "*) [[ ! -e "$FAKE/rmifail" ]] || exit 1; shift; for r in "$@"; do grep -v " $r\$" "$FAKE/imagelist" >"$FAKE/imagelist.new"; mv "$FAKE/imagelist.new" "$FAKE/imagelist"; done ;;
  "rm -f")
    shift 2; [[ "$1" != -v ]] || shift
    [[ ! -e "$FAKE/sticky" ]] || exit 1
    for c in "$@"; do rm -f "$FAKE/container.$c"; done ;;
  "builder prune") echo "Total: 0B" ;;
  "inspect "*)
    c="${!#}"
    case "$*" in
      *HostPort*) [[ -e "$FAKE/container.$c" ]] || exit 1; echo "$(get "container.$c" port) " ;;
      *ruum.buildbox.run*) [[ -e "$FAKE/container.$c" ]] || exit 1; echo "$(get "container.$c" run) $(get "container.$c" image) /$c agent=$(get "container.$c" agent) managed=$(get "container.$c" managed)" ;;
      *) echo "true x" ;; # the agent's containers run already
    esac ;;
  "port "*) echo "127.0.0.1:1" ;;
  "version "*) echo 1 ;;
  *) : ;;
esac
FAKE
cat >"$TMP/bin/ssh" <<'FAKE'
#!/usr/bin/env bash
# ssh [options] host command...: runs the command in $BOXHOME. $FAKE/drop holds numbers of
# seconds, one per connection of the action `follow`: the connection drops after that time.
log=/dev/null stdin=1
while [[ "${1:-}" == -* ]]; do
  case "$1" in -i | -o | -l) shift 2 ;; -E) log="$2"; shift 2 ;; -n) stdin=""; shift ;; *) shift ;; esac
done
shift
[[ ! -e "$FAKE/down" ]] || { echo "ssh: connect to host: Operation timed out" >>"$log"; exit 255; }
[[ -n "$stdin" ]] || exec </dev/null
cd "$BOXHOME" || exit 255
run() { exec env HOME="$BOXHOME" PATH="$FAKE_PATH" bash -c "$*"; }
if [[ "$*" == *"buildbox follow "* && -s "$FAKE/drop" ]]; then
  after="$(head -n 1 "$FAKE/drop")"; sed -i 1d "$FAKE/drop"
  (run "$@") &
  pid=$!
  sleep "$after"
  pkill -P "$pid"; kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null
  echo dropped >>"$FAKE/dropped"; echo "client_loop: send disconnect: Broken pipe" >>"$log"
  exit 255
fi
# As with a real sshd, a client that dies does not kill what runs on the server.
[[ ! -e "$FAKE/slow" || "$*" != *"buildbox start "* ]] || { setsid env HOME="$BOXHOME" PATH="$FAKE_PATH" bash -c "$*" >"$FAKE/slow-out" 2>&1 & wait $!; exit; }
run "$@"
FAKE
chmod +x "$TMP/bin/docker" "$TMP/bin/ssh"
export FAKE_PATH="$TMP/bin:$PATH"
printf '#!/usr/bin/env bash\necho "export SPICEDB_PRESHARED_KEY=x"\n' >"$BOXHOME/ruum-server/scripts/dev.sh"
chmod +x "$BOXHOME/ruum-server/scripts/dev.sh"
: >"$BOXHOME/ruum-server/deploy/dev/.env"
printf 'services:\n  spicedb:\n    image: authzed/spicedb:x\n' >"$BOXHOME/ruum-server/deploy/dev/docker-compose.yml"

# A copy of the scripts whose /usr/bin/docker is the fake, and a small worktree.
mkdir -p "$TMP/box" "$TMP/tree/dir"
cp "$HERE"/*.sh "$HERE"/*.py "$TMP/box/"
sed -i "s#/usr/bin/docker#$TMP/bin/docker#g" "$TMP/box/run.sh"
git -C "$TMP/tree" init -q
echo one >"$TMP/tree/file"; echo two >"$TMP/tree/dir/other"
box() { env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null BUILDBOX_RECONNECT_PAUSE=0 ${BOXENV[@]+"${BOXENV[@]}"} bash "$TMP/box/run.sh" "$@"; }
BOXENV=()
K="$KEYS"
until_file() { for _ in $(seq 1 300); do [[ -e "$1" ]] && return 0; sleep 0.1; done; return 1; }

echo "== run.sh: output, status, files"
rc=0
box "$K" "$TMP/tree" -- bash -c 'cat file; echo problem >&2; cat; exit 7' >"$TMP/o" 2>"$TMP/e" || rc=$?
is "$rc" 7 "the exit status is the command's"
is "$(cat "$TMP/o")" one "standard output holds only the command's, and the command gets no stdin"
grep -qx problem "$TMP/e" && ok "standard error comes back apart" || bad "no standard error: $(cat "$TMP/e")"
is "$(box "$K" --fetch dir/other 2>/dev/null)" two "--fetch prints a file of the worktree"
box "$K" --fetch ../../.cargo/env >/dev/null 2>&1 && bad "--fetch leaves the worktree" || ok "--fetch refuses a path out of the worktree"
mkdir -p "$BOXHOME/secret"; echo hidden >"$BOXHOME/secret/env"
ln -s ../../secret/env "$TMP/tree/relative"; ln -s "$BOXHOME/secret/env" "$TMP/tree/absolute"; ln -s ../../secret "$TMP/tree/folder"; ln -s file "$TMP/tree/inside"
box "$K" "$TMP/tree" -- cat relative absolute folder/env >"$TMP/o" 2>/dev/null
is "$(sort -u "$TMP/o")" hidden "control: the symlinks were copied and lead out of the worktree"
for f in relative absolute folder/env; do
  rc=0; out="$(box "$K" --fetch "$f" 2>/dev/null)" || rc=$?
  is "$rc:$out" 2: "--fetch refuses a symlink out of the worktree ($f)"
done
is "$(box "$K" --fetch inside 2>/dev/null)" one "--fetch follows a symlink inside the worktree"
rm "$TMP/tree"/{relative,absolute,folder,inside}
# Logs are private, also in a folder that an older run.sh made; the command keeps the umask of the login.
chmod 755 "$BOXHOME/w/.$K.runs"; touch "$BOXHOME/w/.$K.dev/start.log"; chmod 644 "$BOXHOME/w/.$K.dev/start.log"
is "$(umask 022; box "$K" "$TMP/tree" -- bash -c 'umask' 2>/dev/null)" 0022 "the command runs with the umask of the login"
is "$(stat -c %a "$BOXHOME/w/.$K.runs" "$BOXHOME/w/.$K.dev/start.log" "$(ls -t "$BOXHOME/w/.$K.runs"/*.out | head -1)" "$(ls -t "$BOXHOME/w/.$K.runs"/*.err | head -1)" | tr '\n' ' ')" "700 600 600 600 " "the logs of a run are private"
(umask 022; box "${K}u" "$TMP/tree" -- true >/dev/null 2>&1)
is "$(stat -c %a "$BOXHOME/w/${K}u" "$BOXHOME/targets/${K}u" | tr '\n' ' ')" "755 755 " "the worktree and the cargo target have the modes of the login (containers read them)"
box "${K}u" --stop >/dev/null 2>&1
rc=0; box "$K" "$TMP/tree" -- no-such-command >/dev/null 2>"$TMP/e" || rc=$?
is "$rc" 127 "a command that is not there exits 127"
rc=0; box "$K" "$TMP/tree" -- bash -c 'kill -9 $$' >/dev/null 2>&1 || rc=$?
is "$rc" 137 "a command that a signal ended exits 128 plus its number"
rc=0; box "$K" "$TMP/tree" -- sh -c 'exit 255' >/dev/null 2>&1 || rc=$?
is "$rc" 255 "a command that exits 255 is not a dropped connection"

echo "== run.sh: the connection drops (backlog B-70)"
printf '1\n0.7\n' >"$FAKE/drop"; : >"$FAKE/dropped"
rc=0
box "$K" "$TMP/tree" -- bash -c 'for i in 1 2 3 4 5 6; do echo "line $i"; echo "err $i" >&2; sleep 0.5; done; exit 3' >"$TMP/o" 2>"$TMP/e" || rc=$?
is "$rc" 3 "the status comes back after two dropped connections"
is "$(grep -c . "$FAKE/dropped")" 2 "control: two connections dropped"
is "$(cat "$TMP/o")" "$(printf 'line %s\n' 1 2 3 4 5 6)" "every output line comes once, in order"
is "$(grep '^err' "$TMP/e")" "$(printf 'err %s\n' 1 2 3 4 5 6)" "every line of standard error comes once, in order"
rc=0; out="$(box "$K" --attach 2>/dev/null)" || rc=$?
is "$rc:$(wc -l <<<"$out" | tr -d ' ')" 3:6 "--attach shows the whole output and the status after the end"
BOXENV=(BUILDBOX_RECONNECT_SECONDS=0)
echo 0.5 >"$FAKE/drop"
rc=0; out="$(box "$K" "$TMP/tree" -- bash -c 'sleep 2; echo later >"$HOME/went-on"; exit 4' 2>&1)" || rc=$?
is "$rc" 255 "without a connection for too long, run.sh gives up with 255"
has "$out" "--attach" "... and says how to see the result"
BOXENV=()
rc=0; box "$K" --attach >/dev/null 2>&1 || rc=$?
is "$rc:$(cat "$BOXHOME/went-on" 2>/dev/null)" 4:later "the command went on, and --attach gives its status"

# The next run begins before the client of the last one is back.
echo 0.5 >"$FAKE/drop"; rm -f "$FAKE/dropped" "$BOXHOME/next"
sed -i 's#^  echo dropped#  [[ ! -e "$FAKE/hold" ]] || while [[ -e "$FAKE/hold" ]]; do sleep 0.1; done\n&#' "$TMP/bin/ssh"
touch "$FAKE/hold"
(rc=0; box "$K" "$TMP/tree" -- bash -c 'touch "$HOME/first-on"; echo first; sleep 1.5; echo last; exit 6' 2>/dev/null || rc=$?; echo "exit $rc") >"$TMP/o" &
first=$!
until_file "$BOXHOME/first-on"; for _ in $(seq 1 300); do [[ -s "$BOXHOME/w/.$K.pid" ]] || break; sleep 0.1; done
rc=0; box "$K" "$TMP/tree" -- bash -c 'echo second' >/dev/null 2>&1 || rc=$?
is "$rc" 0 "control: the next run ran meanwhile"
rm -f "$FAKE/hold"; wait "$first"
is "$(cat "$TMP/o")" $'first\nlast\nexit 6' "a client that comes back after the next run still gets its own output and status"

# One of the two tails fails at once while the command goes on: the client asks again, soon.
printf '#!/usr/bin/env bash\nif [[ "$*" == *.out && -e "$FAKE/tailfail" ]]; then rm "$FAKE/tailfail"; exit 1; fi\nexec %s "$@"\n' "$(type -P tail)" >"$TMP/bin/tail"
chmod +x "$TMP/bin/tail"; touch "$FAKE/tailfail"; rm -f "$BOXHOME/go-on"
(rc=0; box "$K" "$TMP/tree" -- bash -c 'echo seen; until [[ -e "$HOME/go-on" ]]; do sleep 0.1; done; echo end; exit 5' 2>/dev/null || rc=$?; echo "exit $rc") >"$TMP/o" &
first=$!
for _ in $(seq 1 100); do grep -q seen "$TMP/o" && break; sleep 0.1; done
grep -q seen "$TMP/o" && ok "a reader that fails is started again while the command runs" || bad "the output waits for the end of the command"
touch "$BOXHOME/go-on"; wait "$first"
is "$(cat "$TMP/o")" $'seen\nend\nexit 5' "... and nothing is lost"
rm -f "$TMP/bin/tail"

echo "== run.sh: one run per name (backlog B-64)"
box "$K" "$TMP/tree" --detach -- bash -c 'cat file; until [[ -e "$HOME/go" ]]; do sleep 0.1; done; cat file' >/dev/null 2>&1
is "$?" 0 "--detach returns while the command runs"
has "$(box "$K" --status 2>&1)" running "--status says that it runs"
echo changed >"$TMP/tree/file"
rc=0; out="$(box "$K" "$TMP/tree" -- true 2>&1)" || rc=$?
is "$rc" 75 "a second call on a live name is refused"
has "$out" "still runs (run.sh" "... and says why"
is "$(cat "$BOXHOME/w/$K/file")" one "the refused call copied nothing under the running command"
touch "$BOXHOME/go"
is "$(box "$K" --attach 2>/dev/null)" $'one\none' "--attach follows a detached command to its end"
echo "other $(date +%s)" >"$BOXHOME/w/.$K.claim"
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc:$(cat "$BOXHOME/w/$K/file")" 75:one "a call while another one prepares is refused before the sync"
echo "other $(($(date +%s) - 1000))" >"$BOXHOME/w/.$K.claim"
is "$(box "$K" "$TMP/tree" -- cat file 2>/dev/null)" changed "the claim of a call that died does not block the name for ever"
# A call whose claim another call took over (the laptop slept) must not copy its files any more.
rc=0
cp "$TMP/box/run.sh" "$TMP/box/late.sh"
sed -i 's#^LIST="$LOCAL/list"$#LIST="$LOCAL/list"; echo "newer $(date +%s)" >"$BOXHOME/w/.$NAME.claim"#' "$TMP/box/late.sh"
rm -f "$BOXHOME/w/.$K.claim"
echo late >"$TMP/tree/file"
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/late.sh" "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc:$(cat "$BOXHOME/w/$K/file")" 2:changed "a call that lost its claim copies nothing"
# The same between the file list and the copy.
sed 's#^rsync -lpgoD#echo "newer $(date +%s)" >"$BOXHOME/w/.$NAME.claim"; rsync -lpgoD#; ' "$TMP/box/run.sh" >"$TMP/box/late.sh"
rm -f "$BOXHOME/w/.$K.claim"; rc=0
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/late.sh" "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc:$(cat "$BOXHOME/w/$K/file")" 2:changed "... also when it loses the claim right before the copy"
# A copy that outlives its claim keeps the name.
rm -f "$BOXHOME/w/.$K.claim"
flock "$BOXHOME/w/.$K.sync" sleep 3 & copier=$!
sleep 0.3
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 75 "a copy that still runs keeps the name, however old its claim is"
wait "$copier"
rm -f "$BOXHOME/w/.$K.claim"
echo 999999999 >"$BOXHOME/w/.$K.pid"
box "$K" "$TMP/tree" -- true >/dev/null 2>&1 && ok "a PID file without a process does not block the name" || bad "a stale PID file blocks the name"
setsid sleep 60 & other=$! # the leader of a process group of its own, as a run's is
sleep 0.2
# The PID file first, as supervise.py does: a newer one is of an older run.sh.
echo "$other" >"$BOXHOME/w/.$K.pid"; echo "$K.$(cut -c1-8 /proc/sys/kernel/random/boot_id).$other.1" >"$BOXHOME/w/.$K.run"
box "$K" "$TMP/tree" -- true >/dev/null 2>&1 && ok "a PID that another process has now does not block the name" || bad "a reused PID blocks the name"
kill -0 "$other" 2>/dev/null && ok "... and that process is not stopped" || bad "a foreign process was stopped"
kill "$other" 2>/dev/null

# A run that is being prepared for longer than a claim lasts keeps the name.
sed 's#^CLAIM_SECONDS=900#CLAIM_SECONDS=1#; s#^    \[\[ -d $W \]\] || .*#&; touch "$HOME/preparing"; sleep 4#' "$TMP/box/run.sh" >"$TMP/box/slowprep.sh"
rm -f "$BOXHOME/preparing"
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/slowprep.sh" "$K" "$TMP/tree" -- true >/dev/null 2>&1 & first=$!
until_file "$BOXHOME/preparing" || bad "control: no slow preparation"
sleep 2; rc=0
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/slowprep.sh" "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 75 "a slow preparation keeps the name when its claim is old"
rc=0; wait "$first" || rc=$?
is "$rc" 0 "... and then runs"

# --stop while a run is being prepared: nothing starts afterwards.
rm -f "$BOXHOME/preparing" "$BOXHOME/started"
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/slowprep.sh" "$K" "$TMP/tree" -- bash -c 'touch "$HOME/started"; sleep 30' >/dev/null 2>&1 & first=$!
until_file "$BOXHOME/preparing" || bad "control: no slow preparation"
box "$K" --stop >/dev/null 2>&1
rc=0; wait "$first" || rc=$?
[[ "$rc" == 75 && ! -e "$BOXHOME/started" && ! -e "$BOXHOME/w/$K" ]] && ok "--stop waits for a run that is being prepared, which then does not start" || bad "--stop left a run (exit $rc)"
# While setup.sh resets the shared stack, nothing starts.
flock "$BOXHOME/w/.maintenance.lock" sleep 3 & reset=$!
sleep 0.3
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 75 "no run starts while the shared stack is reset"
wait "$reset"

echo "== run.sh: signals"
rm -f "$TMP/client.out"
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/run.sh" "$K" "$TMP/tree" -- bash -c 'touch "$HOME/started"; sleep 60; touch "$HOME/finished"' >"$TMP/client.out" 2>&1 &
client=$!
until_file "$BOXHOME/started" || bad "the command did not start: $(cat "$TMP/client.out")"
leader="$(cat "$BOXHOME/w/.$K.pid" || echo 999999999)"
kill -TERM "$client"; rc=0; wait "$client" || rc=$?
is "$rc" 130 "SIGTERM ends run.sh"
for _ in $(seq 1 50); do kill -0 -- "-$leader" 2>/dev/null || break; sleep 0.1; done
kill -0 -- "-$leader" 2>/dev/null && bad "SIGTERM left the command running" || ok "SIGTERM stops the command on the server"

# Interrupted while the server still prepares: the command never starts.
rm -f "$FAKE/slow-now"; touch "$FAKE/slow"
rm -f "$BOXHOME/started"
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/run.sh" "$K" "$TMP/tree" -- bash -c 'touch "$HOME/started"; sleep 60' >"$TMP/client.out" 2>&1 &
client=$!
until_file "$FAKE/slow-now"
pkill -KILL -P "$client" 2>/dev/null; kill -TERM "$client" 2>/dev/null; wait "$client" 2>/dev/null
sleep 4
rm -f "$FAKE/slow"
grep -q "is gone; nothing started" "$FAKE/slow-out" && ok "the server sees that its caller has given up" || bad "the server did not notice: $(cat "$FAKE/slow-out")"
[[ ! -e "$BOXHOME/started" ]] && ok "a call that ends while the server prepares starts nothing later" || bad "the command started after its caller was gone"
box "$K" "$TMP/tree" -- true >/dev/null 2>&1 && ok "... and the name is free again" || bad "the name is still taken"

# Interrupted right when the command starts: it is stopped.
sed 's#^    setsid bash -c .$#    touch "$HOME/starting"; sleep 1.5\n&#' "$TMP/box/run.sh" >"$TMP/box/slow.sh"
rm -f "$BOXHOME/started"; touch "$FAKE/slow"
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/slow.sh" "$K" "$TMP/tree" -- bash -c 'touch "$HOME/started"; sleep 60' >"$TMP/client.out" 2>&1 &
client=$!
until_file "$BOXHOME/starting" || bad "control: the slow start did not run"
kill -TERM "$client" 2>/dev/null; pkill -KILL -P "$client" 2>/dev/null; wait "$client" 2>/dev/null
rm -f "$FAKE/slow"
until_file "$BOXHOME/started" && ok "control: the command had started" || bad "control: the command did not start"
for _ in $(seq 1 50); do [[ -s "$BOXHOME/w/.$K.pid" ]] || break; sleep 0.1; done
has "$(box "$K" --status 2>&1)" "ended 143" "a call that ends right when its command starts stops it"

# The signal comes after the run file is written and before the command is there: it is passed on.
mkdir -p "$TMP/box2"; cp "$TMP/box"/{run,runid,sweep}.sh "$TMP/box2/"
sed 's#^    write(runfile, run)$#&\n    time.sleep(2)#' "$TMP/box/supervise.py" >"$TMP/box2/supervise.py"
cmp -s "$TMP/box/supervise.py" "$TMP/box2/supervise.py" && bad "control: supervise.py is not slowed down"
rm -f "$BOXHOME/finished"
env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box2/run.sh" "$K" "$TMP/tree" --detach -- bash -c 'sleep 5; touch "$HOME/finished"' >/dev/null 2>&1
box "$K" --kill >/dev/null 2>&1
has "$(box "$K" --status 2>&1)" "ended 143" "a signal that comes before the command is there still stops it"
[[ ! -e "$BOXHOME/finished" ]] && ok "... at once" || bad "the command ran to its end"

echo "== what a run leaves in Docker"
rm -f "$FAKE"/container.* "$FAKE"/network.* "$FAKE"/volume.*
printf 'run=\nname=pg-other\nagent=agent\n' >"$FAKE/container.pg-other"
box "$K" "$TMP/tree" -- bash -c 'docker run -d --name leak image; docker network create leaknet; docker volume create leakvol; docker ps -a --format x' >"$TMP/o" 2>"$TMP/e"
grep -q "leak" "$FAKE/calls" && grep -qE 'docker run --label ruum.buildbox.run='"$K"'\.[0-9a-f]{8}\.[0-9]+\.[0-9]+ -d --name leak image' "$FAKE/calls" && ok "what the command makes carries the run's ID" || bad "no label: $(grep leak "$FAKE/calls")"
is "$(find "$FAKE" -name "*.leak*")" "" "its container, network and volume are gone after the run"
grep -q 'rm -f -v leak' "$FAKE/calls" && ok "the container goes with its anonymous volumes" || bad "removed without -v"
has "$(cat "$TMP/e")" "removed container leak of the ended run" "the run says what it left"
[[ -e "$FAKE/container.pg-other" ]] && ok "another key's Postgres stays" || bad "another key's Postgres is gone"
box "$K" "$TMP/tree" -- bash -c 'docker run -d --name kept image; (sleep 2; echo late words) & sleep 30 >/dev/null 2>&1 &' >/dev/null 2>"$TMP/e"
[[ -e "$FAKE/container.kept" ]] && ok "a process that the command left running keeps its container" || bad "the container of a live process is gone"
is "$(box "$K" --status 2>&1 | cut -d' ' -f2,3)" "ended 0" "... though the command itself has ended"
echo under >"$TMP/tree/file"
rc=0; out="$(box "$K" "$TMP/tree" -- true 2>&1)" || rc=$?
is "$rc:$(cat "$BOXHOME/w/$K/file")" "75:late" "a process that a command left keeps the name: nothing is copied under it"
leader="$(cut -d. -f3 "$BOXHOME/w/.$K.run" 2>/dev/null)"
has "$(box "$K" --kill 2>&1)" "ended what still ran" "--kill ends it"
kill -0 -- "-${leader:-999999999}" 2>/dev/null && bad "--kill left a process" || ok "... every process of its group"
is "$(box "$K" "$TMP/tree" -- cat file 2>/dev/null)" under "... and the name is free again, with its worktree and databases"
has "$(box "$K" --kill 2>&1)" "nothing runs" "--kill without a run does nothing"
box "$K" "$TMP/tree" -- bash -c 'docker run -d --name away image; setsid sleep 47 >/dev/null 2>&1 & sleep 0.3' >/dev/null 2>&1
[[ -e "$FAKE/container.away" ]] && ok "a process in a session of its own keeps its container too" || bad "the container of an escaped process is gone"
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 75 "... and the name"
box "$K" --kill >/dev/null 2>&1
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 0 "... until --kill, which ends it"
# No environment, no process group, no session of the run: only the leader still knows it.
HIDE='docker run -d --name hidden image; setsid env -u BUILDBOX_RUN bash -c "echo \$\$ >\"\$HOME/hidden\"; exec sleep $0" >/dev/null 2>&1 & until [[ -s "$HOME/hidden" ]]; do sleep 0.1; done'
box "$K" "$TMP/tree" -- bash -c "$HIDE" 49 >/dev/null 2>"$TMP/e"
hidden="$(cat "$BOXHOME/hidden")"
[[ "$(ps -o pgid= -p "$hidden" | tr -d ' ')" == "$hidden" ]] && ! grep -qz '^BUILDBOX_RUN=' "/proc/$hidden/environ" && ok "control: a process without the run's group and environment" || bad "control: the process has a sign of the run"
has "$(cat "$TMP/e")" "left processes running" "the run says that a process is left"
env HOME="$BOXHOME" PATH="$FAKE_PATH" bash "$TMP/box/sweep.sh" >/dev/null 2>&1
[[ -e "$FAKE/container.hidden" ]] && ok "it keeps its container, also from another sweep" || bad "the container of a hidden process is gone"
echo over >"$TMP/tree/file"
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc:$(cat "$BOXHOME/w/$K/file")" "75:under" "... and the name, and its files"
box "$K" --kill >/dev/null 2>&1
kill -0 "$hidden" 2>/dev/null && bad "--kill left the hidden process" || ok "--kill ends it"
[[ ! -e "$FAKE/container.hidden" ]] && ok "... and then its container goes" || bad "the container of the hidden process stays after --kill"
rm -f "$BOXHOME/hidden"
box "$K" "$TMP/tree" -- bash -c "$HIDE" 4 >/dev/null 2>&1
[[ -e "$FAKE/container.hidden" ]] && ok "control: the container is there while the process lives" || bad "control: no container"
for _ in $(seq 1 100); do [[ -e "$FAKE/container.hidden" ]] || break; sleep 0.1; done
[[ ! -e "$FAKE/container.hidden" ]] && ok "the run removes its things when its last process ends by itself" || bad "the container stays after the last process"
sleep 0.5
# A hidden process that ignores SIGTERM.
box "$K" "$TMP/tree" -- bash -c 'docker run -d --name stubborn image; setsid env -u BUILDBOX_RUN bash -c "trap : TERM; echo \$\$ >\"\$HOME/stubborn\"; while :; do sleep 1; done" >/dev/null 2>&1 & until [[ -s "$HOME/stubborn" ]]; do sleep 0.1; done' >/dev/null 2>&1
[[ -e "$FAKE/container.stubborn" ]] || bad "control: no container"
touch "$FAKE/slowdocker"; box "$K" --kill >/dev/null 2>&1; rm "$FAKE/slowdocker"
[[ ! -e "$FAKE/container.stubborn" ]] && ok "--kill removes the run's things, also when it ended the leader's sweep" || bad "the container stays after --kill"
kill -0 "$(cat "$BOXHOME/stubborn")" 2>/dev/null && bad "--kill left a process that ignores SIGTERM" || ok "--kill ends a hidden process that ignores SIGTERM"
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 0 "... and the name is free"
# A process that not even SIGKILL ends (it waits in the kernel): a server part whose kill never
# signals the hidden process stands for it.
sed 's#^action=$1 name=$2$#&\nkill() { local a b=(); for a in "$@"; do [[ $a == "$(cat "$HOME/hidden")" ]] || b+=("$a"); done; [[ ${\#b[@]} -lt 2 ]] || builtin kill "${b[@]}"; }#; s#seq 1 50); do busy#seq 1 5); do busy#; s#seq 1 100); do busy#seq 1 5); do busy#' "$TMP/box/run.sh" >"$TMP/box/unkillable.sh"
unkillable() { env PATH="$TMP/bin:$PATH" BUILDBOX_HOST=box BUILDBOX_KEY=/dev/null bash "$TMP/box/unkillable.sh" "$@" 2>&1; }
rm -f "$BOXHOME/hidden"
box "$K" "$TMP/tree" -- bash -c "$HIDE" 51 >/dev/null 2>&1
rc=0; out="$(unkillable "$K" --kill)" || rc=$?
is "$rc" 75 "--kill fails when a process does not end"
has "$out" "$(cat "$BOXHOME/hidden") " "... and names it"
rc=0; unkillable "$K" --stop >/dev/null || rc=$?
is "$rc:$(cat "$BOXHOME/w/$K/file")" 75:over "--stop deletes nothing under it"
kill -0 "$(cat "$BOXHOME/hidden")" 2>/dev/null && [[ -e "$FAKE/container.hidden" ]] && ok "control: the process and its container are still there" || bad "control: the process has ended"
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 75 "... and the name stays taken"
# The list of processes cannot be read (a fork that fails): that is not an empty list.
printf '#!/bin/sh\nexit 1\n' >"$TMP/bin/ps"; chmod +x "$TMP/bin/ps"
rc=0; unkillable "$K" --kill >/dev/null || rc=$?
is "$rc" 75 "--kill fails when it cannot list the processes"
rc=0; unkillable "$K" --stop >/dev/null || rc=$?
rm "$TMP/bin/ps"
is "$rc:$(cat "$BOXHOME/w/$K/file")" 75:over "... and --stop deletes nothing"
kill -0 "$(cat "$BOXHOME/hidden")" "$(cut -d. -f3 "$BOXHOME/w/.$K.run")" 2>/dev/null && ok "control: the process and the leader are still there" || bad "control: the process or the leader has ended"
box "$K" --kill >/dev/null 2>&1
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 0 "... until the process can end"
[[ ! -e "$FAKE/container.kept" ]] && ok "the container of the ended process goes with the next run" || bad "the container of the ended process stays"
sleep 0.3

echo "== sweep.sh"
sweep() { env HOME="$BOXHOME" PATH="$FAKE_PATH" bash "$TMP/box/sweep.sh" "$@" 2>&1; }
boot="$(cut -c1-8 /proc/sys/kernel/random/boot_id)"
startof() { local s; read -r s <"/proc/$1/stat"; s="${s##*) }"; awk '{ print $20 }' <<<"$s"; }
reset() { rm -f "$FAKE"/container.* "$FAKE"/network.* "$FAKE"/volume.* "$FAKE"/anon.* "$FAKE"/image.* "$FAKE/imagelist" "$FAKE/fail"; }
con() { printf 'name=%s\nrun=%s\nimage=%s\nagent=%s\nmanaged=%s\ntest=%s\nport=%s\n' "$1" "$2" "${3:-plain}" "${4:-}" "${5:-}" "${6:-}" "${7:-}" >"$FAKE/container.$1"; }
there() { [[ -e "$FAKE/$1" ]] && ok "$2" || bad "$2 (it is gone)"; }
away() { [[ ! -e "$FAKE/$1" ]] && ok "$2" || bad "$2 (it is still there)"; }
reset
sleep 60 & live=$!
setsid bash -c 'sleep 60 & echo $! >"$0"; echo $$ >"$0.leader"' "$TMP/orphan" # the leader ends, its child stays in the group
until_file "$TMP/orphan.leader"
con live "k.$boot.$live.$(startof "$live")"
con group "k.$boot.$(cat "$TMP/orphan.leader").1"
con reused "k.$boot.$live.1"
con ended "k.$boot.999999999.5"
con boot "k.00000000.$live.$(startof "$live")"
con odd "something else"
con agent "k.$boot.999999999.5" plain agent
con inherited "k.$boot.999999999.5" img; printf 'run=k.%s.999999999.5\n' "$boot" >"$FAKE/image.img"
con noimage "k.$boot.999999999.5" unreadable
con driver "k.$boot.999999999.5" img "" ruum-runtime
con copied "k.$boot.999999999.5" img2 "" ruum-runtime; printf 'run=k.%s.999999999.5\nmanaged=ruum-runtime\n' "$boot" >"$FAKE/image.img2"
con unowned "" plain "" "" r2b-1
printf 'run=k.%s.%s.%s\n' "$boot" "$live" "$(startof "$live")" >"$FAKE/network.livenet"
printf 'run=k.%s.999999999.5\n' "$boot" >"$FAKE/network.endednet"
a3="$(printf 'c%.0s' $(seq 64))" a1="$(printf 'a%.0s' $(seq 64))" a2="$(printf 'b%.0s' $(seq 64))"
printf 'made=%s\n' "$(date -d '7 hours ago' +%FT%TZ -u)" >"$FAKE/anon.$a1"
printf 'made=%s\n' "$(date -d '1 hour ago' +%FT%TZ -u)" >"$FAKE/anon.$a2"
printf 'made=%s\nrun=k.%s.%s.%s\n' "$(date -d '7 hours ago' +%FT%TZ -u)" "$boot" "$live" "$(startof "$live")" >"$FAKE/anon.$a3"
# id7 SECONDS-AGO: a UUIDv7 of that time.
id7() { local h; h="$(printf '%012x' $((($(date +%s) - $1) * 1000)))"; echo "${h:0:8}-${h:8}-7abc-8abc-0123456789ab"; }
O="$(id7 7200)" # two hours ago
# <label> <image> <name>: a test image with names in three registries, and an image of no test.
printf '%s\n' 'test i1 127.0.0.1:4001/ruum/a/'"$O"'@sha256:1' 'test i1 127.0.0.1:4002/ruum/a/'"$O"'@sha256:1' 'test i1 127.0.0.1:4003/ruum/c/'"$O"'@sha256:1' \
  'test i1 ruum-fixture:test' 'none i2 127.0.0.1:4002/other@sha256:2' >"$FAKE/imagelist"
con registry "" plain "" "" "" 4001
before="$(ls "$FAKE"; cat "$FAKE/imagelist")"
out="$(sweep --dry-run --all)"
is "$(ls "$FAKE"; cat "$FAKE/imagelist")" "$before" "--dry-run removes nothing"
has "$out" "would remove container ended" "--dry-run names what it would remove"
rc=0; out="$(sweep)" || rc=$?
is "$rc" 1 "something that cannot be read makes the sweep fail"
has "$out" "cannot read the image of container noimage: it stays" "... and is named"
there container.live "a live run's container stays, whatever its age"
there container.group "a run whose leader ended but whose group lives keeps its container"
away container.reused "a PID that another process has now does not keep a leftover"
away container.ended "an ended run's container goes"
away container.boot "a run before the restart of the server is over"
there container.odd "an ID that cannot be read proves nothing"
there container.agent "the containers of a key stay"
there container.inherited "a label from the image proves nothing"
there container.noimage "a container whose image cannot be read stays"
there container.copied "... unless the image has the driver's label too"
away container.driver "... but the Docker driver sets the label itself"
there container.unowned "a test container without a run label stays"
there network.livenet "a live run's network stays"
away network.endednet "an ended run's network goes"
away "anon.$a1" "an old anonymous volume without a container goes"
there "anon.$a2" "a young one stays"
there "anon.$a3" "an anonymous volume with the label of a live run stays"
grep -q ':4002/' "$FAKE/imagelist" && ok "without --all no image is touched" || bad "an image went without --all"
# A run that began eight hours ago and is alive could have made the volume, and one of three hours
# ago the image.
printf 'made=%s\n' "$(date -d '7 hours ago' +%FT%TZ -u)" >"$FAKE/anon.$a1"
echo "k.$boot.$live.$(startof "$live")" >"$BOXHOME/w/.k.run"; touch -d '8 hours ago' "$BOXHOME/w/.k.run"
sweep --all >/dev/null
there "anon.$a1" "an anonymous volume younger than a live run stays"
grep -q ':4002/ruum' "$FAKE/imagelist" && ok "an image younger than a live run stays" || bad "an image of a live run's time is gone"
rm "$BOXHOME/w/.k.run"
setsid sleep 60 & group=$!
sleep 0.2
echo "$group" >"$BOXHOME/w/.old.pid"; touch -d '8 hours ago' "$BOXHOME/w/.old.pid"
sweep >/dev/null
there "anon.$a1" "... also when the live run is of an older run.sh, which writes only the PID"
# A killed run left its files, and another process has its PID now: that is no live run.
echo "old.$boot.$group.1" >"$BOXHOME/w/.old.run"; touch -d '8 hours ago' "$BOXHOME/w/.old.run"
sweep >/dev/null
away "anon.$a1" "the PID file of a killed run does not count as a live run"
# An older run.sh got the PID of a killed run: it wrote only the PID file, later than the run file.
printf 'made=%s\n' "$(date -d '7 hours ago' +%FT%TZ -u)" >"$FAKE/anon.$a1"
touch -d '9 hours ago' "$BOXHOME/w/.old.run"
sweep >/dev/null
there "anon.$a1" "a live run of an older run.sh counts, also with the PID of a killed run"
rc=0; box old "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 75 "... and keeps its name"
echo "old.$boot.999999999.1" >"$BOXHOME/w/.old.run"
sweep >/dev/null
there "anon.$a1" "... also when a newer run file names another PID"
rm -f "$FAKE/anon.$a1"
kill "$group"; rm -f "$BOXHOME"/w/.old.*
printf 'made=%s\n' "$(date -d '7 hours ago' +%FT%TZ -u)" >"$FAKE/anon.$a1"
echo "k.$boot.$live.$(startof "$live")" >"$BOXHOME/w/.k.run"; touch -d '1 hour ago' "$BOXHOME/w/.k.run"
out="$(sweep --all)"
is "$(cut -d' ' -f3 "$FAKE/imagelist" | tr '\n' ' ')" "127.0.0.1:4001/ruum/a/$O@sha256:1 ruum-fixture:test 127.0.0.1:4002/other@sha256:2 " "--all: every name in a registry that is gone goes, and no other name or image"
echo 'test unreadableimage 127.0.0.1:4009/ruum/x/'"$O"'@sha256:9' >>"$FAKE/imagelist"
has "$(sweep --all)" "cannot read test image unreadableimage" "an image that cannot be read is named"
rm -f "$FAKE/container.noimage"; sed -i '/unreadableimage/d' "$FAKE/imagelist"
echo "test i5 127.0.0.1:4010/ruum/x/$O@sha256:9" >>"$FAKE/imagelist"; touch "$FAKE/rmifail"
rc=0; out2="$(sweep --all)" || rc=$?
has "$out2" "could not remove 1 of 1 image names of test registries that are gone (a container may use them): 127.0.0.1:4010/ruum/x/$O@sha256:9" "... and names it"
is "$rc" 1 "an image that cannot be removed makes the sweep fail"
rm -f "$FAKE/rmifail"
has "$out" "unowned" "--all lists the test containers without a run label"
away "anon.$a1" "... and the volume that is older than every live run goes"
rm -f "$BOXHOME/w/.k.run"
con ended "k.$boot.999999999.5"
echo "ps -a" >"$FAKE/fail"
rc=0; sweep >/dev/null || rc=$?
is "$rc" 1 "an engine that does not answer is an error, not an empty list"
rm -f "$FAKE/fail"
env "BUILDBOX_RUN=k.$boot.999999999.5" sleep 60 & marked=$!
sleep 0.2
sweep --run "k.$boot.999999999.5" >/dev/null
there container.ended "--run removes nothing while a process has the run's ID"
kill "$marked"; wait "$marked" 2>/dev/null
sweep --run "k.$boot.999999999.5" >/dev/null
away container.ended "--run removes what that run left"
con other "k.$boot.999999998.5"
sweep --run "k.$boot.999999999.5" >/dev/null
there container.other "--run touches no other run"
rc=0; sweep --run nonsense >/dev/null || rc=$?
is "$rc" 64 "--run refuses what is no run ID"
kill "$live" "$(cat "$TMP/orphan")" 2>/dev/null

echo "== run.sh --stop"
mkdir -p "$BOXHOME/targets/$K" "$BOXHOME/targets/$K-mut7" "$BOXHOME/targets/$K-mut.work" "$BOXHOME/targets/$K-mutual" "$BOXHOME/w/$K-mutual" "$BOXHOME/targets/${K}b"
box "$K" --stop >/dev/null 2>&1
is "$(LC_ALL=C ls "$BOXHOME/targets" | tr '\n' ' ')" "$K-mutual ${K}b " "--stop removes the key's target and mutation copies, and no other key's (B-7)"
[[ -z "$(find "$BOXHOME/w" -maxdepth 1 -name ".$K.*" ! -name '*.lock' ! -name '*.sync')" && ! -e "/tmp/ruum-bb-$K" && ! -e "$BOXHOME/w/$K" ]] && ok "--stop removes the key's folders, logs and TMPDIR" || bad "--stop leaves $(find "$BOXHOME/w" -maxdepth 1 -name ".$K.*")"
box "$K" "$TMP/tree" --reset-db -- true >/dev/null 2>&1
grep -q "rm -f -v spicedb-$K pg-$K pgdata-$K" "$FAKE/calls" && ok "--reset-db starts with new databases (B-26)" || bad "--reset-db kept the databases"

printf 'name=pg-%s\n' "$K" >"$FAKE/container.pg-$K"; touch "$FAKE/sticky"
rc=0; out="$(box "$K" "$TMP/tree" --reset-db -- true 2>&1)" || rc=$?
is "$rc" 2 "--reset-db stops when an old database stays"
has "$out" "--reset-db could not remove" "... and says so"
rm -f "$FAKE/sticky" "$FAKE/container.pg-$K"

echo "== check.sh: places for full checks (backlog B-6)"
sed -n '/^full_check_place() {$/,/^}$/p' "$HERE/check.sh" >"$TMP/place.sh"
place() { env HOME="$BOXHOME" BUILDBOX_NAME=x FULL_CHECKS="$1" FULL_CHECK_POLL=0.1 bash -c '. "$0"; full_check_place; '"$2" "$TMP/place.sh"; }
place 1 'touch "$HOME/first"; until [[ -e "$HOME/end" ]]; do sleep 0.1; done' >/dev/null &
until_file "$BOXHOME/first"
has "$(place 2 true)" "PLACE 2 of 2" "a second check takes the second place"
place 1 'touch "$HOME/second"' >"$TMP/o" &
sleep 0.6
[[ ! -e "$BOXHOME/second" ]] && grep -q WAIT "$TMP/o" && ok "one check too many waits and says so" || bad "no wait: $(cat "$TMP/o")"
touch "$BOXHOME/end"
until_file "$BOXHOME/second" && ok "... and goes on when a place is free" || bad "it waits for ever"
wait

echo "== e2e_network_changed.py (backlog T-362)"
NC="$HERE/../e2e_network_changed.py"
results() { # results FOLDER FAILED-TESTS TRACE-TEXT...: one trace per text
  local d="$TMP/$1" n="$2" i=0 t; shift 2
  mkdir -p "$d"
  python3 -c 'import json,sys; print(json.dumps({"status": "failed", "failedTests": ["t"] * int(sys.argv[1])}))' "$n" >"$d/.last-run.json"
  for t in "$@"; do i=$((i + 1)); mkdir -p "$d/t$i"; python3 -c 'import sys,zipfile; zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED).writestr("0-trace.network", sys.argv[2])' "$d/t$i/trace.zip" "$t"; done
}
nc() { python3 "$NC" "$TMP/$1" 2>/dev/null; }
N='{"error":"net::ERR_NETWORK_CHANGED"}'
results nc1 1 "$N"; nc nc1 && ok "a failed test whose trace has the error runs again" || bad "nc1"
results nc2 2 "$N" '{"error":"none"}'; nc nc2 && bad "a real failure next to it runs again" || ok "one real failure among them: nothing runs again"
results nc3 2 "$N"; nc nc3 && bad "a failure without a trace runs again" || ok "a failed test without a trace is a real failure"
results nc4 4 "$N" "$N" "$N" "$N"; nc nc4 && bad "four failures run again" || ok "more than three failures are not explained away"
results nc5 1 "$N"; echo broken >"$TMP/nc5/t1/trace.zip"; nc nc5 && bad "a broken trace runs again" || ok "a trace that cannot be read is a real failure"

echo "== run.sh: --attach does not stop the command (backlog B-78)"
rm -f "$BOXHOME/attach-started" "$BOXHOME/attach-done" "$BOXHOME/attach-finished" "$TMP/attach.out" "$TMP/attach.err"
box "$K" "$TMP/tree" --detach -- bash -c 'echo hello; touch "$HOME/attach-started"; until [[ -e "$HOME/attach-done" ]]; do sleep 0.1; done; touch "$HOME/attach-finished"' >/dev/null 2>&1
until_file "$BOXHOME/attach-started" || bad "control: detached command did not start"
box "$K" --attach >"$TMP/attach.out" 2>"$TMP/attach.err" &
attach_pid=$!
for _ in $(seq 1 100); do grep -q hello "$TMP/attach.out" 2>/dev/null && break; sleep 0.1; done
grep -q hello "$TMP/attach.out" && ok "control: --attach received output" || bad "control: --attach received no output"
client="$(pgrep -P "$attach_pid" -f box/run.sh | head -1)" # box is a function: its subshell is attach_pid
kill -TERM "${client:-$attach_pid}" 2>/dev/null || true
rc=0; wait "$attach_pid" || rc=$?
is "$rc" 130 "SIGTERM ends --attach"
pgrep -f "buildbox follow $K " >/dev/null && bad "--attach left its connection behind" || ok "... and its connection"
has "$(cat "$TMP/attach.err")" "detached; the command goes on" "... and says that the command goes on"
has "$(box "$K" --status 2>&1)" running "--attach SIGTERM leaves the command running on the server"
touch "$BOXHOME/attach-done"
until_file "$BOXHOME/attach-finished" && ok "... and the command finishes on its own" || bad "the command stopped when --attach ended"
for _ in $(seq 1 50); do [[ -s "$BOXHOME/w/.$K.pid" ]] || break; sleep 0.1; done
has "$(box "$K" --status 2>&1)" "ended 0" "... with its own exit status"

echo "== run.sh: waits for free memory (backlog B-78)"
memory() { printf 'MemTotal:       99999999 kB\nMemAvailable:   %s kB\n' "$(($1 * 1024))" >"$TMP/meminfo.new"; mv "$TMP/meminfo.new" "$TMP/meminfo"; }
until_line() { for _ in $(seq 1 150); do grep -q "$1" "$2" 2>/dev/null && return 0; sleep 0.1; done; return 1; }
memory 512
rm -f "$BOXHOME/mem-ran"
BOXENV=(BUILDBOX_MIN_FREE_MB=1024 BUILDBOX_MEM_POLL=0.1 BUILDBOX_MEMINFO="$TMP/meminfo")
box "$K" "$TMP/tree" -- bash -c 'touch "$HOME/mem-ran"; echo mem-ok' >"$TMP/mem.out" 2>"$TMP/mem.err" &
mem_pid=$!
until_line "512 MiB are free, 1024 MiB needed" "$TMP/mem.err" && ok "a run waits for free memory and says so" || bad "no wait message: $(cat "$TMP/mem.err")"
sleep 0.5
[[ ! -e "$BOXHOME/mem-ran" ]] && ok "... and does not start the command yet" || bad "command started while memory was low"
memory 2048
rc=0; wait "$mem_pid" || rc=$?
is "$rc:$(cat "$TMP/mem.out")" 0:mem-ok "... and starts it once memory is free"
memory 512
rm -f "$BOXHOME/mem-ran"
box "$K" "$TMP/tree" --detach -- touch "$BOXHOME/mem-ran" >/dev/null 2>&1
box "$K" --kill >/dev/null 2>&1
has "$(box "$K" --status 2>&1)" "ended 143" "--kill stops a run that waits for memory"
rc=0; BOXENV+=(BUILDBOX_MEM_WAIT_SECONDS=1)
box "$K" "$TMP/tree" -- touch "$BOXHOME/mem-ran" >/dev/null 2>"$TMP/mem.err" || rc=$?
is "$rc" 125 "the wait for memory has an end"
has "$(cat "$TMP/mem.err")" "The command did not start; try again" "... with a clear message"
[[ ! -e "$BOXHOME/mem-ran" ]] && ok "... and neither command ran" || bad "a command ran without memory"
# A run of an older run.sh that has just started counts, too.
sleep 60 & older=$!
echo "$older" >"$BOXHOME/w/.${K}old.pid"
memory 1536
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>"$TMP/mem.err" || rc=$?
is "$rc" 125 "a run waits for the memory of an older run.sh's run that has just started"
has "$(cat "$TMP/mem.err")" "2048 MiB needed (1 other runs" "... and says so"
kill "$older"; rm -f "$BOXHOME/w/.${K}old.pid"
memory 512
# Two runs wait; there is memory for one and a half. The second waits until the first shows its use.
sed -i 's/^START_SECONDS = 60 /START_SECONDS = 4 /' "$TMP/box/supervise.py"
grep -q '^START_SECONDS = 4 ' "$TMP/box/supervise.py" || bad "control: START_SECONDS is not shorter"
BOXENV=(BUILDBOX_MIN_FREE_MB=1024 BUILDBOX_MEM_POLL=0.1 BUILDBOX_MEMINFO="$TMP/meminfo")
for n in 1 2; do
  box "${K}m$n" "$TMP/tree" -- bash -c 'date +%s%N >"$HOME/at.$BUILDBOX_NAME"; sleep 6' >/dev/null 2>"$TMP/mem.err$n" &
done
until_line "waiting for free memory" "$TMP/mem.err1" && until_line "waiting for free memory" "$TMP/mem.err2" || bad "control: two runs do not wait"
memory 1536
wait
gap=$(($(cat "$BOXHOME/at.${K}m1") - $(cat "$BOXHOME/at.${K}m2"))); gap=$((${gap#-} / 1000000))
[[ $gap -ge 3000 ]] && ok "two runs that wait do not start together ($gap ms apart)" || bad "two runs started $gap ms apart"
# Memory for all of them: runs that waited still do not start in the same second.
memory 512
for n in 1 2 3; do
  box "${K}m$n" "$TMP/tree" -- bash -c 'date +%s%N >"$HOME/at.$BUILDBOX_NAME"' >/dev/null 2>"$TMP/mem.err$n" &
done
for n in 1 2 3; do until_line "waiting for free memory" "$TMP/mem.err$n" || bad "control: run $n does not wait"; done
memory 99999
wait
gaps="$(sort -n "$BOXHOME/at.${K}m1" "$BOXHOME/at.${K}m2" "$BOXHOME/at.${K}m3" | awk 'NR > 1 { printf "%d ", ($1 - last) / 1000000 } { last = $1 }')"
read -r gap1 gap2 <<<"$gaps"
[[ ${gap1:-0} -ge 4000 && ${gap2:-0} -ge 4000 ]] && ok "runs that waited start apart also with much memory ($gaps ms)" || bad "runs that waited started $gaps ms apart"
for n in 1 2 3; do box "${K}m$n" --stop >/dev/null 2>&1; done
# The wait for memory ends while others start: with enough memory the run still waits for its turn.
memory 512
BOXENV+=(BUILDBOX_MEM_WAIT_SECONDS=5)
(rc=0; box "$K" "$TMP/tree" -- bash -c 'date +%s%N >"$HOME/at.turn"' >/dev/null 2>"$TMP/mem.err" || rc=$?; echo "$rc" >"$TMP/rc.turn") &
until_line "waiting for free memory" "$TMP/mem.err" || bad "control: the run does not wait"
touch "$BOXHOME/w/.buildbox/started"
memory 99999
for _ in $(seq 1 16); do touch "$BOXHOME/w/.buildbox/started"; last="$(date +%s%N)"; sleep 0.5; done
wait
gap=$((($(cat "$BOXHOME/at.turn" 2>/dev/null || echo 0) - last) / 1000000))
[[ "$(cat "$TMP/rc.turn")" == 0 && $gap -ge 4000 ]] && ok "... also when the wait for memory has ended ($gap ms)" || bad "at the end of the wait: status $(cat "$TMP/rc.turn"), $gap ms after the last start"
cp "$HERE/supervise.py" "$TMP/box/supervise.py"

echo "== run.sh: limits of the output and the disk (backlog O-100)"
limited() { rc=0; box "$K" "$TMP/tree" -- "$@" >/dev/null 2>"$TMP/lim.err" || rc=$?; }
put='head -c "$1" /dev/zero | tr "\0" x >"$2"; sync "$2"; sleep "$3"'
mb=1048576
BOXENV=(BUILDBOX_MAX_OUTPUT_MB=1 BUILDBOX_LIMIT_KILL_GRACE=1)
limited yes
is "$rc" 125 "a command that writes output without end is stopped"
has "$(cat "$TMP/lim.err")" "MiB of output (BUILDBOX_MAX_OUTPUT_MB=1)" "... and run.sh says why"
limited bash -c 'trap "" TERM; (setsid env -i bash -c "trap \"\" TERM; sleep 60" &); yes >&2'
is "$rc" 125 "... also on standard error, when it ignores SIGTERM"
is "$(box "$K" --kill 2>&1 | tail -1)" "$K: nothing runs" "... with every process that it started"
limited bash -c '(sleep 6; exec yes) & exit 0'
is "$rc" 0 "a process that the command left does not change the status that the caller gets"
for _ in $(seq 1 150); do [[ -s "$BOXHOME/w/.$K.pid" ]] || break; sleep 0.1; done
has "$(box "$K" --status 2>&1)" "ended 125" "... but it is stopped at the limit, and --status says so"
limited head -c 900000 /dev/zero
is "$rc" 0 "output under the limit is fine"
head -c $((3 * mb)) /dev/urandom >"$TMP/tree/existing.bin"
BOXENV=(BUILDBOX_MAX_DISK_MB=1 BUILDBOX_MAX_TARGET_MB=6 BUILDBOX_DISK_POLL=0.2)
limited sleep 1
is "$rc" 0 "what is there before the run does not count"
limited bash -c "$put" put $((3 * mb)) "/tmp/ruum-bb-$K/big" 20
is "$rc" 125 "a run whose TMPDIR grows past the limit is stopped"
has "$(cat "$TMP/lim.err")" "worktree and TMPDIR grew by" "... and run.sh says why"
limited bash -c "$put" put $((3 * mb)) big.log 20
is "$rc" 125 "... also for a file at the top of the worktree"
limited bash -c 'mkdir -p "$TMPDIR/many" && cd "$TMPDIR/many" && seq 1 3000 | xargs mkdir; sleep 20'
[[ "$(stat -c %b "/tmp/ruum-bb-$K/many/1")" == 0 ]] && ok "skipped: folders take no blocks on this file system" || is "$rc" 125 "... also for folders without a file"
rm -rf "/tmp/ruum-bb-$K/many"
limited bash -c "$put" put $((3 * mb)) "$BOXHOME/targets/$K/obj" 1
is "$rc" 0 "the cargo target counts apart from the rest"
limited bash -c "$put" put $((9 * mb)) "$BOXHOME/targets/$K/obj2" 20
is "$rc" 125 "... with a limit of its own"
has "$(cat "$TMP/lim.err")" "cargo target grew by" "... and run.sh says which"
rm -f "$TMP/tree/existing.bin"
BOXENV=(BUILDBOX_MIN_FREE_DISK_MB=999999999)
rm -f "$BOXHOME/no-disk-ran"
limited touch "$BOXHOME/no-disk-ran"
is "$rc" 125 "nothing starts when the disk is almost full"
has "$(cat "$TMP/lim.err")" "MiB of disk are free" "... and run.sh says why"
[[ ! -e "$BOXHOME/no-disk-ran" ]] && ok "... and the command never runs" || bad "command ran despite low disk space"
# The disk gets full under three runs: only the one that grows most is stopped.
sed -i 's#^        return st.f_bavail \* st.f_frsize$#        return int(open(os.path.expanduser("~/free")).read())#; s#^GROWS_BYTES = 100 \* MIB#GROWS_BYTES = 1 * MIB#' "$TMP/box/supervise.py"
[[ "$(diff "$HERE/supervise.py" "$TMP/box/supervise.py" | grep -c '^>')" == 2 ]] || bad "control: the free disk is not faked"
echo $((100 * mb)) >"$BOXHOME/free"
rm -rf "$BOXHOME/w/.buildbox" # as on a server that never had it
BOXENV=(BUILDBOX_MIN_FREE_DISK_MB=50 BUILDBOX_DISK_POLL=0.3)
for n in 0 3 9; do
  (rc=0; box "${K}g$n" "$TMP/tree" -- bash -c "$put" put $((n * mb)) grown 8 >/dev/null 2>"$TMP/lim.err$n" || rc=$?; echo "$rc" >"$TMP/rc$n") &
done
for n in 0 3 9; do until_file "$BOXHOME/w/${K}g$n/grown" || bad "control: run $n does not write"; done
sleep 1.5; echo $((10 * mb)) >"$BOXHOME/free"
wait
is "$(cat "$TMP/rc0" "$TMP/rc3" "$TMP/rc9" | tr '\n' ' ')" "0 0 125 " "when the disk gets full, only the run that grows most is stopped"
has "$(cat "$TMP/lim.err9")" "this run grows most" "... and run.sh says why"
is "$(find "$BOXHOME/w/.buildbox" -name "*.[0-9]*")" "" "... and the runs leave no notes behind"
for n in 0 3 9; do box "${K}g$n" --stop >/dev/null 2>&1; done
cp "$HERE/supervise.py" "$TMP/box/supervise.py"
BOXENV=()

# A run that polls first sees old numbers of the others: it waits for new ones before it decides.
sed -i 's#^GROWS_BYTES = 100 \* MIB#GROWS_BYTES = 1 * MIB#; s#^        return st.f_bavail \* st.f_frsize$#        return int(open(os.path.expanduser("~/free")).read())#' "$TMP/box/supervise.py"
echo $((100 * mb)) >"$BOXHOME/free"; rm -f "$BOXHOME/w/.buildbox/stopped"
BOXENV=(BUILDBOX_MIN_FREE_DISK_MB=50 BUILDBOX_DISK_POLL=2)
(rc=0; box "${K}g3" "$TMP/tree" -- bash -c "$put" put $((3 * mb)) grown 9 >/dev/null 2>&1 || rc=$?; echo "$rc" >"$TMP/rc3") &
until_file "$BOXHOME/w/${K}g3/grown" || bad "control: the first run does not write"
sleep 1
(rc=0; box "${K}g9" "$TMP/tree" -- bash -c "sleep 0.5; $put" put $((9 * mb)) grown 9 >/dev/null 2>&1 || rc=$?; echo "$rc" >"$TMP/rc9") &
until_file "$BOXHOME/w/${K}g9/grown" || bad "control: the second run does not write"
echo $((10 * mb)) >"$BOXHOME/free"
wait
is "$(cat "$TMP/rc3" "$TMP/rc9" | tr '\n' ' ')" "0 125 " "the run that began to write last and writes most is the one that is stopped"
for n in 3 9; do box "${K}g$n" --stop >/dev/null 2>&1; done
cp "$HERE/supervise.py" "$TMP/box/supervise.py"
# The other run looks rarely, so its last note says "nothing": the decision waits for its next look.
sed -i 's#^GROWS_BYTES = 100 \* MIB#GROWS_BYTES = 1 * MIB#; s#^        return st.f_bavail \* st.f_frsize$#        return int(open(os.path.expanduser("~/free")).read())#' "$TMP/box/supervise.py"
echo $((100 * mb)) >"$BOXHOME/free"; rm -f "$BOXHOME/w/.buildbox/stopped"
BOXENV=(BUILDBOX_MIN_FREE_DISK_MB=50 BUILDBOX_DISK_POLL=6)
(rc=0; box "${K}g9" "$TMP/tree" -- bash -c "$put" put $((9 * mb)) grown 14 >/dev/null 2>&1 || rc=$?; echo "$rc" >"$TMP/rc9") &
until_file "$BOXHOME/w/${K}g9/grown" || bad "control: the run that looks rarely does not write"
BOXENV=(BUILDBOX_MIN_FREE_DISK_MB=50 BUILDBOX_DISK_POLL=0.3)
(rc=0; box "${K}g3" "$TMP/tree" -- bash -c "$put" put $((3 * mb)) grown 14 >/dev/null 2>&1 || rc=$?; echo "$rc" >"$TMP/rc3") &
until_file "$BOXHOME/w/${K}g3/grown" || bad "control: the run that looks often does not write"
echo $((10 * mb)) >"$BOXHOME/free"
wait
is "$(cat "$TMP/rc3" "$TMP/rc9" | tr '\n' ' ')" "0 125 " "an old note of another run stops nobody in its place"
for n in 3 9; do box "${K}g$n" --stop >/dev/null 2>&1; done
cp "$HERE/supervise.py" "$TMP/box/supervise.py"
# Standard error is a file on the full disk: the message is lost, the guard is not.
full_err() { # <command...>: the leader itself, with /dev/full as standard error
  local d="$TMP/fullerr"
  rm -rf "$d"; mkdir -p "$d/runs" "$d/w" "$d/tmp" "$d/target"
  rc=0
  env HOME="$BOXHOME" BUILDBOX_WORKTREE="$d/w" CARGO_TARGET_DIR="$d/target" TMPDIR="$d/tmp" "${BOXENV[@]}" \
    timeout -k 2 30 python3 -I "$TMP/box/supervise.py" full "$d/pid" "$d/run" "$d/runs" /dev/null "$@" >"$d/out" 2>/dev/full || rc=$?
}
BOXENV=(BUILDBOX_MAX_OUTPUT_MB=1 BUILDBOX_LIMIT_KILL_GRACE=1)
full_err bash -c 'echo $$ >"$TMPDIR/pid"; head -c 3000000 /dev/zero; exec sleep 60'
is "$rc:$(cat "$TMP/fullerr/runs/full.status" 2>&1)" 0:125 "a limit stops the command when no message can be written"
kill -0 "$(cat "$TMP/fullerr/tmp/pid")" 2>/dev/null && bad "the command goes on without its leader" || ok "... and the command is gone"
[[ ! -e "$TMP/fullerr/pid" && -z "$(find "$BOXHOME/w/.buildbox" -name "*.[0-9]*")" ]] && ok "... and nothing is left behind" || bad "the PID file or notes are left"
# The disk is full to the last byte when the command ends: the status still comes.
cat >"$TMP/nospace" <<'PY'
def full(path, mode="r"):
    if "w" in mode:
        raise OSError(28, "No space left on device", path)
    return __builtins__.open(path, mode)


PY
python3 - "$HERE/supervise.py" "$TMP/nospace" "$TMP/box/supervise.py" <<'PY' || bad "control: writes do not fail"
import sys
s, full = open(sys.argv[1]).read(), open(sys.argv[2]).read()
spawn = "    child = subprocess.Popen(\n"
assert s.count("def main(run,") == 1 and s.count(spawn) == 1
s = s.replace("def main(run,", full + "def main(run,").replace(spawn, '    globals()["open"] = full\n' + spawn)
open(sys.argv[3], "w").write(s)
PY
BOXENV=(BUILDBOX_MAX_OUTPUT_MB=1 BUILDBOX_LIMIT_KILL_GRACE=1)
limited yes
is "$rc" 125 "a run that filled the disk still gets its status"
[[ ! -e "$BOXHOME/w/.$K.pid" && -z "$(find "$BOXHOME/w/.buildbox" -name "*.[0-9]*")" ]] && ok "... and leaves nothing behind" || bad "a full disk leaves the PID file or notes"
cp "$HERE/supervise.py" "$TMP/box/supervise.py"
# A run of an older run.sh writes, and nobody knows how much: then the floor stops nothing.
sed -i 's#^        return st.f_bavail \* st.f_frsize$#        return 1#; s#^GROWS_BYTES = 100 \* MIB#GROWS_BYTES = 1 * MIB#; s#guard.free() < guard.min_free#False#' "$TMP/box/supervise.py"
sleep 60 & older=$!
echo "$older" >"$BOXHOME/w/.${K}old.pid"
touch -d @0 "$BOXHOME/w/.buildbox/stopped"
BOXENV=(BUILDBOX_MIN_FREE_DISK_MB=50 BUILDBOX_DISK_POLL=0.3)
limited bash -c "$put" put $((9 * mb)) grown 2
is "$rc" 0 "the floor stops nothing while an older run.sh runs"
has "$(cat "$TMP/lim.err")" "${K}old runs with an older run.sh" "... and run.sh says so"
full_err bash -c "$put" put $((9 * mb)) "$TMP/fullerr/w/grown" 2
is "$rc:$(cat "$TMP/fullerr/runs/full.status" 2>&1)" 0:0 "... and the run keeps its status when no message can be written"
# The PID file is old: its run is gone, and another process has its PID now.
touch -d '1 hour ago' "$BOXHOME/w/.${K}old.pid"
limited bash -c "$put" put $((9 * mb)) grown2 20
is "$rc" 125 "a process that only got the PID of an older run does not turn the floor off"
kill "$older"; rm -f "$BOXHOME/w/.${K}old.pid"
cp "$HERE/supervise.py" "$TMP/box/supervise.py"
BOXENV=()

echo "== run.sh: the number of compilers (backlog O-106)"
compilers() { box "$K" "$TMP/tree" -- "$@" bash -c 'echo "$CARGO_BUILD_JOBS"' 2>/dev/null; }
is "$(compilers env)" 6 "cargo starts 6 compilers at most"
BOXENV=(CARGO_BUILD_JOBS=3)
is "$(compilers env)" 3 "... or what the caller sets for run.sh"
BOXENV=(CARGO_BUILD_JOBS='3; echo no')
rc=0; box "$K" "$TMP/tree" -- true >/dev/null 2>&1 || rc=$?
is "$rc" 2 "... which must be a number"
BOXENV=()
is "$(compilers env CARGO_BUILD_JOBS=2)" 2 "... or what the command sets"

echo "== run.sh: the Docker volumes (backlog O-105)"
# The answers of Docker's API that the leader reads. Files of $FAKE/volumes: one per volume, with
# its size, the label of each container that uses it, and its own label. While $FAKE/hold is there,
# Docker does not say the sizes; with $FAKE/huge its answer is too long; with $FAKE/noexec no
# database measures its own volume; with $FAKE/nosizes it refuses to say the sizes; while $FAKE/stuck
# is there it does not answer what volumes there are.
mkdir -p "$FAKE/volumes"
cat >"$TMP/dockerd.py" <<'PY'
import http.server, json, os, socketserver, sys, time, urllib.parse
folder = os.environ["FAKE"] + "/volumes"

def read_volumes():
    return {n: open(f"{folder}/{n}").read().split() for n in os.listdir(folder) if not n.endswith(".new")}

class Docker(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        asked = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        _, kind, name, _ = self.path.split("/")
        if os.path.exists(folder + "/../noexec"):
            return self.send_error(500)
        if kind == "containers":  # of volume <name>, which it has at /data/<name>
            return self.answer(201, json.dumps({"Id": name}).encode() if asked["Cmd"][-1] == "/data/" + name else b"{}")
        self.answer(200, read_volumes()[name][0].encode() + b"\r\n")

    def do_GET(self):
        url = urllib.parse.urlsplit(self.path)
        query = dict(urllib.parse.parse_qsl(url.query))
        while url.path == "/system/df" and os.path.exists(folder + "/../hold"):
            open(folder + "/../held", "a").close()
            time.sleep(0.05)
        while url.path == "/volumes" and os.path.exists(folder + "/../stuck"):
            open(folder + "/../asked", "a").close()
            time.sleep(0.05)
        if url.path == "/system/df" and os.path.exists(folder + "/../nosizes"):
            open(folder + "/../refused", "a").close()
            return self.send_error(500)
        volumes = read_volumes()
        if url.path == "/containers/json":
            answer = [{"Id": n, "State": "running", "Labels": dict([c.split("=")]) if c != "-" else None,
                       "Mounts": [{"Type": "bind"}, {"Type": "volume", "Name": n, "Destination": "/data/" + n}]}
                      for n, v in volumes.items() for c in v[1].split(",")]
        elif url.path == "/volumes":
            answer = {"Volumes": [{"Name": n} for n in volumes]}
        elif url.path == "/system/df" and query == {"type": "volume"}:
            answer = {"Volumes": [
                {"Name": n, "Labels": {v[2].partition("=")[0]: v[2].partition("=")[2]} if v[2] != "-" else None,
                 "UsageData": {"Size": int(v[0]), "RefCount": 1}} for n, v in volumes.items()]}
            open(folder + "/../looks", "a").write("look\n")
        else:
            return self.send_error(404)
        body = json.dumps(answer).encode()
        self.answer(200, body + b" " * (5 << 20 if os.path.exists(folder + "/../huge") else 0))

    def answer(self, status, body):
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def address_string(self):
        return "unix"

    def log_message(self, *args):
        pass

class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True

    def handle_error(self, *args):  # a leader that ends, or that does not read to the end
        pass

Server(sys.argv[1], Docker).serve_forever()
PY
python3 "$TMP/dockerd.py" "$BUILDBOX_DOCKER_SOCK" & dockerd=$!
until_file "$BUILDBOX_DOCKER_SOCK" || bad "control: the fake Docker does not listen"
volume() { echo "$2 $3 $4" >"$FAKE/volumes/$1.new" && mv "$FAKE/volumes/$1.new" "$FAKE/volumes/$1"; }
looks() { # <n>: until Docker was asked n more times
  local want; want=$(($(wc -l <"$FAKE/looks") + $1))
  for _ in $(seq 1 300); do (($(wc -l <"$FAKE/looks") >= want)) && return 0; sleep 0.1; done; return 1
}
anon=com.docker.volume.anonymous=
: >"$FAKE/looks"
volume first $((5 * mb)) "ruum.buildbox.name=${K}v1" "$anon"
volume second $((5 * mb)) "ruum.buildbox.name=${K}v2" "$anon"
volume shared $((5 * mb)) "ruum.buildbox.name=${K}v1" - # a volume with a name, which others use too
volume nobody $((5 * mb)) - "$anon"                     # of no known key
volume borrowed $((5 * mb)) "ruum.buildbox.name=${K}v1,ruum.buildbox.name=${K}other" "$anon" # of two keys
volume lent $((5 * mb)) "ruum.buildbox.name=${K}v1,ruum.buildbox.name=${K}other" "$anon"
BOXENV=(BUILDBOX_MAX_VOLUME_MB=2 BUILDBOX_DISK_POLL=0.2 BUILDBOX_LIMIT_KILL_GRACE=1)
for n in 1 2; do
  (rc=0; box "${K}v$n" "$TMP/tree" -- bash -c 'touch started; until [[ -e "$HOME/volumes-end" ]]; do sleep 0.1; done' >/dev/null 2>"$TMP/vol.err$n" || rc=$?; echo "$rc" >"$TMP/vol.rc$n") &
  volruns[n]=$!
done
for n in 1 2; do until_file "$BOXHOME/w/${K}v$n/started" || bad "control: run $n does not start"; done
looks 6 || bad "control: the leaders do not ask Docker"
volume shared $((50 * mb)) "ruum.buildbox.name=${K}v1" -
volume nobody $((50 * mb)) - "$anon"
volume borrowed $((50 * mb)) "ruum.buildbox.name=${K}v1,ruum.buildbox.name=${K}other" "$anon"
volume second $((6 * mb)) "ruum.buildbox.name=${K}v2" "$anon"
looks 8
volume borrowed $((50 * mb)) "ruum.buildbox.name=${K}v1" "$anon" # the other key is gone: what it wrote does not count
volume lent $((50 * mb)) "ruum.buildbox.name=${K}v1" "$anon" # ... also when it wrote and left between two looks
looks 8; sleep 1
[[ ! -e "$TMP/vol.rc1" && ! -e "$TMP/vol.rc2" ]] && ok "volumes of others, and growth under the limit, stop nobody" || bad "a run was stopped for a volume that is not its own"
volume second $((9 * mb)) "ruum.buildbox.name=${K}v2" "$anon"
until_file "$TMP/vol.rc2"
is "$(cat "$TMP/vol.rc2")" 125 "a run whose own volumes grow over the limit is stopped"
has "$(cat "$TMP/vol.err2")" "its Docker volumes grew by 4 MiB to 9 MiB (BUILDBOX_MAX_VOLUME_MB=2)" "... and run.sh says why"
# A volume that the run made itself, whatever its name.
made="ruum.buildbox.run=$(cat "$BOXHOME/w/.${K}v1.run")"
volume made $((9 * mb)) "$made,ruum.buildbox.name=${K}other" "$made"
looks 4; sleep 1
[[ ! -e "$TMP/vol.rc1" ]] && ok "a volume that the run made and another key uses stops nobody" || bad "a run was stopped for a volume that another key uses"
volume alone $((9 * mb)) "$made" "$made"
until_file "$TMP/vol.rc1"
is "$(cat "$TMP/vol.rc1")" 125 "... also for a volume that the run made"
touch "$BOXHOME/volumes-end"; wait "${volruns[@]}"
# What the command writes before Docker's first answer. A large database from before does not count.
rm -f "$FAKE/volumes"/* "$BOXHOME/volumes-end"
early() { # <case> [another user of the database]
  volume first $((50 * mb)) "ruum.buildbox.name=${K}v1${2:+,$2}" "$anon"
  rm -f "$FAKE/held" "$BOXHOME/w/${K}v1/started"; touch "$FAKE/hold"
  (rc=0; box "${K}v1" "$TMP/tree" -- bash -c 'touch started; until [[ -e "$HOME/volumes-end" ]]; do sleep 0.1; done' >/dev/null 2>"$TMP/early.err" || rc=$?; echo "$rc" >"$TMP/early.new"; mv "$TMP/early.new" "$TMP/early.$1") &
  early=$!
  until_file "$BOXHOME/w/${K}v1/started" && until_file "$FAKE/held" || bad "control: Docker is not asked"
  made="ruum.buildbox.run=$(cat "$BOXHOME/w/.${K}v1.run")"
}
early database
volume first $((59 * mb)) "ruum.buildbox.name=${K}v1" "$anon"
rm "$FAKE/hold"; until_file "$TMP/early.database"
is "$(cat "$TMP/early.database" 2>/dev/null)" 125 "what a run writes into its database before Docker's first answer counts"
has "$(cat "$TMP/early.err")" "grew by 9 MiB to 59 MiB" "... and what was there before does not"
touch "$BOXHOME/volumes-end"; wait "$early"; rm "$BOXHOME/volumes-end"
early made
volume own $((9 * mb)) "$made" "$made"
rm "$FAKE/hold"; until_file "$TMP/early.made"
is "$(cat "$TMP/early.made" 2>/dev/null)" 125 "... also into a volume that it made"
touch "$BOXHOME/volumes-end"; wait "$early"; rm -f "$BOXHOME/volumes-end" "$FAKE/volumes/own"
touch "$FAKE/noexec"
early unknown
rm "$FAKE/hold"; looks 4; sleep 1
[[ ! -e "$TMP/early.unknown" ]] && ok "a database that could not be measured before the command has the size of the first look" || bad "a run was stopped for what was in its database before"
touch "$BOXHOME/volumes-end"; wait "$early"; rm "$BOXHOME/volumes-end" "$FAKE/noexec"
# Who else uses a volume is remembered from every answer: one before the command, and one of a look
# that fails later.
early lent "ruum.buildbox.name=${K}other"
volume first $((59 * mb)) "ruum.buildbox.name=${K}v1" "$anon"
rm "$FAKE/hold"; looks 4; sleep 1
[[ ! -e "$TMP/early.lent" ]] && ok "what another key wrote stops nobody, when it was seen before the command only" || bad "a run was stopped for what another key wrote before the first look"
touch "$BOXHOME/volumes-end"; wait "$early"; rm "$BOXHOME/volumes-end"
early failed
rm "$FAKE/hold"; looks 4
touch "$FAKE/nosizes"; volume first $((50 * mb)) "ruum.buildbox.name=${K}v1,ruum.buildbox.name=${K}other" "$anon"
until_file "$FAKE/refused" || bad "control: no look fails"
rm "$FAKE/refused"; until_file "$FAKE/refused" # this look, or the one before, saw the other key
rm "$FAKE/refused"; until_file "$FAKE/refused"
volume first $((59 * mb)) "ruum.buildbox.name=${K}v1" "$anon"
rm "$FAKE/nosizes"; looks 4; sleep 1
[[ ! -e "$TMP/early.failed" ]] && ok "... or in a look that failed" || bad "a run was stopped for what another key wrote during a look that failed"
touch "$BOXHOME/volumes-end"; wait "$early"; rm "$BOXHOME/volumes-end"
# A signal while Docker does not answer before the command.
touch "$FAKE/stuck"; rm -f "$BOXHOME/w/${K}v1/started"
(rc=0; box "${K}v1" "$TMP/tree" -- touch started >/dev/null 2>&1 || rc=$?; echo "$rc" >"$TMP/stuck.rc") & early=$!
until_file "$FAKE/asked" || bad "control: Docker is not asked before the command"
began=$SECONDS; box "${K}v1" --kill >/dev/null 2>&1; wait "$early"
((SECONDS - began < 10)) && ok "--kill does not wait for a Docker that does not answer" || bad "--kill waited $((SECONDS - began)) s for Docker"
[[ "$(cat "$TMP/stuck.rc")" == 143 && ! -e "$BOXHOME/w/${K}v1/started" ]] && ok "... and the command does not start" || bad "the command started, or its status is $(cat "$TMP/stuck.rc")"
rm "$FAKE/stuck"
touch "$FAKE/huge"
rc=0; box "${K}v1" "$TMP/tree" -- sleep 1 >/dev/null 2>"$TMP/e" || rc=$?
is "$rc" 0 "an answer of Docker that is too long does not stop the run"
has "$(cat "$TMP/e")" "Docker answers with more than 4 MiB" "... and run.sh says so"
rm "$FAKE/huge"
# Without an answer of Docker the run goes on, and the other guards work.
kill "$dockerd"; rm -f "$BUILDBOX_DOCKER_SOCK"
BOXENV=(BUILDBOX_MAX_VOLUME_MB=2 BUILDBOX_DISK_POLL=0.2)
rc=0; box "${K}v1" "$TMP/tree" -- sleep 1 >/dev/null 2>"$TMP/e" || rc=$?
is "$rc" 0 "without an answer of Docker the run goes on"
has "$(cat "$TMP/e")" "the volumes of this run are not measured" "... and run.sh says so"
BOXENV+=(BUILDBOX_MAX_DISK_MB=1)
rc=0; box "${K}v1" "$TMP/tree" -- bash -c "$put" put $((3 * mb)) grown 20 >/dev/null 2>&1 || rc=$?
is "$rc" 125 "... and its files still count"
rm -rf "$FAKE/volumes" "$BOXHOME/volumes-end"
for n in 1 2; do box "${K}v$n" --stop >/dev/null 2>&1; done
BOXENV=()

echo "== mutation_check.sh: compiler killed vs compile error (backlog B-78)"
MR="$TMP/mutrepo"
MB="$TMP/mutbin"
MS="$TMP/mutstate"
mkdir -p "$MR/crates/ruum-testkit/scripts" "$MR/crates/ruum-testkit/mutations" "$MR/src" "$MB" "$MS"
cp "$HERE/../../crates/ruum-testkit/scripts/mutation_check.sh" "$MR/crates/ruum-testkit/scripts/mutation_check.sh"
printf 'fn rule() -> bool { true }\n' >"$MR/src/lib.rs"
cat >"$MR/crates/ruum-testkit/mutations/sample-rule.sh" <<'MUT'
DESCRIPTION="sample rule"
FILE="src/lib.rs"
PERL='s/fn rule\(\) -> bool \{ true \}/fn rule() -> bool { false }/'
TESTS="-p sample --lib"
PLACEHOLDER=0
MUT
cat >"$MB/cargo" <<'FAKECARGO'
#!/usr/bin/env bash
# Fake cargo driven by $MUT_STATE/mode and whether src/lib.rs is mutated.
mode="$(cat "$MUT_STATE/mode")"
if [[ "$*" == *"--no-run"* ]]; then
  if grep -q 'false' src/lib.rs; then
    n=0
    [[ -f "$MUT_STATE/mut_builds" ]] && n="$(cat "$MUT_STATE/mut_builds")"
    n=$((n + 1))
    echo "$n" >"$MUT_STATE/mut_builds"
    case "$mode" in
      sigkill_once)
        if [[ $n -eq 1 ]]; then
          echo "error: could not compile \`sample\`" >&2
          echo "Caused by:" >&2
          echo "  process didn't exit successfully: \`rustc --crate-name sample\` (signal: 9, SIGKILL: kill)" >&2
          exit 101
        fi
        exit 0 ;;
      ld_kill_once)
        if [[ $n -eq 1 ]]; then
          echo "error: linking with \`cc\` failed: exit status: 1" >&2
          echo "collect2: fatal error: ld terminated with signal 9 [Killed]" >&2
          exit 101
        fi
        exit 0 ;;
      cc_kill_once)
        if [[ $n -eq 1 ]]; then
          echo "  aarch64-linux-gnu-gcc: fatal error: Killed signal terminated program cc1" >&2
          exit 101
        fi
        exit 0 ;;
      always_137)
        exit 137 ;;
      compile_error_with_literal)
        echo "error: process didn't exit successfully: (signal: 9, SIGKILL: kill)" >&2
        echo "error: fatal error: Cannot allocate memory" >&2 # compile_error!("fatal error: ...")
        echo "error[E0425]: cannot find value \`missing\` in this scope" >&2
        echo "  --> src/lib.rs:1:1" >&2
        echo "   |" >&2
        echo ' 1 | let msg = "Cannot allocate memory (signal: 9)";' >&2
        echo "   |           ^^^^^^^ not found" >&2
        exit 101 ;;
    esac
  fi
  exit 0
fi
# Running tests: clean baseline passes, mutated code fails (KILLED).
if grep -q 'false' src/lib.rs; then
  [[ "$mode" != test_killed ]] || echo "  process didn't exit successfully: \`/t/sample-1\` (signal: 9, SIGKILL: kill)"
  [[ "$mode" != cargo_killed ]] || exit 137
  exit 101
fi
exit 0
FAKECARGO
chmod +x "$MB/cargo"
run_mut() {
  rm -f "$MS/mut_builds"
  echo "$1" >"$MS/mode"
  env PATH="$MB:$PATH" MUT_STATE="$MS" MUTATION_TARGET_DIR="$TMP/muttarget" \
    MUTATION_BUILD_RETRIES=2 MUTATION_BUILD_RETRY_WAIT=0 \
    bash "$MR/crates/ruum-testkit/scripts/mutation_check.sh" sample-rule 2>&1
}
rc=0; out="$(run_mut sigkill_once)" || rc=$?
is "$rc" 0 "mutation_check.sh retries when rustc gets SIGKILL and succeeds"
has "$out" "KILLED" "... and reports KILLED"
is "$(cat "$MS/mut_builds")" 2 "... after building twice"
rc=0; out="$(run_mut ld_kill_once)" || rc=$?
is "$rc" 0 "mutation_check.sh retries when ld is terminated with signal 9"
has "$out" "KILLED" "... and reports KILLED after linker OOM retry"
rc=0; out="$(run_mut cc_kill_once)" || rc=$?
is "$rc:$(cat "$MS/mut_builds")" 0:2 "mutation_check.sh retries when a C compiler is killed"
rc=0; out="$(run_mut test_killed)" || rc=$?
is "$rc" 1 "a test process that the system killed proves nothing"
has "$out" "BUILD_ERR" "... and is no KILLED"
rc=0; out="$(run_mut cargo_killed)" || rc=$?
has "$rc $out" "BUILD_ERR" "... nor when cargo itself was killed"
rc=0; out="$(run_mut always_137)" || rc=$?
is "$rc" 1 "mutation_check.sh fails when compiler is killed past all retries"
has "$out" "BUILD_ERR" "... with BUILD_ERR instead of BROKEN"
has "$out" "the compiler was killed" "... and says the compiler was killed"
is "$(cat "$MS/mut_builds")" 3 "... after 1 initial try plus 2 retries"
rc=0; out="$(run_mut compile_error_with_literal)" || rc=$?
is "$rc" 1 "mutation_check.sh fails immediately on a real compile error"
has "$out" "BROKEN" "... with BROKEN"
has "$out" "the mutated code does not compile" "... and says the mutated code does not compile"
is "$(cat "$MS/mut_builds")" 1 "... with zero retries even when quoted code mentions Cannot allocate memory / signal: 9"

echo "== dbhost_check.sh: refuses a used data cluster (backlog O-101)"
DBBIN="$TMP/dbhostbin"
mkdir -p "$DBBIN"
cat >"$DBBIN/docker" <<'FAKEDOCKER'
#!/usr/bin/env bash
if [[ "$*" == *"pg_database where datname not in"* ]]; then
  [[ "$(cat "$FAKE_DBHOST_COUNTS")" != down ]] || { echo "no such container" >&2; exit 1; }
  cat "$FAKE_DBHOST_COUNTS"
  exit 0
fi
exit 1
FAKEDOCKER
printf '#!/usr/bin/env bash\nexit 0\n' >"$DBBIN/psql"
printf '#!/usr/bin/env bash\necho postgis\n' >"$DBBIN/jq"
chmod +x "$DBBIN/docker" "$DBBIN/psql" "$DBBIN/jq"
run_dbhost() {
  echo "$1" >"$TMP/dbhost-counts"
  env PATH="$DBBIN:$PATH" FAKE_DBHOST_COUNTS="$TMP/dbhost-counts" \
    RUUM_DBHOST_URL="postgres://ruum_dbhost:pw@127.0.0.1:5435/postgres" \
    DBHOST_CHECK_CONTAINER="pgdata-test" \
    bash "$HERE/../dbhost_check.sh" 2>&1
}
rc=0; out="$(run_dbhost "2|0")" || rc=$?
is "$rc" 2 "dbhost_check.sh exits 2 when leftover databases exist"
has "$out" "is not fresh (2 database(s) and 0 per-database role(s)" "... and names the leftover databases"
has "$out" "--reset-db" "... and explains how to start from a fresh cluster"
rc=0; out="$(run_dbhost "0|7")" || rc=$?
is "$rc" 2 "dbhost_check.sh exits 2 when leftover per-database roles exist"
has "$out" "is not fresh (0 database(s) and 7 per-database role(s)" "... and names the leftover roles"
for answer in down "" "0|" "0|0 and more"; do
  rc=0; out="$(run_dbhost "$answer")" || rc=$?
  is "$rc:$(grep -c "cannot tell whether" <<<"$out")" 2:1 "dbhost_check.sh stops when the answer is '$answer'"
done
out="$(run_dbhost "0|0")" || true
[[ "$out" == *"== the cluster"* && "$out" != *"is not fresh"* ]] && ok "dbhost_check.sh proceeds on a fresh cluster (0|0)" || bad "dbhost_check.sh refused a fresh cluster: $out"

echo "== pre-push.sh: warns when branch does not contain origin/main (backlog M-277)"
PP="$TMP/prepush"
mkdir -p "$PP"
git -C "$PP" init -q -b main
git -C "$PP" config user.name "Test"
git -C "$PP" config user.email "test@example.com"
echo one >"$PP/README.md"
git -C "$PP" add README.md && git -C "$PP" commit -qm "m1"
git -C "$PP" checkout -qb behind
echo behind >"$PP/notes.txt"
git -C "$PP" add notes.txt && git -C "$PP" commit -qm "behind"
behind_sha="$(git -C "$PP" rev-parse HEAD)"
git -C "$PP" checkout -q main
echo two >"$PP/README.md"
git -C "$PP" add README.md && git -C "$PP" commit -qm "m2"
main_sha="$(git -C "$PP" rev-parse HEAD)"
git -C "$PP" update-ref refs/remotes/origin/main "$main_sha"
git -C "$PP" checkout -qb ahead
echo ahead >"$PP/notes.txt"
git -C "$PP" add notes.txt && git -C "$PP" commit -qm "ahead"
ahead_sha="$(git -C "$PP" rev-parse HEAD)"
rc=0; out="$(cd "$PP" && bash "$HERE/../pre-push.sh" "$behind_sha" 2>&1)" || rc=$?
is "$rc" 0 "pre-push.sh does not block a branch behind origin/main (warning only)"
has "$out" "WARNING:" "... and prints a warning"
has "$out" "does not contain origin/main" "... saying it does not contain origin/main"
rc=0; out="$(cd "$PP" && printf 'refs/heads/behind %s refs/heads/behind %040d\n' "$behind_sha" 0 | bash "$HERE/../pre-push.sh" --hook 2>&1)" || rc=$?
is "$rc" 0 "pre-push.sh --hook exits 0 on a branch behind origin/main"
has "$out" "does not contain origin/main" "... and warns in --hook mode too"
rc=0; out="$(cd "$PP" && bash "$HERE/../pre-push.sh" "$ahead_sha" 2>&1)" || rc=$?
is "$rc" 0 "pre-push.sh exits 0 on a branch containing origin/main"
[[ "$out" != *"does not contain origin/main"* ]] && ok "... with no origin/main warning" || bad "unexpected warning on rebased branch: $out"
rc=0; out="$(cd "$PP" && printf 'refs/heads/ahead %s refs/heads/ahead %040d\n' "$ahead_sha" 0 | bash "$HERE/../pre-push.sh" --hook 2>&1)" || rc=$?
is "$rc" 0 "pre-push.sh --hook exits 0 on a branch containing origin/main"
[[ "$out" != *"does not contain origin/main"* ]] && ok "... with no origin/main warning in --hook mode" || bad "unexpected warning in --hook mode: $out"

# main moved on the remote since the last fetch.
git init -q --bare "$TMP/remote.git"
git -C "$PP" remote add origin "$TMP/remote.git"
git -C "$PP" push -q "$TMP/remote.git" main ahead
git clone -q -b main "$TMP/remote.git" "$TMP/other"
echo three >"$TMP/other/README.md"
git -C "$TMP/other" -c user.name=Test -c user.email=test@example.com commit -qam m3 && git -C "$TMP/other" push -q origin main
rc=0; out="$(cd "$PP" && bash "$HERE/../pre-push.sh" "$ahead_sha" 2>&1)" || rc=$?
is "$rc" 0 "pre-push.sh does not block when main moved after the last fetch"
has "$out" "does not contain origin/main" "... and warns"

# --- card CISAFE: what did not work says so ---
# hcloud.py with an API of its own: ANSWERS is a JSON object "METHOD path" -> [status, body].
mkdir -p "$TMP/hc/.config/ruum" && echo HCLOUD_TOKEN=x >"$TMP/hc/.config/ruum/secrets.env" && echo key >"$TMP/hc/.config/ruum/buildbox_ed25519.pub"
hc() { # hc ANSWERS ARGUMENT...
  rc=0; out="$(HOME="$TMP/hc" ANSWERS="$1" python3 - "$HERE/hcloud.py" "${@:2}" 2>&1 <<'PY2'
import io, json, os, runpy, sys, time, urllib.error, urllib.request
answers = json.loads(os.environ['ANSWERS'])
class Answer(io.BytesIO):
    status = 200
def urlopen(req):
    path = req.full_url.split('/v1', 1)[1].split('?')[0]
    status, body = answers.get(f'{req.get_method()} {path}', [500, {'error': 'no answer'}])
    if status >= 400:
        raise urllib.error.HTTPError(req.full_url, status, '', {}, io.BytesIO(json.dumps(body).encode()))
    a = Answer(json.dumps(body).encode()); a.status = status
    return a
urllib.request.urlopen, time.sleep = urlopen, lambda s: None
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0], run_name='__main__')
PY2
)" || rc=$?
}
S='{"id":7,"name":"ruum-buildbox","status":"running","created":"now","server_type":{"name":"t","cores":1,"memory":1},"public_net":{"ipv4":{"ip":"192.0.2.1"}}}'
hc '{"GET /servers":[401,{"error":"unauthorized"}]}' delete
is "$rc" 1 "hcloud.py delete fails when it cannot read the servers"
[[ "$out" != *"no build server"* ]] && ok "... and does not say that there is none" || bad "hcloud.py says there is no server: $out"
hc '{"GET /servers":[200,{"servers":[]}]}' delete
is "$rc" 0 "hcloud.py delete without a server is done"
hc "{\"GET /servers\":[200,{\"servers\":[$S]}],\"DELETE /servers/7\":[423,{\"error\":\"locked\"}]}" delete
is "$rc" 1 "hcloud.py delete fails when the server stays"
hc "{\"GET /servers\":[200,{\"servers\":[$S]}],\"DELETE /servers/7\":[200,{}]}" delete
is "$rc" 0 "hcloud.py delete of a server"
hc '{"GET /firewalls":[200,{"firewalls":[{"id":3}]}],"POST /firewalls/3/actions/set_rules":[422,{"error":"bad"}]}' create --firewall-only
is "$rc" 1 "hcloud.py fails when the firewall keeps its old rules"
new='"GET /ssh_keys":[200,{"ssh_keys":[{"id":1}]}],"GET /firewalls":[200,{"firewalls":[{"id":3}]}],"POST /firewalls/3/actions/set_rules":[201,{}],"GET /servers":[200,{"servers":[]}],"POST /servers":[201,{"server":{"id":7}}]'
hc "{$new,\"GET /servers/7\":[200,{\"server\":{\"status\":\"starting\"}}]}" create --allow-ip any
is "$rc" 1 "hcloud.py create fails when the server never runs"
has "$out" "costs money" "... and says that it exists"
hc "{$new,\"GET /servers/7\":[200,{\"server\":$S}]}" create --allow-ip any
is "$rc" 0 "hcloud.py create of a server that runs"

# setup.sh: a step of the browser setup that fails is not hidden by the next one.
mkdir -p "$TMP/bs/bin" "$TMP/bs/base/web"
for c in npm npx sudo; do printf '#!/bin/sh\necho "%s $*" >>"$HOME/calls"\n[ "$FAILS" != %s ]\n' $c $c >"$TMP/bs/bin/$c"; done
chmod +x "$TMP/bs/bin/"*
browser() { rc=0; : >"$TMP/bs/calls"; out="$(HOME="$TMP/bs" BASE="$TMP/bs/base" FAILS="$1" PATH="$TMP/bs/bin:$PATH" bash -c 'set -euo pipefail; log() { :; }; die() { echo "$*" >&2; exit 1; }
'"$(sed -n '/^install_browser() {/,/^}/p' "$HERE/setup.sh")"'
install_browser' 2>&1)" || rc=$?; }
browser nothing; is "$rc" 0 "setup.sh installs the web dependencies and the browser"
is "$(grep -c . "$TMP/bs/calls")" 3 "... in three steps"
for c in npm sudo npx; do browser $c; is "$rc" 1 "setup.sh stops when $c fails"; done

# run.sh: a deleted file at the end of the list of files.
git init -q "$TMP/del" && touch "$TMP/del/a" "$TMP/del/z" && git -C "$TMP/del" add -A && rm "$TMP/del/z"
rc=0; out="$(SRC="$TMP/del" LIST="$TMP/del.list" bash -c "set -euo pipefail
$(sed -n '/^git -C "\$SRC" ls-files/,/^done >"\$LIST"/p' "$HERE/run.sh")" 2>&1)" || rc=$?
is "$rc:$(tr '\0' ' ' <"$TMP/del.list")" "0:a " "run.sh copies a worktree whose last file is deleted"

[[ $failed == 0 ]] && echo "buildbox: all passed"
exit "$failed"

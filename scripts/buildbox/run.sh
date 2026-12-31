#!/usr/bin/env bash
# Run a command for one agent on the Ruum build server (scripts/buildbox/README.md).
#
#   scripts/buildbox/run.sh <name> <worktree> [--detach] [--reset-db] -- <command...>
#   scripts/buildbox/run.sh <name> --attach | --status | --kill | --stop
#   scripts/buildbox/run.sh <name> --fetch <path in the worktree>  (to stdout)
#
# Call it bare, with the calling tool's own timeout: macOS has no GNU `timeout`, and `timeout
# run.sh ...` prints this usage text instead of running (backlog B-59).
#
# The first form copies the worktree (tracked and untracked files, with uncommitted changes; not
# ignored files, target*/, node_modules/ or .git) to ~/w/<name> on the server with rsync, deletes
# files there that are gone here, and runs the command in that folder. rsync compares contents
# (checksums), not times, and a file it writes gets the time of the sync: so cargo always sees a
# changed file as newer than its last build on that key, also after a rebase or a switch to
# another worktree gave the file an older time (backlog B-41, B-62). Unchanged files keep their
# time on the server. The command gets:
#   - the settings of the dev stack (`scripts/dev.sh env` of the base copy ~/ruum-server);
#   - CARGO_TARGET_DIR=~/targets/<name>, CARGO_INCREMENTAL=0, and CARGO_BUILD_JOBS=6 (the caller
#     can override CARGO_BUILD_JOBS), so agents never wait for one another's cargo lock or exhaust
#     memory with too many parallel compilers;
#   - its own Postgres: the container pg-<name> (the stack's image, its own port), started or
#     reused, in DATABASE_URL and TEST_DATABASE_URL;
#   - its own SpiceDB: the container spicedb-<name> (memory datastore, its own ports), started or
#     reused, in SPICEDB_ENDPOINT, RUUM_SPICEDB_ENDPOINT and RUUM_SPICEDB_HTTP_URL;
#   - its own data cluster: the container pgdata-<name>, built from the tree's own
#     deploy/dev/postgres-data (image ruum-buildbox-pgdata:<name>), started or reused, in
#     RUUM_DBHOST_URL and DBHOST_CHECK_CONTAINER, with RUUM_DBENGINE_REQUIRE_POSTGRES=1. A change
#     of that folder builds the image again and starts a new, empty cluster. A tree without the
#     folder keeps the stack's shared data cluster. `docker restart pgdata-<name>` (B-48) gives
#     the cluster a new port: rerun the tests in a new run.sh call, which reads the port again
#     (backlog B-60);
#   - a dev root of its own, ~/w/.<name>.dev, in RUUM_DEV_ROOT (scripts/e2e_browser.sh) and its
#     scripts/dev.sh in RUUM_DEV_SH (scripts/e2e_smoke.sh): a wrapper of the base copy's dev.sh
#     whose `env` prints the agent's Postgres, SpiceDB and data cluster instead of the stack's, next to a link to
#     the stack's deploy/dev/.env. So the e2e scripts use the agent's databases too;
#   - free ports for the e2e scripts: RUUM_E2E_PORT and RUUM_E2E_DAV_PORT (e2e_smoke.sh),
#     RUUM_E2E_BROWSER_PORT, RUUM_E2E_BROWSER_DAV_PORT, RUUM_E2E_WEB_PORT and RUUM_E2E_MOCK_PORT
#     (e2e_browser.sh). Node.js, npm and Playwright's Chromium come from setup.sh.
#   - TMPDIR=/tmp/ruum-bb-<name>, which --stop deletes, and a `docker` in front of PATH that gives
#     each container, network and volume that the command makes the label ruum.buildbox.run=<run
#     ID> (runid.sh). When the command ends, what it left in Docker is removed (sweep.sh); a
#     process that it left running, in whatever session, keeps its things until it ends. Containers made without the
#     docker command line need the label from BUILDBOX_RUN.
# The output streams here; the exit status is the command's. The command gets no stdin. Ctrl-C or
# SIGTERM stops the command on the server too.
#
# The command does not depend on this connection (backlog B-70): it runs in a session of its own and
# writes to log files on the server. When SSH drops, run.sh connects again and goes on where the
# output stopped, for up to BUILDBOX_RECONNECT_SECONDS (default 1800); after that it exits 255 and
# the command goes on. --attach shows the whole output of the last run of <name> and exits with its
# status, while it runs or after; interrupting --attach (Ctrl-C or SIGTERM) only detaches and leaves
# the command running (backlog B-78). --status says in one line how it stands. --detach starts the
# command and returns. Standard output and standard error stay apart, so their lines can change
# places when both go to one file.
#
# Guards on the server (backlog B-78, O-100). A run that a guard does not start, or stops, exits 125
# and says why; the setting 0 turns a guard off:
#   - The command starts when BUILDBOX_MIN_FREE_MB (10240) of memory are free: one rustc of
#     ruum_core takes up to 8 GB. Each other start of the last minute needs the same again, because
#     its memory does not show yet. The wait ends after BUILDBOX_MEM_WAIT_SECONDS (3600).
#   - The command is stopped when it writes more than BUILDBOX_MAX_OUTPUT_MB (256) of output, when
#     its cargo targets grow by more than BUILDBOX_MAX_TARGET_MB (102400; targets of 33 to 56
#     GB were measured), when the rest of its worktree and TMPDIR grow by more than
#     BUILDBOX_MAX_DISK_MB (20480), or when its Docker volumes (its databases and any volumes the
#     run creates) grow by more than BUILDBOX_MAX_VOLUME_MB (20480).
#   - With less than BUILDBOX_MIN_FREE_DISK_MB (10240) of free disk nothing starts, and of the runs
#     that go on only the one that grows most in that minute (including its Docker volumes) is
#     stopped.
#
# One run at a time per name: a call for a name whose command still runs, or that another call
# prepares, changes nothing and exits 75 (backlog B-64). Use a second name for side work. A
# process that a command left in the background keeps the name too, because it runs on the same
# files. --kill ends what runs and keeps the databases and the build.
# --reset-db starts with a new Postgres, SpiceDB and data cluster: for a tree that lacks migrations
# or schema relations that an earlier tree of this name had (backlog B-26).
# Not copied to the server: files named target, target.* and target-* (backlog B-30).
#
# --stop stops a running command of <name> and deletes its Postgres, SpiceDB and data cluster (with
# their data, and the data cluster's image), ~/targets/<name> (and
# ~/targets/<name>-mut* of mutation checks), ~/w/<name>, its dev root ~/w/.<name>.dev, its logs and TMPDIR.
#
# Settings: BUILDBOX_HOST (default 2.31.194.2), BUILDBOX_USER (ruum),
# BUILDBOX_KEY (~/.config/ruum/buildbox_ed25519), and those of the guards above, with
# BUILDBOX_MEM_POLL (10) and BUILDBOX_DISK_POLL (10): the seconds between two looks.
set -euo pipefail

HOST="${BUILDBOX_HOST:-2.31.194.2}"
DEST="${BUILDBOX_USER:-ruum}@$HOST"
KEY="${BUILDBOX_KEY:-$HOME/.config/ruum/buildbox_ed25519}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SSH=(ssh -i "$KEY" -o StrictHostKeyChecking=accept-new -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=30 -o ServerAliveCountMax=10)
RECONNECT="${BUILDBOX_RECONNECT_SECONDS:-1800}"
PAUSE="${BUILDBOX_RECONNECT_PAUSE:-10}"
# Passed to the server when they are set; supervise.py has the defaults.
GUARDS=(BUILDBOX_MIN_FREE_MB BUILDBOX_MEM_WAIT_SECONDS BUILDBOX_MEM_POLL BUILDBOX_MAX_OUTPUT_MB
  BUILDBOX_MAX_TARGET_MB BUILDBOX_MAX_DISK_MB BUILDBOX_MAX_VOLUME_MB BUILDBOX_MIN_FREE_DISK_MB
  BUILDBOX_DISK_POLL)

say() { printf '\033[1;34mbuildbox:\033[0m %s\n' "$*" >&2; }
die() { printf '\033[1;31mbuildbox error:\033[0m %s\n' "$*" >&2; exit 2; }
usage() { sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }

# The part that runs on the server: bash -c "$REMOTE" buildbox <action> <name> [args...]
read -r -d '' REMOTE <<'EOF' || true
set -euo pipefail
# The files of this script are private: the output of a failed check can hold a database URL or a
# token. The command itself runs with the umask of the login (images that it builds need it).
LOGIN_UMASK=$(umask)
umask 077
action=$1 name=$2
shift 2
W=$HOME/w/$name T=$HOME/targets/$name C=spicedb-$name BASE=$HOME/ruum-server
P=pg-$name D=$HOME/w/.$name.dev
PD=pgdata-$name PDIMAGE=ruum-buildbox-pgdata:$name
TD=/tmp/ruum-bb-$name
PIDFILE=$HOME/w/.$name.pid   # the process group of the running command
RUNFILE=$HOME/w/.$name.run   # the run ID of the last run (runid.sh), kept after its end
CLAIM=$HOME/w/.$name.claim   # "<token> <time>" of a call that prepares a run
# The output and the exit status of the last KEEP_RUNS runs, in files named after the run ID: a
# client that connects again after the next run began still finds its own.
RUNS=$HOME/w/.$name.runs
KEEP_RUNS=10
SYNCLOCK=$HOME/w/.$name.sync # held while files are copied and while a run is prepared
SYNC=$D/bin/sync
SWEEP=$D/bin/sweep.sh
SUPERVISE=$D/bin/supervise.py
STARTED=$HOME/w/.$name.token # the token of the call that started the last run
CLAIM_SECONDS=900
mkdir -p "$HOME/w"
# shellcheck disable=SC1091
source "$HOME/.cargo/env"
export PATH="$HOME/.local/bin:$PATH"

# busy: whether anything of the last run of this name still runs: its command, or a process that
# the command left. An older run.sh writes no run ID: then the PID file decides.
busy() {
  local pid="" run=""
  { read -r run <"$RUNFILE"; } 2>/dev/null || true
  { read -r pid <"$PIDFILE"; } 2>/dev/null || true
  if [[ $run =~ $RUN_ID_RE ]] && { [[ -z $pid ]] || pid_file_of_run "$PIDFILE" "$RUNFILE"; }; then run_live "$run"
  else [[ $pid =~ ^[1-9][0-9]*$ ]] && kill -0 -- "-$pid" 2>/dev/null; fi
}
# kill_running: ends the last run. Exit 1 when a process of it does not end (one that waits in the
# kernel for a disk ignores SIGKILL too): then the leader stays, and with it the name and the files.
kill_running() {
  if busy; then
    local pid="" run=""
    { read -r run <"$RUNFILE"; } 2>/dev/null || true
    { read -r pid <"$PIDFILE"; } 2>/dev/null || IFS=. read -r _ _ pid _ <<<"$run"
    # TERM to the group, the leader too: it stays, and writes the status. KILL never to a leader
    # that is there: it ends by itself when nothing is below it, and without it nobody would know
    # the processes that hide from the group. Only builtins decide that: a fork can fail.
    signal_run() {
      local pids
      pids=$(run_tree "$pid") || true
      [[ ! $run =~ $RUN_ID_RE ]] || pids+=" $(run_pids "$run")"
      [[ $1 == KILL && $run == *."$pid".* && -e /proc/$pid ]] || kill "-$1" -- "-$pid" 2>/dev/null || true
      # shellcheck disable=SC2086
      [[ -z ${pids// /} ]] || kill "-$1" $pids 2>/dev/null || true
    }
    signal_run TERM
    # What ignores SIGTERM gets SIGKILL after 10 s, again and again: it may start new processes.
    for _ in $(seq 1 50); do busy || break; sleep 0.2; done
    for _ in $(seq 1 100); do busy || break; signal_run KILL; sleep 0.2; done
    if busy; then echo "$name: a process does not end, not even with SIGKILL: $(run_tree "$pid" | tr '\n' ' ')($pid leads the run). The name stays taken" >&2; return 1; fi
  fi
  rm -f "$PIDFILE"
}
# claimed_by_other TOKEN: whether another call holds a claim that is not too old.
claimed_by_other() {
  local token at
  { read -r token at <"$CLAIM"; } 2>/dev/null || return 1
  [[ $token != "$1" && $at =~ ^[0-9]+$ ]] && (( $(date +%s) - at < CLAIM_SECONDS ))
}
# copying: whether another call copies files or prepares the run now, however old its claim is.
copying() { ! flock -n "$SYNCLOCK" true; }
# take_name TOKEN new|own: takes the name for a call, or renews its claim, or exits 75. All of it is
# under the name's lock. Only `new` makes a claim where there is none: a claim that is gone means
# that the caller has given up (`release`) or that another call has the name.
take_name() {
  local held=""
  exec 9>"$HOME/w/.$name.lock"
  flock 9
  if busy; then echo "$name is busy: its command, or a process that it left, still runs (run.sh $name --attach follows it, --kill ends it)" >&2; exit 75; fi
  if [[ $2 == own ]]; then
    { read -r held _ <"$CLAIM"; } 2>/dev/null || true
    [[ $held == "$1" ]] || { echo "$name: the call that wanted this run is gone; nothing started" >&2; exit 75; }
  elif claimed_by_other "$1" || copying; then
    echo "$name is busy: another run.sh call prepares it" >&2; exit 75
  fi
  echo "$1 $(date +%s)" >"$CLAIM"
}

case $action in
  claim) # stdin: the sweep script of the calling checkout
    take_name "$1" new
    exec 9>&-
    mkdir -p "$D/bin"
    # Replaced, never written in place: a sweep of the last run may still read the old file.
    cat >"$SWEEP.new" && mv "$SWEEP.new" "$SWEEP"
    # What changes the worktree goes through this: only for the call that holds the claim, and
    # with the sync lock until it ends. The claim is read under the lock that claim() takes, so
    # no other call can take the name in between.
    cat >"$SYNC.new" <<'WRAPPER'
#!/usr/bin/env bash
# sync <name> <token> <command...>: see scripts/buildbox/run.sh
name=$1 token=$2 held=""
shift 2
exec 9>"$HOME/w/.$name.lock" 6>"$HOME/w/.$name.sync"
flock 9
{ read -r held _ <"$HOME/w/.$name.claim"; } 2>/dev/null
[[ $held == "$token" ]] || { echo "$name: another call has the name; nothing copied" >&2; exit 75; }
flock -n 6 || { echo "$name: another copy runs; nothing copied" >&2; exit 75; }
exec 9>&-
exec "$@"
WRAPPER
    chmod +x "$SYNC.new" && mv "$SYNC.new" "$SYNC"
    ;;
  release) # under the lock: either `start` sees that the claim is gone, or `kill` sees its token
    exec 9>"$HOME/w/.$name.lock"
    flock 9
    held=""
    { read -r held _ <"$CLAIM"; } 2>/dev/null || true
    if [[ $held == "$1" ]]; then rm -f "$CLAIM"; fi # only its own, however old another one is
    ;;
  prune) # <token>, stdin: the NUL-separated list of files that the worktree has
    umask "$LOGIN_UMASK" # before the exec, which reads it again
    # A call that slept past its claim (a laptop does) must not touch the files of a newer run.
    [[ ${BUILDBOX_SYNC:-} == "$1" ]] || BUILDBOX_SYNC=$1 exec "$SYNC" "$name" "$1" bash -c "$BASH_EXECUTION_STRING" buildbox "$action" "$name" "$1"
    mkdir -p "$W"
    cd "$W"
    declare -A keep=()
    while IFS= read -r -d '' f; do keep["./$f"]=1; done
    while IFS= read -r -d '' f; do
      [[ -n ${keep[$f]:-} ]] || rm -f -- "$f"
    done < <(find . \( -name node_modules -o -name target \) -prune -o \( -type f -o -type l \) -print0)
    find . -mindepth 1 \( -name node_modules -o -name target \) -prune -o -type d -empty -print0 | xargs -0r rmdir -p --ignore-fail-on-non-empty 2>/dev/null || true
    ;;
  start) # <token> <reset or keep> <command...>: prints the run ID on stdout, all else on stderr
    token=$1 reset=$2
    shift 2
    exec 7>&1 1>&2
    take_name "$token" own
    # Held until the command runs: however long this takes, no other call gets the name meanwhile.
    exec 6>"$SYNCLOCK"
    flock -n 6 || { echo "$name: a copy still runs; nothing started" >&2; exit 75; }
    exec 9>&-
    # setup.sh --fresh-platform-db holds this alone while it resets the shared stack.
    exec 5>"$HOME/w/.maintenance.lock"
    flock -s -n 5 || { echo "$name: setup.sh resets the shared stack now; nothing started" >&2; exit 75; }
    [[ -d $W ]] || { echo "no $W" >&2; exit 2; }
    bash "$SWEEP" || true
    if [[ $reset != keep ]]; then
      docker rm -f -v "$C" "$P" "$PD" >/dev/null 2>&1 || true
      # Read back: an old database that stays would be used again without a word.
      for c in "$C" "$P" "$PD"; do
        old=$(docker ps -aq --filter "name=^/$c\$")
        [[ -z $old ]] || { echo "--reset-db could not remove $c; nothing started" >&2; exit 2; }
      done
    fi
    eval "$("$BASE/scripts/dev.sh" env)"
    image=$(awk '/image: authzed\/spicedb:/ {print $2; exit}' "$W/deploy/dev/docker-compose.yml" 2>/dev/null || true)
    [[ -n $image ]] || image=$(awk '/image: authzed\/spicedb:/ {print $2; exit}' "$BASE/deploy/dev/docker-compose.yml")
    state=$(docker inspect -f '{{.State.Running}} {{.Config.Image}}' "$C" 2>/dev/null || true)
    if [[ $state == "false $image" ]]; then
      docker start "$C" >/dev/null
    elif [[ $state != "true $image" ]]; then
      [[ -z $state ]] || docker rm -f -v "$C" >/dev/null
      docker run -d --name "$C" --label ruum.buildbox=agent --label "ruum.buildbox.name=$name" \
        --restart unless-stopped --memory 512m -p 127.0.0.1::50051 -p 127.0.0.1::8443 \
        -e "SPICEDB_GRPC_PRESHARED_KEY=$SPICEDB_PRESHARED_KEY" -e SPICEDB_DATASTORE_ENGINE=memory \
        "$image" serve --http-enabled >/dev/null
    fi
    for _ in $(seq 1 120); do
      docker exec "$C" grpc_health_probe -addr=localhost:50051 >/dev/null 2>&1 && break
      sleep 0.5
    done
    docker exec "$C" grpc_health_probe -addr=localhost:50051 >/dev/null 2>&1 || { echo "$C is not healthy" >&2; docker logs --tail 20 "$C" >&2; exit 2; }
    grpc=$(docker port "$C" 50051/tcp | head -1 | awk -F: '{print $NF}')
    http=$(docker port "$C" 8443/tcp | head -1 | awk -F: '{print $NF}')
    export SPICEDB_ENDPOINT=http://127.0.0.1:$grpc RUUM_SPICEDB_ENDPOINT=http://127.0.0.1:$grpc
    export RUUM_SPICEDB_HTTP_URL=http://127.0.0.1:$http RUUM_SPICEDB_PRESHARED_KEY=$SPICEDB_PRESHARED_KEY
    # A Postgres of its own (the stack's image, data on a volume, no fsync): #[sqlx::test] names a
    # test database after the test, so two agents that run the same test in one Postgres clash.
    pgimage=ruum-dev/postgres:17-postgis-pgvector
    secret() { sed -n "s/^$1=//p" "$BASE/deploy/dev/.env" | tail -1; }
    ruum_pw=$(secret RUUM_DB_PASSWORD)
    state=$(docker inspect -f '{{.State.Running}}' "$P" 2>/dev/null || true)
    if [[ $state == false ]]; then
      docker start "$P" >/dev/null
    elif [[ -z $state ]]; then
      docker run -d --name "$P" --label ruum.buildbox=agent --label "ruum.buildbox.name=$name" \
        --restart unless-stopped --memory 2g --shm-size 256m -p 127.0.0.1::5432 \
        -v /var/lib/postgresql/data \
        -e POSTGRES_USER=postgres -e "POSTGRES_PASSWORD=$(secret POSTGRES_PASSWORD)" -e "RUUM_DB_PASSWORD=$ruum_pw" \
        -e "ZITADEL_DB_PASSWORD=$(secret ZITADEL_DB_PASSWORD)" -e "SPICEDB_DB_PASSWORD=$(secret SPICEDB_DB_PASSWORD)" \
        "$pgimage" postgres -c max_connections=300 -c shared_buffers=256MB -c work_mem=8MB \
        -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
    fi
    for _ in $(seq 1 240); do
      docker exec "$P" pg_isready -q -h 127.0.0.1 -U postgres -d ruum 2>/dev/null && break
      sleep 0.5
    done
    docker exec "$P" pg_isready -q -h 127.0.0.1 -U postgres -d ruum || { echo "$P is not ready" >&2; docker logs --tail 20 "$P" >&2; exit 2; }
    # The gateway's database role, as in CI (backlog M-239): ruum may act as it.
    docker exec -i "$P" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d ruum >/dev/null <<'SQL'
do $$ begin if not exists (select 1 from pg_roles where rolname = 'ruum_gateway') then create role ruum_gateway nologin; end if; end $$;
do $$ begin if not pg_has_role('ruum', 'ruum_gateway', 'member') then grant ruum_gateway to ruum; end if; end $$;
SQL
    export RUUM_REQUIRE_GATEWAY_ROLE=1
    pg=$(docker port "$P" 5432/tcp | head -1 | awk -F: '{print $NF}')
    # A data cluster of its own, built from the tree's deploy/dev/postgres-data, so a branch that
    # changes the cluster set-up tests that set-up, and agents never share databases or roles.
    # The image carries the hash of the folder; a new hash builds it again (docker's layer cache
    # keeps the slow apt layer) and replaces the container and its volume. Superuser login only
    # on the local socket (docker exec), as in the stack.
    pgd=none
    if [[ -f $W/deploy/dev/postgres-data/Dockerfile ]]; then
      hash=$(tar -C "$W/deploy/dev/postgres-data" --sort=name --mtime=@0 --owner=0 --group=0 \
        --numeric-owner -cf - . | sha256sum | cut -c1-16)
      label=ruum.buildbox.pgdata-hash
      old=$(docker image inspect -f "{{.Id}} {{index .Config.Labels \"$label\"}}" "$PDIMAGE" 2>/dev/null || true)
      if [[ ${old#* } != "$hash" ]]; then
        echo "building $PDIMAGE from deploy/dev/postgres-data ($hash)" >&2
        docker build -q -t "$PDIMAGE" --label "$label=$hash" --label ruum.buildbox=agent \
          --label "ruum.buildbox.name=$name" "$W/deploy/dev/postgres-data" >/dev/null
        if [[ -n $old ]]; then
          docker rm -f -v "$PD" >/dev/null 2>&1 || true
          docker rmi "${old%% *}" >/dev/null 2>&1 || true
        fi
      fi
      dbhost_pw=$(secret RUUM_DBHOST_PASSWORD) data_pw=$(secret POSTGRES_DATA_PASSWORD)
      [[ -n $dbhost_pw && -n $data_pw ]] || { echo "RUUM_DBHOST_PASSWORD or POSTGRES_DATA_PASSWORD is empty in $BASE/deploy/dev/.env" >&2; exit 2; }
      state=$(docker inspect -f "{{.State.Running}} {{index .Config.Labels \"$label\"}}" "$PD" 2>/dev/null || true)
      if [[ $state == "false $hash" ]]; then
        docker start "$PD" >/dev/null
      elif [[ $state != "true $hash" ]]; then
        [[ -z $state ]] || docker rm -f -v "$PD" >/dev/null
        docker run -d --name "$PD" --label ruum.buildbox=agent --label "ruum.buildbox.name=$name" \
          --label "$label=$hash" --restart unless-stopped --memory 768m --shm-size 256m \
          -p 127.0.0.1::5432 -v /var/lib/postgresql/data \
          -e POSTGRES_USER=postgres -e "POSTGRES_PASSWORD=$data_pw" \
          -e "RUUM_DBHOST_PASSWORD=$dbhost_pw" "$PDIMAGE" >/dev/null
      fi
      # Ready means: the init scripts are done and the server listens on TCP (during initdb the
      # image's entrypoint runs a server on the socket only).
      for _ in $(seq 1 240); do
        docker exec "$PD" pg_isready -q -h 127.0.0.1 -U postgres -d postgres 2>/dev/null && break
        sleep 0.5
      done
      docker exec "$PD" pg_isready -q -h 127.0.0.1 -U postgres -d postgres || { echo "$PD is not ready" >&2; docker logs --tail 20 "$PD" >&2; exit 2; }
      pgd=$(docker port "$PD" 5432/tcp | head -1 | awk -F: '{print $NF}')
      export RUUM_DBHOST_URL=postgres://ruum_dbhost:$dbhost_pw@127.0.0.1:$pgd/postgres
      export DBHOST_CHECK_CONTAINER=$PD RUUM_DBENGINE_REQUIRE_POSTGRES=1
      export BUILDBOX_RUUM_DBHOST_URL=$RUUM_DBHOST_URL
    fi
    export DATABASE_URL=postgres://ruum:$ruum_pw@127.0.0.1:$pg/ruum
    export TEST_DATABASE_URL=postgres://ruum:$ruum_pw@127.0.0.1:$pg/ruum_test
    export CARGO_TARGET_DIR=$T CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-6} BUILDBOX_NAME=$name
    # The agent's dev root: the e2e scripts read `dev.sh env` from it, so they get the agent's
    # Postgres and SpiceDB (the BUILDBOX_* settings), and the rest of the shared stack.
    export BUILDBOX_DATABASE_URL=$DATABASE_URL BUILDBOX_TEST_DATABASE_URL=$TEST_DATABASE_URL
    export BUILDBOX_SPICEDB_ENDPOINT=$SPICEDB_ENDPOINT BUILDBOX_SPICEDB_HTTP_URL=$RUUM_SPICEDB_HTTP_URL
    mkdir -p "$D/scripts" "$D/deploy/dev"
    ln -sfn "$BASE/deploy/dev/.env" "$D/deploy/dev/.env"
    cat >"$D/scripts/dev.sh" <<'WRAPPER'
#!/usr/bin/env bash
# scripts/dev.sh of the build server's stack, but `env` prints this agent's Postgres, SpiceDB and
# data cluster (made by scripts/buildbox/run.sh, which sets the BUILDBOX_* settings).
set -euo pipefail
base=$HOME/ruum-server/scripts/dev.sh
[[ ${1:-} == env ]] || exec "$base" "$@"
"$base" env
for v in DATABASE_URL TEST_DATABASE_URL; do
  b=BUILDBOX_$v
  printf 'export %s=%q\n' "$v" "${!b:?run this through scripts/buildbox/run.sh}"
done
printf 'export %s=%q\n' SPICEDB_ENDPOINT "$BUILDBOX_SPICEDB_ENDPOINT" \
  RUUM_SPICEDB_ENDPOINT "$BUILDBOX_SPICEDB_ENDPOINT" RUUM_SPICEDB_HTTP_URL "$BUILDBOX_SPICEDB_HTTP_URL"
if [[ -n ${BUILDBOX_RUUM_DBHOST_URL:-} ]]; then
  printf 'export %s=%q\n' RUUM_DBHOST_URL "$BUILDBOX_RUUM_DBHOST_URL"
fi
WRAPPER
    chmod +x "$D/scripts/dev.sh"
    export RUUM_DEV_ROOT=$D RUUM_DEV_SH=$D/scripts/dev.sh
    # Free ports for the e2e scripts; a setting given with `env` wins.
    read -r p1 p2 p3 p4 p5 p6 < <(python3 -c '
import socket
s = [socket.socket() for _ in range(6)]
for x in s: x.bind(("127.0.0.1", 0))
print(*[x.getsockname()[1] for x in s])')
    export RUUM_E2E_PORT=${RUUM_E2E_PORT:-$p1} RUUM_E2E_DAV_PORT=${RUUM_E2E_DAV_PORT:-$p2}
    export RUUM_E2E_BROWSER_PORT=${RUUM_E2E_BROWSER_PORT:-$p3} RUUM_E2E_BROWSER_DAV_PORT=${RUUM_E2E_BROWSER_DAV_PORT:-$p4}
    export RUUM_E2E_WEB_PORT=${RUUM_E2E_WEB_PORT:-$p5} RUUM_E2E_MOCK_PORT=${RUUM_E2E_MOCK_PORT:-$p6}
    (umask "$LOGIN_UMASK" && mkdir -p "$T")
    cd "$W"
    echo "postgres $P on :$pg; data cluster $( [[ $pgd == none ]] && echo "the stack's (no deploy/dev/postgres-data)" || echo "$PD on :$pgd" ); spicedb $C on grpc :$grpc http :$http; target $T; e2e ports: smoke $RUUM_E2E_PORT $RUUM_E2E_DAV_PORT, browser $RUUM_E2E_BROWSER_PORT $RUUM_E2E_BROWSER_DAV_PORT web $RUUM_E2E_WEB_PORT mock $RUUM_E2E_MOCK_PORT" >&2
    mkdir -p -m 700 "$TD"
    [[ -O $TD && ! -L $TD ]] || { echo "$TD is not ours" >&2; exit 2; }
    export TMPDIR=$TD
    # The docker of the command: it labels what the command makes with the run's ID.
    cat >"$D/bin/docker.new" <<'WRAPPER'
#!/usr/bin/env bash
# docker, but what a run of scripts/buildbox/run.sh makes carries the run's ID (sweep.sh).
if [[ -n ${BUILDBOX_RUN:-} ]]; then
  label=(--label "ruum.buildbox.run=$BUILDBOX_RUN")
  case "${1:-} ${2:-}" in
    "run "* | "create "*) sub=$1; shift; exec /usr/bin/docker "$sub" "${label[@]}" "$@" ;;
    "container run" | "container create" | "network create" | "volume create")
      sub=("$1" "$2"); shift 2; exec /usr/bin/docker "${sub[@]}" "${label[@]}" "$@" ;;
  esac
fi
exec /usr/bin/docker "$@"
WRAPPER
    chmod +x "$D/bin/docker.new" && mv "$D/bin/docker.new" "$D/bin/docker"
    export PATH="$D/bin:$PATH"
    # From here the command starts. See `release` and `kill` for a caller that gives up now.
    take_name "$token" own
    rm -f "$RUNFILE" "$PIDFILE"
    echo "$token" >"$STARTED"
    exec 9>&-
    # Also tightened when an older run.sh made it.
    mkdir -p "$RUNS"
    chmod 700 "$RUNS"
    ls -t "$RUNS" | grep '\.out$' | tail -n "+$KEEP_RUNS" | while read -r old; do rm -f "$RUNS/${old%.out}".{out,err,status,status.new,left}; done || true
    # A session of its own that no connection holds: a signal reaches the whole process group, and
    # a dropped connection reaches nothing. The leader (supervise.py) is the parent of the command.
    printf '%s\n' "$SUPERVISE_PY" >"$SUPERVISE.new" && mv "$SUPERVISE.new" "$SUPERVISE"
    rm -f "$D/start.log"
    export BUILDBOX_RUNID_LIB=$RUNID_LIB
    export BUILDBOX_WORKTREE=$W
    setsid bash -c '
      eval "$BUILDBOX_RUNID_LIB"
      unset BUILDBOX_RUNID_LIB
      name=$1 login_umask=$2 supervise=$3 pidfile=$4 runfile=$5 runs=$6 sweep=$7
      shift 7
      read -r _ _ started <<<"$(proc_stat $$)"
      run="$name.$(boot_id).$$.$started" # exec keeps the PID and the start time
      : >"$runs/$run.out" && : >"$runs/$run.err" || exit
      umask "$login_umask"
      exec python3 -I "$supervise" "$run" "$pidfile" "$runfile" "$runs" "$sweep" "$@" >"$runs/$run.out" 2>"$runs/$run.err"
    ' buildbox-run "$name" "$LOGIN_UMASK" "$SUPERVISE" "$PIDFILE" "$RUNFILE" "$RUNS" "$SWEEP" "$@" >"$D/start.log" 2>&1 </dev/null 5>&- 6>&- 7>&- 9>&- &
    for _ in $(seq 1 100); do [[ ! -s $RUNFILE ]] || break; sleep 0.1; done
    [[ -s $RUNFILE ]] || { echo "the command did not start" >&2; tail -n 5 "$D/start.log" >&2; exit 2; }
    rm -f "$CLAIM"
    cat "$RUNFILE" >&7
    ;;
  follow) # <run ID> <bytes of stdout> <bytes of stderr>: the rest of the output until the run ends
    [[ $1 =~ $RUN_ID_RE && -f $RUNS/$1.out && -f $RUNS/$1.err ]] || exit 76
    # The watcher ends when the leader has ended, or when only processes that the command left
    # still run. The status is written by then, and tail reads once more after that.
    going() { [[ ! -e $RUNS/$1.left ]] && leader_live "$1"; }
    pid=
    if going "$1"; then
      while going "$1"; do sleep 0.5; done >/dev/null 2>&1 &
      pid=$!
    fi
    tail -c "+$(($2 + 1))" ${pid:+-f -s 0.5 --pid="$pid"} "$RUNS/$1.out" &
    one=$!
    tail -c "+$(($3 + 1))" ${pid:+-f -s 0.5 --pid="$pid"} "$RUNS/$1.err" >&2 &
    two=$! failed=0
    # A tail that failed did not show everything: the caller asks again from where it stands.
    # The other one is ended then: it could go on for hours.
    wait -n "$one" "$two" || { failed=1; kill "$one" "$two" 2>/dev/null || true; }
    wait "$one" || failed=1
    wait "$two" || failed=1
    [[ -z $pid ]] || kill "$pid" 2>/dev/null || true
    exit "$failed"
    ;;
  result) # <run ID>: "running", "ended <status>", or "lost" (killed, or the server restarted)
    [[ $1 =~ $RUN_ID_RE ]] || exit 2
    if [[ -s $RUNS/$1.status ]]; then echo "ended $(cat "$RUNS/$1.status")"
    elif run_live "$1"; then echo running
    else echo lost; fi
    ;;
  last) cat "$RUNFILE" 2>/dev/null || true ;;
  fetch)
    # The real path decides: a symlink of the worktree can point anywhere, at the stack's .env too.
    root=$(realpath -e -- "$W" 2>/dev/null) && file=$(realpath -e -- "$W/$1" 2>/dev/null) || file=
    [[ $1 != /* && "/$1/" != */../* && -n $file && $file == "$root"/* && -f $file ]] || { echo "no file $1 in $W" >&2; exit 2; }
    cat -- "$file"
    ;;
  kill) # <run ID or token>: only that run, never a newer one of the same name
    if [[ $(cat "$STARTED" 2>/dev/null) == "$1" ]]; then
      # The caller gave up while its command was about to start: wait for it, then stop it.
      for _ in $(seq 1 120); do [[ ! -s $RUNFILE ]] || break; sleep 0.1; done
      kill_running
    elif [[ $(cat "$RUNFILE" 2>/dev/null) == "$1" ]]; then
      kill_running
    fi
    ;;
  end)
    if busy; then
      kill_running || exit 75
      # The leader's own sweep is below it, so the KILL above can have ended that too.
      [[ ! -f $SWEEP ]] || bash "$SWEEP" || true
      echo "$name: ended what still ran"
    else echo "$name: nothing runs"; fi
    ;;
  stop)
    # Without its claim a call that prepares a run gives up at its next check; wait until it has,
    # and until a copy has ended, so that nothing starts or is written under the delete.
    rm -f "$CLAIM"
    exec 6>"$SYNCLOCK"
    flock -w 180 6 || { echo "$name: another call still copies or prepares; try --stop again" >&2; exit 75; }
    kill_running || { echo "$name: nothing deleted; try --stop again" >&2; exit 75; }
    docker rm -f -v "$C" "$P" "$PD" >/dev/null 2>&1 || true
    docker rmi "$PDIMAGE" >/dev/null 2>&1 || true
    [[ ! -f $SWEEP ]] || bash "$SWEEP" || true
    # The copies of mutation checks (B-7), but not the target of another name, such as <name>-mut.
    for t in "$T"-mut* "$T.work"; do
      n=${t##*/}
      [[ ! -e $t || (-e $HOME/w/${n%.work} && $n != "$name.work") ]] || rm -rf "$t"
    done
    # A container that ran as root can have left files that only root removes.
    if [[ -d $TD && ! -L $TD ]] && ! rm -rf "$TD" 2>/dev/null; then
      docker run --rm --network none -v "$TD:/t" --entrypoint find ruum-dev/postgres:17-postgis-pgvector /t -mindepth 1 -delete >/dev/null 2>&1 || true
      rm -rf "$TD" || true
    fi
    rm -rf "$T" "$W" "$D" "$RUNS" "$RUNFILE" "$STARTED" "$CLAIM"
    echo "removed $C, $P, $PD (and image $PDIMAGE), $T, $W, $D and $TD"
    ;;
  *) echo "unknown action $action" >&2; exit 2 ;;
esac
EOF

RUNID_LIB="$(cat "$HERE/runid.sh")"

# remote <action> <name> [args...]: run the server part over ssh; extra ssh options come first in SSH_EXTRA.
remote() {
  local cmd arg
  cmd="bash -c $(printf %q "$REMOTE") buildbox"
  for arg in "$@"; do cmd+=" $(printf %q "$arg")"; done
  "${SSH[@]}" ${SSH_EXTRA[@]+"${SSH_EXTRA[@]}"} "$DEST" "$cmd"
}

[[ $# -ge 2 ]] || usage
NAME="$1"
shift
[[ "$NAME" =~ ^[a-z0-9][a-z0-9_-]{0,47}$ ]] || die "the name must match [a-z0-9][a-z0-9_-]* (it names a container and folders)"
[[ "$RECONNECT" =~ ^[0-9]+$ && "$PAUSE" =~ ^[0-9]+$ ]] || die "BUILDBOX_RECONNECT_SECONDS and BUILDBOX_RECONNECT_PAUSE must be numbers"
guards=""
for g in "${GUARDS[@]}"; do
  [[ -n "${!g:-}" ]] || continue
  [[ "${!g}" =~ ^[0-9]{1,9}(\.[0-9]+)?$ ]] || die "$g must be a number"
  guards+="export $g=${!g}"$'\n'
done
if [[ -n "${CARGO_BUILD_JOBS:-}" ]]; then
  [[ "$CARGO_BUILD_JOBS" =~ ^[1-9][0-9]*$ ]] || die "CARGO_BUILD_JOBS must be a positive integer"
  guards+="export CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS"$'\n'
fi
REMOTE="$RUNID_LIB"$'\n'"RUNID_LIB=$(printf %q "$RUNID_LIB")"$'\n'"SUPERVISE_PY=$(printf %q "$(cat "$HERE/supervise.py")")"$'\n'"$guards$REMOTE"
LOCAL="$(mktemp -d "${TMPDIR:-/tmp}/buildbox.XXXXXX")"
TOKEN="" RUN="" FOLLOW="" ATTACH=""
cleanup() {
  [[ -z "$TOKEN" ]] || { SSH_EXTRA=(-n); remote release "$NAME" "$TOKEN" >/dev/null 2>&1 || true; }
  rm -rf "$LOCAL"
}
trap cleanup EXIT
start=$SECONDS
# end_tree PID: ends a process and all below it: an ssh that stays would hold the caller's output open.
end_tree() {
  local p
  for p in $(pgrep -P "$1" || true); do end_tree "$p"; done
  kill "$1" 2>/dev/null || true
}
# A signal stops the command, also when it comes while the server still prepares: without its claim
# (cleanup) the server starts nothing any more. Under --attach it only detaches (backlog B-78).
on_signal() {
  if [[ -n "$ATTACH" ]]; then
    say "$NAME: detached; the command goes on (--attach, --status, --kill)"
    [[ -z "$FOLLOW" ]] || end_tree "$FOLLOW"
    exit 130
  fi
  say "$NAME: interrupted; stopping the command on the server"
  SSH_EXTRA=(-n)
  [[ -z "$TOKEN" ]] || remote release "$NAME" "$TOKEN" || true
  [[ -z "$RUN$TOKEN" ]] || remote kill "$NAME" "${RUN:-$TOKEN}" || true
  [[ -z "$FOLLOW" ]] || end_tree "$FOLLOW"
  exit 130
}

# follow_once: one connection that prints the rest of the output. What arrived is counted in
# $LOCAL/out and $LOCAL/err, so the next connection starts there. ssh writes its own messages to a
# file (-E), not among the command's. $LOCAL/rc: the status of ssh.
follow_once() {
  local o e
  o="$(wc -c <"$LOCAL/out")" e="$(wc -c <"$LOCAL/err")"
  SSH_EXTRA=(-n -E "$LOCAL/ssh")
  {
    {
      { local rc=0; remote follow "$NAME" "$RUN" $((o)) $((e)) 2>&3 3>&- 4>&- || rc=$?; echo "$rc" >"$LOCAL/rc"; } |
        tee -a "$LOCAL/out" >&4 || touch "$LOCAL/closed"
    } 3>&1 | tee -a "$LOCAL/err" >&2 || touch "$LOCAL/closed"
  } 4>&1
}

# follow: prints the output of $RUN until it ends, over as many connections as it takes, and exits
# with its status.
follow() {
  local rc down="" result
  : >"$LOCAL/out"; : >"$LOCAL/err"
  trap on_signal INT TERM
  while :; do
    # In the background and waited for, so that SIGTERM reaches the trap at once.
    follow_once &
    FOLLOW=$!
    wait "$FOLLOW" || true
    if [[ -e "$LOCAL/closed" ]]; then
      say "$NAME: nobody reads the output any more; the command goes on (--attach, --stop)"
      exit 141
    fi
    rc="$(cat "$LOCAL/rc" 2>/dev/null || echo 255)"
    [[ $rc != 76 ]] || die "$NAME: the server has no output of this run any more (--stop, or many runs since)"
    SSH_EXTRA=(-n -E "$LOCAL/ssh")
    if [[ $rc == 0 ]] && result="$(remote result "$NAME" "$RUN")"; then
      case "$result" in
        "ended "*)
          rc="${result#ended }"
          say "$NAME: exit $rc after $((SECONDS - start))s"
          exit "$rc"
          ;;
        lost)
          say "$NAME: the command ended without a status (it was killed, or the server restarted)"
          exit 137
          ;;
      esac
      down=""
    else
      down="${down:-$SECONDS}"
      if ((SECONDS - down >= RECONNECT)); then
        say "$NAME: no connection for ${RECONNECT}s ($(tail -n 1 "$LOCAL/ssh" 2>/dev/null)). The command goes on; see it with: run.sh $NAME --attach"
        exit 255
      fi
      say "$NAME: the connection dropped; the command goes on. Connecting again in ${PAUSE}s"
    fi
    sleep "$PAUSE"
  done
}
last_run() {
  SSH_EXTRA=(-n)
  RUN="$(remote last "$NAME")" || die "cannot reach the server"
  [[ -n "$RUN" ]] || die "$NAME has no run on the server"
}

SSH_EXTRA=(-n)
case "$1" in
  --stop) remote stop "$NAME"; exit 0 ;;
  --kill) remote end "$NAME"; exit 0 ;;
  --attach) ATTACH=1; last_run; follow ;;
  --status) last_run; echo "$NAME: $(remote result "$NAME" "$RUN") ($RUN)"; exit 0 ;;
  --fetch) [[ $# == 2 ]] || usage; remote fetch "$NAME" "$2"; exit 0 ;;
esac

SRC="$1"
shift
detach="" reset=keep
while [[ $# -gt 0 && "$1" != -- ]]; do
  case "$1" in
    --detach) detach=1 ;;
    --reset-db) reset=reset ;;
    *) usage ;;
  esac
  shift
done
[[ "${1:-}" == "--" ]] || usage
shift
[[ $# -ge 1 ]] || usage
SRC="$(git -C "$SRC" rev-parse --show-toplevel 2>/dev/null)" || die "$SRC is not a git worktree"

# The claim comes before the sync: a sync under a running command would change its files (B-64).
rc=0
token="$$-$RANDOM$RANDOM-$(date +%s)"
SSH_EXTRA=()
TOKEN="$token"
trap on_signal INT TERM
cat "$HERE/runid.sh" "$HERE/sweep.sh" | remote claim "$NAME" "$token" || rc=$?
[[ $rc == 0 ]] || { say "$NAME: nothing was copied or started"; exit "$rc"; }

LIST="$LOCAL/list"
git -C "$SRC" ls-files -z -co --exclude-standard | while IFS= read -r -d '' f; do
  case "$f" in
    target | target/* | target[.-]* | node_modules/* | */node_modules/*) continue ;;
    # A nested git repository (or a worktree inside the tree) is listed as `dir/`: not ours.
    */) continue ;;
  esac
  # `if`, not `&&`: a deleted file at the end of the list would be the exit status of the loop.
  if [[ -e "$SRC/$f" || -L "$SRC/$f" ]]; then printf '%s\0' "$f"; fi
done >"$LIST"

remote prune "$NAME" "$TOKEN" <"$LIST" || { rc=$?; die "$NAME: the server did not take the file list (exit $rc)"; }
# -a without -t (times) and without recursion (only the listed paths; a listed directory, such
# as an untracked nested repository, is not copied), with --checksum: see the header (B-62).
rsync -lpgoD --timeout=300 --checksum -0 --files-from="$LIST" -e "${SSH[*]}" \
  --rsync-path="w/.$NAME.dev/bin/sync $NAME $TOKEN rsync" "$SRC/" "$DEST:w/$NAME/" ||
  die "rsync failed"
say "$NAME: synced $(tr -cd '\0' <"$LIST" | wc -c | tr -d ' ') files from $SRC in $((SECONDS - start))s"

SSH_EXTRA=(-n)
RUN="$(remote start "$NAME" "$TOKEN" "$reset" "$@")" || { rc=$?; say "$NAME: the command did not start (exit $rc; after a dropped connection, see run.sh $NAME --status)"; exit "$rc"; }
TOKEN=""
if [[ -n "$detach" ]]; then
  say "$NAME: runs on the server ($RUN). Output and status: run.sh $NAME --attach; in short: --status"
  exit 0
fi
follow

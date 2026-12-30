# The build server

A Hetzner server (cax41: 16 ARM cores, 32 GB RAM, 320 GB disk, Ubuntu 24.04) where agents build
and test instead of the laptop. Each agent gets its own copy of its worktree, its own cargo
target, its own Postgres, its own data cluster and its own SpiceDB, so parallel agents do not
wait for or break one another. They share the rest of the dev stack (Garage, Zitadel, Mailpit and so
on of `scripts/dev.sh up`). The e2e scripts (`scripts/e2e_smoke.sh`, `scripts/e2e_browser.sh`)
also use the agent's own Postgres, data cluster and SpiceDB.

| File | What it does |
|---|---|
| `hcloud.py` | Creates, shows or deletes the server, its SSH key and its firewall (SSH only from one IP). |
| `cloud-init.yaml` | The first boot: Docker, build tools, Node.js 22, Rust for the user `ruum`. |
| `setup.sh` | Run once after a create, and again at any time: Node.js, base copy `~/ruum-server` from GitHub, dev stack, `sqlx-cli`, the pinned helm of `deploy/staging`, a sweep of leftovers, the PostgreSQL 17 client (`pg_dump` for the engine's export), Playwright's Chromium with its OS packages, status. |
| `run.sh` | Runs a command for one agent on the server. |
| `sweep.sh` | On the server: removes what ended test runs left in Docker ("Leftovers in Docker"). |
| `runid.sh` | The ID of a run and whether it is alive (used by the two above). |
| `supervise.py` | The leader of a run on the server: starts the command, writes its status, and lives until every process that the command started has ended. |
| `tests/run.sh` | The offline tests of these scripts (Linux; CI's job "staging"). |
| `check.sh` | The full check of a tree (run through `run.sh`): see "The full check". |

## Cost

The server costs money while it exists (cax41 in hel1: about EUR 0.08 per hour, so about EUR 58 for a full month).
Delete it when no run needs it:

```sh
python3 scripts/buildbox/hcloud.py delete
```

A new server needs `hcloud.py create --allow-ip <laptop IP>`, then the setup:

```sh
ssh -i ~/.config/ruum/buildbox_ed25519 ruum@<ip> 'bash -s' < scripts/buildbox/setup.sh
```

Set `BUILDBOX_HOST=<ip>` for `run.sh` when the IP is not the default of the script.

## Node.js and the browser

- Node.js comes from the official binaries (`nodejs.org/dist`), as one pinned version with its
  SHA-256, in `/opt/node`, with `node`, `npm`, `npx` and `corepack` linked into `/usr/local/bin`.
  The version is in `cloud-init.yaml` and in `setup.sh`; change both together. `setup.sh`
  installs it when it is missing or another version, so an older server gets it too.
- `setup.sh` runs `npm ci` in the base copy's `web/`, then `playwright install-deps chromium`
  (the OS packages, with sudo) and `playwright install chromium`. The browser goes to
  `~/.cache/ms-playwright`, which all agents share. The Playwright version is the one that
  `web/package-lock.json` pins. When it changes, an agent's `scripts/e2e_browser.sh` downloads the
  new browser itself; run `setup.sh` again when the OS packages change too.
- Each agent's `scripts/e2e_browser.sh` runs `npm ci` once in `~/w/<name>/web` (`run.sh` does
  not copy `node_modules/`, and keeps the one on the server).

## A fresh platform database

The shared stack's Postgres (volume `ruum_postgres`: the databases `ruum`, `zitadel` and
`spicedb`) can get a migration that `main` does not have, for example from an old branch. Then
everything that migrates the stack's `ruum` database fails at start ("migration N was
previously applied but has been modified"). `run.sh` does not use that database, but a command
that you run without its settings can. To start that database again:

```sh
ssh -i ~/.config/ruum/buildbox_ed25519 ruum@<ip> 'bash -s -- --fresh-platform-db' < scripts/buildbox/setup.sh
```

It refuses while an agent command runs. It stops the stack, keeps the old volume as a tar file
and the old Zitadel state and KEK in `~/backups/platform-db-<time>/`, and starts the stack with a
new volume, a new Zitadel instance and new OIDC apps. The agent Postgres containers and the data
cluster (`postgres-data`) and the agent data clusters (`pgdata-<name>`) do not change. Delete the backup when the new stack works.

## How agents use it

```sh
scripts/buildbox/run.sh <name> <worktree> [--detach] [--reset-db] -- <command...>
scripts/buildbox/run.sh <name> --attach          # the whole output of the last run, and its status
scripts/buildbox/run.sh <name> --status          # running, ended <status>, or lost
scripts/buildbox/run.sh <name> --kill            # ends what runs, keeps the databases and the build
scripts/buildbox/run.sh <name> --fetch <path>    # a file of ~/w/<name>, to stdout
scripts/buildbox/run.sh <name> --stop
```

- `<name>`: one per agent, for example the branch name (`[a-z0-9_-]`).
- `run.sh` copies the worktree with rsync to `~/w/<name>`: tracked and untracked files with
  their uncommitted changes, not ignored files, `target*/`, `node_modules/` or `.git`. Files
  that are gone in the worktree are deleted on the server. There is no git repository on the
  server side.
- The command runs in `~/w/<name>` with the settings of `scripts/dev.sh env`, and:
  - `CARGO_TARGET_DIR=~/targets/<name>`, `CARGO_INCREMENTAL=0`, and `CARGO_BUILD_JOBS=6` (override
    by setting `CARGO_BUILD_JOBS` before `run.sh` or with `env` in the command);
  - its own Postgres (container `pg-<name>`, the stack's image, no fsync) in `DATABASE_URL` and
    `TEST_DATABASE_URL`. `#[sqlx::test]` names each test database after its test and drops
    older ones at start, so two agents in one Postgres break each other's tests;
  - its own SpiceDB (container `spicedb-<name>`, memory datastore) in `SPICEDB_ENDPOINT`,
    `RUUM_SPICEDB_ENDPOINT` and `RUUM_SPICEDB_HTTP_URL`, so branches with different schemas
    do not clash;
  - its own data cluster (container `pgdata-<name>`, see below) in `RUUM_DBHOST_URL`, with
    `DBHOST_CHECK_CONTAINER=pgdata-<name>` (for `scripts/dbhost_check.sh`) and
    `RUUM_DBENGINE_REQUIRE_POSTGRES=1`, so the data cluster tests fail instead of skipping when
    the cluster does not answer;
  - its own dev root `~/w/.<name>.dev` in `RUUM_DEV_ROOT` (for `scripts/e2e_browser.sh`), and
    its `scripts/dev.sh` in `RUUM_DEV_SH` (for `scripts/e2e_smoke.sh`). It is a wrapper of the
    base copy's `scripts/dev.sh`: its `env` prints the stack's settings, then the agent's
    Postgres, SpiceDB and data cluster. Next to it is a link to the stack's `deploy/dev/.env`;
  - free ports for the e2e scripts: `RUUM_E2E_PORT` and `RUUM_E2E_DAV_PORT`
    (`e2e_smoke.sh`), `RUUM_E2E_BROWSER_PORT`, `RUUM_E2E_BROWSER_DAV_PORT`, `RUUM_E2E_WEB_PORT`
    and `RUUM_E2E_MOCK_PORT` (`e2e_browser.sh`). A value that you give with `env` wins.
  - `TMPDIR=/tmp/ruum-bb-<name>`, which `--stop` deletes;
  - `RUUM_REQUIRE_GATEWAY_ROLE=1`: the role `ruum_gateway` is in the agent's Postgres, as in CI.
- The output streams back, and `run.sh` exits with the status of the command. The command gets no
  stdin. Ctrl-C or SIGTERM stops a foreground command on the server too; under `--attach`, Ctrl-C
  or SIGTERM only detaches and leaves the command running (B-78).
- **Guards for memory and disk** (B-78, O-100). A run that a guard does not start, or stops, exits
  125 and says why. The setting `0` turns a guard off.

  | Setting | Default | What it does |
  |---|---|---|
  | `BUILDBOX_MIN_FREE_MB` | 10240 | The command waits for this much free memory. Each other start of the last minute needs the same again, and runs that waited start 5 s apart. |
  | `BUILDBOX_MEM_WAIT_SECONDS` | 3600 | The end of that wait. |
  | `BUILDBOX_MAX_OUTPUT_MB` | 256 | The output of one run (a full check writes under 1 MB). |
  | `BUILDBOX_MAX_TARGET_MB` | 102400 | The growth of its cargo targets (targets of 33 to 56 GB were measured). |
  | `BUILDBOX_MAX_DISK_MB` | 20480 | The growth of the rest of its worktree and of its `TMPDIR` (up to 1.5 GB was measured). |
  | `BUILDBOX_MAX_VOLUME_MB` | 20480 | The growth of its own Docker volumes: those of its databases, those that the run makes, and the unnamed ones that only its containers use. One that others were seen to use never counts. Measured before the command, and then by Docker every half a minute or so. |
  | `BUILDBOX_MIN_FREE_DISK_MB` | 10240 | With less free disk nothing starts, and only the run that grows most in that minute is stopped. |

  A light command (`df`, `cargo fmt`) need not wait for memory: `BUILDBOX_MIN_FREE_MB=0 run.sh ...`.
  The runs tell one another what they need in `~/w/.buildbox/`; runs of an older `run.sh` do not take part.
- **A dropped SSH connection does not stop the command** (B-70). It runs in a session of its own and
  writes to log files on the server. `run.sh` connects again and goes on where the output stopped,
  for up to 30 minutes (`BUILDBOX_RECONNECT_SECONDS`). After that it exits 255, and `--attach`
  gives the output and the status later. The server keeps the output of the last ten runs of a name
  (`~/w/.<name>.runs/`, readable only for the user `ruum`). For a long check that must also survive the end of your
  tool's call, use `--detach`, then `--status` and `--attach`.
- **One run at a time per name** (B-64). A second call for a name whose command still runs copies
  nothing and exits 75. Use a second name for side work, and stop it. A process that a command left in
  the background keeps the name too: `--kill` ends it, and keeps the databases and the build.
  The leader of the run (`supervise.py`) is a Linux child subreaper, so it finds each process that
  the command started, also one with a session of its own and an empty environment. Do not kill the
  leader with SIGKILL: then only the process group and `BUILDBOX_RUN` in the environment are left as signs.
- A tree that lacks migrations or schema relations of an earlier tree of the same name needs
  `--reset-db` (B-26).
- Files named `target`, `target.*` and `target-*` are not copied (B-30).
- Give extra settings with `env`:

```sh
scripts/buildbox/run.sh feat-x ../ruum-server-wt/feat-x -- cargo clippy --workspace --all-targets -- -D warnings
scripts/buildbox/run.sh feat-x ../ruum-server-wt/feat-x -- cargo test --workspace
scripts/buildbox/run.sh feat-x ../ruum-server-wt/feat-x -- env RUUM_SUITE_BACKEND=postgres cargo test -p ruum-testkit
scripts/buildbox/run.sh feat-x ../ruum-server-wt/feat-x -- scripts/e2e_smoke.sh
scripts/buildbox/run.sh feat-x ../ruum-server-wt/feat-x -- scripts/e2e_browser.sh
```

- `scripts/e2e_browser.sh` keeps its work folder (the HTML report, traces of failed tests and
  logs) in `/tmp/ruum-bb-<name>/ruum-e2e-browser.*` on the server, until `--stop`. Copy it to the laptop with
  `rsync -a -e 'ssh -i ~/.config/ruum/buildbox_ed25519' ruum@<ip>:/tmp/ruum-bb-<name>/ruum-e2e-browser.XXXXXX ./`.
- `run.sh` compares files by content (rsync `--checksum`) and gives each file it writes the time
  of the sync; it does not copy the laptop's file times. So cargo sees every changed file as
  newer than its last build on that key, also after a rebase or when one key checks the tips of
  several worktrees (backlog B-41, B-62). No touch is needed before cargo runs.
- Call `run.sh` bare, with your tool's own timeout: macOS has no GNU `timeout` (B-59).
- After `docker restart pgdata-<name>` (B-48) the data cluster has a new port: rerun in a new
  `run.sh` call (B-60).

## The full check

`scripts/buildbox/check.sh` is the full check of a tree: fmt, clippy, the workspace, the crates
with data cluster tests apart with 4 test threads, the test kit on memory and on Postgres, and
the e2e scripts. Integrators and cards run it instead of a copy of their own, one full check at
a time per agent:

```sh
scripts/buildbox/run.sh <name> <worktree> -- scripts/buildbox/check.sh > check.log 2>&1
echo "exit $?"
grep '=== RESULT [1-9]' check.log
```

At most three full checks run on the server at once (`FULL_CHECKS`, provisional: five ran out of
memory); one more prints `=== WAIT` and starts when a place is free (B-6).

`E2E=smoke|both|none`, `ONLY_E2E=1`, `ONLY_DATA=1` and `CARGO_BUILD_JOBS` are in its header.
`ruum-core` and `ruum-dbengine` run apart because at the default thread count their data
cluster tests OOM-kill the agent's data cluster (768 MB): "the database system is in recovery
mode", "expected to read 5 bytes" (B-29, B-35, B-63).

## The agent's data cluster

`run.sh` builds the image `ruum-buildbox-pgdata:<name>` from the tree's own
`deploy/dev/postgres-data` (its `Dockerfile`, entrypoint and `initdb/`), and starts the container
`pgdata-<name>` from it on a free port of 127.0.0.1, with the passwords of the stack's
`deploy/dev/.env`. So a branch that changes the data cluster set-up tests its own set-up, not
the one of `main`, and two agents never share databases or roles. There is no flag: every run
of a tree that has `deploy/dev/postgres-data` gets it. A tree without that folder (an old branch)
keeps the stack's shared data cluster, and the first line of the run says so.

- The image carries a hash of the folder (label `ruum.buildbox.pgdata-hash`). When the folder
  changes, the next run builds the image again and replaces the container with a new, empty
  cluster. Otherwise the run reuses the container and its databases.
- The superuser logs in only on the local socket, as in the stack:
  `docker exec pgdata-<name> psql -U postgres`.
- The settings are those of the tree's `Dockerfile` (with fsync), not the faster ones of
  `pg-<name>`: the cluster under test is the one the tree describes.

Why always, and not only on request (measured on the cax41, 2026-11-09):

| What | Cost |
|---|---|
| First run of a key (cached image layers: start and `initdb/`) | about 4 s |
| Later runs (container reused) | none measurable |
| Image build with no cache (the apt layer: PostGIS, pgvector) | 29 s, once per server and change of that layer |
| Disk: volume of a new cluster; image | about 60 MB; the image shares its layers with the other keys |
| Memory: idle cluster; limit | about 30 MB; 768 MB |

## Leftovers in Docker

On 2026-12-22 leftovers had filled the disk: 184 anonymous volumes (92 GB) and some 1500 images. What
was found: `docker rm -f` without `-v` keeps the anonymous volume of a Postgres or registry
container (the two grants tests of `deploy/staging/tests/run.sh`, the build channel test), and the
sandbox suite never removed the images that it pulled from its own registry. Both are fixed. A test
that is killed still leaves its containers, so:

- `run.sh` gives each container, network and volume that a command makes the label
  `ruum.buildbox.run=<run ID>`: with a `docker` in front of `PATH` for the command line, and in
  the Rust tests with `BUILDBOX_RUN` for what goes over the engine's API.
- `sweep.sh` removes what carries the ID of a run that is over. A run is alive while its leader is, and the leader ends
  after the last process of the run; the ID holds the leader's PID, its start time and the boot of the server. A run that is alive is
  never touched. `run.sh` sweeps at the start and end of each run and at `--stop`.
- `setup.sh` runs `sweep.sh --all`: also the images of test registries that are gone, and build
  cache unused for a week. What has no run ID (anonymous volumes, those images) goes only when it is
  older than every run that is alive. It lists test containers without a run label; look at them and remove
  them by hand.
- To look first: `ssh -i ~/.config/ruum/buildbox_ed25519 ruum@<ip> 'bash ~/ruum-server/scripts/buildbox/sweep.sh --dry-run --all'`.
- A container that must outlive its command needs a process of that command that lives too, or a
  start with `/usr/bin/docker` (then remove it yourself, with `-v`).

## Disk and cleanup

- A cargo target of the whole workspace takes several GB. Run `run.sh <name> --stop` when the
  agent's work is merged or dropped. It deletes `pg-<name>`, `pgdata-<name>` and
  `spicedb-<name>` with their data, the image `ruum-buildbox-pgdata:<name>`, `~/targets/<name>` (and `~/targets/<name>-mut*`), `~/w/<name>`, `~/w/.<name>.dev`, the logs and the TMPDIR of the key. Each agent Postgres may use up
  to 2 GB of RAM.
- Keep at least 50 GB free. Check with
  `ssh -i ~/.config/ruum/buildbox_ed25519 ruum@<ip> 'df -h /; du -sh ~/targets/*'`, or run
  `setup.sh` again: it prints the disk, the agent containers and the targets.
- The dev stack is shared. Do not run `scripts/dev.sh clean` or `down` on the server while
  agents run. The Postgres suites make their own databases and drop them.
- Deleting the server deletes everything on it. Nothing there is the only copy: the code lives
  in the laptop worktrees and on GitHub.

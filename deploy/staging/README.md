# Staging as code

Staging of Ruum on Hetzner (`fsn1`), as decided in decision 0007 (budget EUR 30-50 per month). The
design is `panel/staging-plan.md` with every blocker and must item of its two reviews fixed (table
at the end). Nothing in this folder creates a cloud resource unless you run it with
`RUUM_STAGING_APPLY=yes`.

## Shape

- 3 x cx23 (2 vCPU, 4 GB) Talos nodes, all control plane and worker; one lb11 load balancer
  (TCP 80/443 to NodePorts 30080/30443, proxy protocol); one private network 10.20.0.0/16; one
  firewall, attached when each server is created.
- CloudNativePG (primary and replica on local disks), WAL and daily base backups to Scaleway with
  the backup writer key; SpiceDB, Zitadel, Mailpit; Caddy as the edge (with the
  web UI); ruum-server.
- Zitadel sends email through Scaleway Transactional Email (see "Email"); ruum-server still sends
  to Mailpit inside the cluster.
- About EUR 38 per month (the priced plan of `up.sh`); EUR 45.6 with a fourth node, the last step
  within EUR 50. `up.sh` refuses a plan above EUR 50.

## Where things run

Everything runs on the person's Mac (decision of the person, 2026-11-11). The staging admin
credentials (kubeconfig, talosconfig, the OpenTofu state passphrase, the cluster secrets) live only
there, in `~/.config/ruum/`. The build server is for builds and tests only: its agent user is in
the `docker` group, which is root on that host, so no user separation there could protect them.

- The scripts run in the Mac's own bash (the macOS bash 3.2 is enough). They read
  `~/.config/ruum/secrets.env` one name at a time and never source it (`lib.sh`).
- Each step runs `steps.sh` in the **tools container** with Docker Desktop: `docker run --rm`,
  no capabilities, no new privileges, the person's user ID. The checkout is mounted read-only.
  The only writable mount is the work folder `~/.config/ruum/staging` (0700): kubeconfig,
  talosconfig, the deployer kubeconfig and the plans. The copies of the OpenTofu roots and their
  providers live in the container's `/tmp` and go with it.
- Secrets go to the container on its stdin as `NAME=value` lines: never on a command line (not in
  `ps`, not in `docker inspect`), never in a file, never printed. Each step gets only the names
  of its list.
- The Talos and Kubernetes APIs are reached through an SSH tunnel over the build server (next
  section). The build server relays encrypted bytes only; it holds no staging credential.

## Admin access

Decision of the person, 2026-11-11: the Mac's public address changes too often for a firewall
rule, so admin access goes through the build server, whose public IPv4 is fixed.

- **Firewall.** The Talos API (tcp 50000), the Kubernetes API (tcp 6443) and ICMP are open only
  to the build server's public IPv4 as one /32. `steps.sh admin_cidrs` reads it at plan time from
  the Hetzner API (server `ruum-buildbox`); it is not in the code. `check-plan.sh` accepts exactly
  that /32 and nothing wider, no IPv6.
- **Tunnel.** `lib.sh stg_tunnel_up` opens an SSH local forward from the Mac, as the build-server
  user `ruumtunnel`, around the steps that need the cluster (`up.sh --apply` before OpenTofu,
  `deploy.sh`, `status.sh`, `secrets-push.sh`, `tool.sh`), and closes it when the script ends.
  Ports on `127.0.0.1` of the Mac: `16443` to stg-1:6443, and `1500N` to stg-N:50000. The ssh
  options: only the key `~/.config/ruum/staging_tunnel_ed25519`, only the host key in
  `~/.config/ruum/staging_tunnel_known_hosts` (`StrictHostKeyChecking=yes`),
  `ExitOnForwardFailure=yes`, no command (`-N`), no agent, no X11, no tty, no user ssh config.
  The node targets come from the Hetzner API (`steps.sh tunnel-targets`).
- **TLS through the tunnel.** The kubeconfig has `server: https://127.0.0.1:16443` and
  `tls-server-name: kubernetes`; the talosconfig has the endpoints `127.0.0.1:1500N` and the
  nodes by their private address (the endpoint's apid relays to the node over the private
  network). Talos v1.14 puts `127.0.0.1` into both the apid and the kube-apiserver certificate
  by itself, so the machine config does not change. The tools container cannot reach the Mac's
  `127.0.0.1`, so `tunnel-relay.sh` listens on the same ports in the container and relays them to
  `host.docker.internal` (Docker Desktop): the same files work on the Mac and in the container.
- **The build-server user.** `ruumtunnel` has no password and the shell `/usr/sbin/nologin`.
  Its only key is in `/etc/ssh/authorized_keys/ruumtunnel` (root, 0644):
  `restrict,port-forwarding,permitopen="<node>:6443",permitopen="<node>:50000",...,command="/bin/false"`
  with the nodes' public IPv4 (the build server is not on the private network). sshd turns TCP
  forwarding off for every other user and allows ruumtunnel local forwards to those ports only
  (`Match User ruumtunnel`: `AllowTcpForwarding local`, `PermitOpen`, `X11Forwarding no`,
  `AllowAgentForwarding no`, `PermitTTY no`, `ForceCommand /bin/false`).
  `ops/buildbox-tunnel-user.sh` sets this up, checks `sshd -t` and the effective settings
  (`sshd -T`) before it reloads sshd, and is idempotent.
- **Setup, once, and again when the node addresses change** (a recreate):
  `deploy/staging/ops/tunnel-setup.sh`. It makes the tunnel key when it is missing (never
  printed), runs `ops/buildbox-tunnel-user.sh` on the build server as the admin user
  (`ssh -i ~/.config/ruum/buildbox_admin_ed25519 ruumadmin@<build server> 'sudo bash -s -- <key> <node IPs>'`),
  records the build server's host key that the script prints, and opens the tunnel once.
- **OpenTofu and Talos** (backlog O-21). The Talos resources of `tofu/cluster`
  (`talos_machine_configuration_apply`, `talos_machine_bootstrap`) reach the nodes through the
  tunnel: `endpoint = 127.0.0.1:1500N` (relayed into the tools container), `node` = the node's
  public IPv4, so the endpoint's apid relays to itself. The provider contacts a node only when it
  creates or changes such a resource; a plan never does. A resource that the plan does not create
  or change keeps the endpoint of the state (`steps.sh plan_cluster`: `tofu show -json` piped into
  `talos-access.sh state-endpoints`, which prints only the endpoints, into the variable
  `talos_endpoints`), so a plan without a Talos change shows no change; when the plan creates or
  changes one, the root is planned again with the tunnel endpoint for exactly those resources. A
  precondition allows only the node's own tunnel port or its own public address.
  `up.sh --apply` reads how the plan reaches the Talos API (`steps.sh talos-access`):
  - `none` or `tunnel` (a machine config change on running nodes): it opens the tunnel, then
    applies. `steps.sh apply` refuses a Talos change whose node port is not open.
  - `create` (a fresh create, a new node or a replaced server): the new public addresses are not
    in the `ruumtunnel` key line yet. Phase 1 is a targeted apply of the servers and what they need
    (`steps.sh apply servers`: the whole persistent root, then the cluster root with
    `-target=hcloud_server.node`, checked and priced together); then
    `ops/tunnel-setup.sh --before-bootstrap` puts the new addresses on the build server and waits
    up to 10 minutes for their Talos API (maintenance mode). Then the tunnel opens and the full
    plan is applied: the machine configs and the bootstrap through the tunnel.
  - `bootstrap` (servers exist, the bootstrap does not, for example after a create stopped
    half-way): as `create` without phase 1. `ops/tunnel-setup.sh --before-bootstrap` runs here
    too, because a create that stopped after phase 1 has not put the new addresses on the build
    server yet (the script is idempotent).
  - `setup` (the servers and the bootstrap exist, but the plan creates the machine config of a
    node, for example after adding a node stopped after phase 1): `ops/tunnel-setup.sh
    --before-bootstrap` runs before the tunnel opens, so the build server forwards to the new
    address. The tunnel still checks stg-1's Kubernetes API (Kimi review of run 13).
  After a bootstrap, `up.sh` waits up to 15 minutes until stg-1's Kubernetes API answers through
  the tunnel (`stg_tunnel_wait_kube`); until then the tunnel does not probe that forward
  (`STG_TUNNEL_NO_KUBE_CHECK`). The full apply refuses a plan that creates servers.

Plan JSON is scrubbed in a pipe (`plan-scrub.jq`: no variables, no prior state, no sensitive or
Talos values) before it is written, so no plan file holds the cluster secrets (code review F-5).
The binary plan files are encrypted by OpenTofu with the state passphrase. A plan without
`--apply` takes no state lock, so it writes nothing to the state bucket.

OpenTofu state: `ruum-staging-tfstate` at Scaleway (kept on destroy), encrypted by OpenTofu with
`TOFU_STATE_PASSPHRASE` before it leaves the Mac. Keep a copy of the passphrase in the password
manager: without it the state cannot be read, and only `destroy.sh --sweep` can remove staging.

## The tools image

`tools-image.sh` builds one local image, `ruum-staging-tools:<16 hex>`, the first time a step
needs it (about 2.5 minutes, about 760 MB):

- the base `TOOLS_BASE_IMAGE` of `versions.env` (Alpine, pinned by digest) with bash, coreutils,
  curl, jq, openssl and socat (`tunnel-relay.sh`);
- OpenTofu, talosctl, kubectl, helm, helmfile, cosign, hcloud and hcloud-upload-image, each
  downloaded by `setup.sh` at the version of `versions.env` and checked against its SHA-256 (the
  same pins as CI);
- the OpenTofu providers of both roots at the versions and hashes of their lock files, in a
  local mirror; `tofu init` in the container uses only that mirror.

The steps need several tools together in one process (for example `kubectl port-forward` and
curl, helmfile with helm and kubectl, OpenTofu with the Talos provider and jq), so it is one
image, not one image per tool. The tag is a hash of `tools-image.sh`, `setup.sh`,
`versions.env` and the two lock files: a version change builds a new image and removes the old
one, so the Mac keeps one. The build is `docker run` and `docker commit`, not `docker build`,
so it leaves no build cache. `tools-image.sh clean` removes it.

`deploy/staging/tool.sh` runs any command in that container with the work folder mounted and
`KUBECONFIG`/`TALOSCONFIG` set, for example `deploy/staging/tool.sh kubectl get pods -A`, with the
admin tunnel open while it runs (`--no-tunnel` skips it). The command gets no value from
`secrets.env`; only the separate container that reads the tunnel targets gets `HCLOUD_TOKEN`.

## Commands

| Command | What it does |
|---|---|
| `deploy/staging/up.sh [--out FILE]` | The priced plan: `tofu plan` of both roots, `check-plan.sh`, `price.sh`, and the platform preflight. Changes nothing, takes no state lock. |
| `RUUM_STAGING_APPLY=yes deploy/staging/bootstrap-state.sh` | Creates the state bucket once. |
| `RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply` | Generates the missing `STG_*` secrets (`secrets-init.sh`), uploads the Talos snapshot if missing, plans, checks, prices; for new servers applies them first; for new servers, a missing bootstrap or a new node's machine config runs `ops/tunnel-setup.sh --before-bootstrap` ("Admin access", O-21); opens the admin tunnel, applies the exact plan (the Talos resources through the tunnel), checks that every node has empty user data, writes the talosconfig, waits for the Kubernetes API after a bootstrap, writes the kubeconfig, installs the platform, and configures Zitadel. |
| `... up.sh --apply --restore-from <generation>` | The same, with Postgres restored from an older backup path (disaster-recovery test). |
| `RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply --infra-only` | Only the plan, the checks, the apply, the talosconfig and the kubeconfig. |
| `deploy/staging/ops/tunnel-setup.sh [--before-bootstrap]` | The admin tunnel: the key (only if missing), the `ruumtunnel` user on the build server, the host key, a test ("Admin access"). `--before-bootstrap` (up.sh runs it in a fresh create, before a missing bootstrap and before a new node's machine config): the test waits for the Talos API of new nodes and skips stg-1's Kubernetes API. |
| `deploy/staging/release.sh <branch> [<sha>]` | The whole release of one commit of a work branch, from a checkout of that commit ("Releasing a commit", card REL-1): the commit checks, the push, ci and the image builds of the branch, the fast-forward of main, ci and images of main (a dispatch of `images.yml` when no run comes), the platform step, the deploy and the staging checks. It stops at the first failure. |
| `deploy/staging/deploy.sh <sha>` | Deploys a green commit of main by digest: checks it on the Mac (`gh`), then writes a release request that the deploy controller checks again by itself (`cosign`, GitHub) and runs ("The deploy controller"); `--rollback` to go back to the previous release on purpose, `--rollback-older` stops with the admin path to go back further ("Going back past the previous release"); one deploy at a time (Lease `ruum/ruum-deploy`); `--acme zerossl` to switch the CA. |
| `deploy/staging/status.sh [--checks]` | What exists, its price, orphans, nodes, pods, backups, deployed commit; with `--checks` also the smoke checks, Zitadel drift and the object storage check (`ruum-server storage-check` in the server pod: one blob and one static file written, read back, the file also through a signed link, and deleted; card S3-EP). |
| `deploy/staging/status.sh --netpol` | The network policy probe (`ops/netpol-probe.sh`): an unknown pod reaches no platform port; ruum-server reaches only Postgres, SpiceDB HTTP and Mailpit's SMTP port (not its web UI); the edge reaches only ruum-server, Zitadel and the app gateway; the gateway reaches only the internal listener and Postgres among the platform ports; a sandbox (runtime class gvisor, `ruum-apps`) reaches only the egress proxy. Its section 6 (`ops/netpol-isolation.sh`, card SBX-2): a sandbox on two nodes and a build pod reach no node address (kubelet, Kubernetes API, Talos, etcd) and no other sandbox, and the policy agent runs with `--fail-open=false`. A probe without an answer runs again (`NETPOL_PROBE_TRIES`, default 3); a path still without one is an `INFRA` line (the admin tunnel or the API, not a policy result). Every answer of every try counts: a wrong answer in a try that lost the tunnel is a `FAIL` even when a later try answers right. A probe pod that finds no room on its node (`OutOfcpu`, `OutOfmemory`, `Unschedulable`; card OPS-13) is made again until test apps that the checks woke have gone to sleep, 15 minutes after their last call: `WAIT` lines, for the whole run at most `NETPOL_PROBE_ROOM_WAIT` seconds (default 1020), every `NETPOL_PROBE_ROOM_PAUSE` seconds (default 20). Without room then: `FAIL ...: not checked: no room on <node>`. Before its first probe it waits up to 180 seconds until no pod of the release before is ending. Exit 1 on a wrong answer, else 3 when a check could not run (no room, or a cluster read that failed), else 2 on an `INFRA` line; 64 on a bad `NETPOL_PROBE_*` setting. The last line and the message of `status.sh` say which. `status.sh` does not pass these settings on; to set one, run `tool.sh env NETPOL_PROBE_ROOM_WAIT=60 bash deploy/staging/ops/netpol-probe.sh`. Not read-only (a temporary namespace, ephemeral containers, short pods in `ruum-apps` and `ruum-builds`). |
| `tool.sh bash deploy/staging/ops/gvisor-check.sh [--class-only \| --supervisor-image <image@digest> \| --from-release]` | The gVisor extension on every node; without `--class-only` also a pod of the runtime class gvisor and a control pod on each node (card I-6), the admission rules, the pod read-back, the kubelet PID limit and the sandbox supervisor under gVisor (I620-3: with `--supervisor-image`; with `--from-release`, the platform step's form, the live release's supervisor image, or `SKIP` while the release has the driver off; with neither it fails). A fixed-name probe pod left by an earlier run (its cleanup was lost) is deleted first; when it cannot be removed, the check does not make it. A cluster read (nodes, pod phase, logs, exit code, configz, the live release, a dry run) that fails or answers nothing runs again (`KUBE_READ_TRIES`, default 4; `KUBE_READ_PAUSE`, default 2 s before the second try, doubled for each next one; `KUBE_POLL`, default 2 s between two polls of a pod, `ops/kube-read.sh`, card OPS-8); a read that keeps failing is an `ERROR ... (a cluster read, not a check result)` line with kubectl's last error, never a `FAIL`, and the summary is `INCOMPLETE`. Exit 1 on a `FAIL` (the summary `FAILED`), else 2 on an `ERROR` line; 64 on a bad `KUBE_*` setting. Not read-only (short pods in `ruum-apps`). |
| `tool.sh bash deploy/staging/ops/nats-remove.sh volume [--delete]` | Once, by hand (card O-NATS): proves that the volume of the removed NATS holds no stream (a read-only pod lists it; any file or stream folder refuses), and with `--delete` deletes the claim and the namespace `nats`. There is no way back. The platform step has already removed the workload ("NATS is gone"). |
| `deploy/staging/ops/smoke-apps.sh` | The smoke checks of the app runtime (card I-6), on the Mac; also in `status.sh --checks`. |
| `deploy/staging/ops/jobs-check.sh` | The scheduled jobs of apps on the cluster (card JOBS-1): both sides on or off, a due job starts once; in `status.sh --checks`. See "Scheduled jobs on staging". |
| `deploy/staging/ops/report-replicas-check.sh` | The report handoff across two gateway pods (card GW-SHARED): a code made on one pod is redeemed on the other, the preview works on both, a spent code and a frame are refused. Tools container with the admin kubeconfig; `RUUM_REPORT_HOST` (or `STG_SMOKE_REPORT_HOST`) is the host of a public live app; without it SKIP. Files no report. Its requests skip the edge, so they carry an `X-Forwarded-For` of the test address `192.0.2.1` (RFC 5737) themselves. Run it after a release with migration 0045. |
| `deploy/staging/ops/report-edge-check.sh` | A report request through the edge reaches the gateway with a usable `X-Forwarded-For` (card REPORT-6, backlog T-348): for one filing without a session (401) and one handoff through the public edge the gateway answers that it took the client address from the edge (`Ruum-Report-Address: forwarded`; a full allowance, 429, is no failure), and no gateway pod has logged "a report request came from a local proxy without a usable X-Forwarded-For" since it started. Tools container with the observer kubeconfig; the same `RUUM_REPORT_HOST`; without it SKIP. A rotated log is a NOTE. In `status.sh --checks`; a warning, an unreadable log, a SKIP or no result stops the release. |
| `tool.sh bash deploy/staging/ops/edge-source-check.sh` | Which addresses connect to the edge on every node: only the load balancer's ("Who reaches the edge"). Read-only. |
| `deploy/staging/destroy.sh --plan` | Three lists (removed, kept on purpose, never touched) and the state compared with the labelled resources. Read-only. |
| `deploy/staging/destroy.sh` | The same, then asks you to type `destroy ruum-staging`. |
| `deploy/staging/destroy.sh --sweep` | When the state is lost: deletes by label `env=staging`, only the staging names (nodes, their IPs, LB, network, firewall, placement group, and the rrsets of `rrsets.json`), never the build server or the zones. |
| `deploy/staging/tests/run.sh` | The tests of this folder (also CI job `staging`). On the Mac, helm and tofu come from the tools image. |
| `deploy/staging/tests/server-env.sh` | The guard against drift between the server and the chart: every `RUUM_*` setting of the chart and of `ruum/ruum-server-env` is one the server reads, and every setting it needs in production is set. The list is `crates/ruum-server/env-names.txt`, checked against the code. Change the list when the server gets a new setting. |
| `deploy/staging/tool.sh COMMAND...` | One command in the tools container (kubectl, talosctl, helm, the `ops/` scripts below). `--port N` publishes a port on `127.0.0.1` of the Mac. |
| `deploy/staging/tools-image.sh [build \| clean]` | Builds or removes the tools image (the steps build it when it is missing). |
| `tool.sh bash deploy/staging/ops/upgrade-talos.sh [--check]`, `... ops/upgrade-k8s.sh` | Upgrades, one node at a time, after a version or schematic change in `versions.env`; `--check` only reports each node's version, schematic and extensions. |
| `tool.sh bash deploy/staging/ops/restore-test.sh` | Monthly restore test into a temporary cluster: a marker of this run, the migrations, exact row counts, the content of the journal, and five chunks of the blob copy are compared with the live data ("Restore test"). `status.sh` shows its last passed run, or `NOT TESTED`. |
| `tool.sh bash deploy/staging/ops/check-capacity.sh` | The N-1 sizing rule (below). |
| `deploy/staging/tests/capacity.sh` | Offline, from the charts: a build fits next to four awake apps ("Room for a build"). |
| `tool.sh bash deploy/staging/ops/restore-test-data.sh` | Monthly restore test of the data cluster ("The data cluster"). |
| `tool.sh bash deploy/staging/ops/image-gc-check.sh` | Before the kubelets clean images earlier (card OPS-12): every image on every node, except the pinned one, can be pulled again from where it came. Read-only, about 5 minutes; exit 1 on a FAIL, 2 when something could not be read. "Room on the nodes' disks". |
| `ops/data-cluster-check.sh` | In `status.sh --checks`: the free room of `/var` on every node (backlog O-85), the point at which each kubelet starts to clean images (a NOTE while it is not the committed one) and, with `DATA_CLUSTER=on`, the health of the data cluster, its backups, its disk and its memory limit. |
| `ops/data-app-check.sh` | An app with a database from end to end ("The data cluster", "The test app"). |
| `ops/check-backup.sh` | Bring-up check (`up.sh --apply` runs it after the platform): a forced WAL switch is archived into the COMPLIANCE-locked bucket and an on-demand base backup completes (code review F-7). |

## Before the first apply (the person)

1. **Backup writer key.** Scaleway console, project `ruum-staging`: IAM, Applications, Create
   application `ruum-staging-backup-writer`; policy on the project with
   `ObjectStorageObjectsRead`, `ObjectStorageObjectsWrite` and `ObjectStorageBucketsRead` only
   (no delete, no email). Generate an API key for it (Object Storage: yes, preferred project
   `ruum-staging`) and put it into `secrets.env` as `SCW_BACKUP_ACCESS_KEY` and
   `SCW_BACKUP_SECRET_KEY`. `up.sh` stops until both are present.
2. **Allow-list.** `STG_ALLOWED_EMAILS=you@example.com` in `secrets.env`: the addresses that may
   sign in to staging. Optional: `STG_ALLOWED_UNVERIFIED_EMAILS` for a Microsoft address (see
   "Sign-in test").
3. **SMTP key.** The API key of the Scaleway IAM application `ruum-staging-smtp`, whose only
   permission is `TransactionalEmailEmailSmtpCreate` on project `ruum-staging`
   (`docs/setup/ACCOUNTS.md`, step 3). Put its secret key into `secrets.env` as
   `SCW_SMTP_SECRET_KEY` (and the access key as `SCW_SMTP_ACCESS_KEY`, for the record; SMTP does
   not use it). `up.sh` stops until `SCW_SMTP_SECRET_KEY` is present; `secrets-init.sh` never
   generates it.
4. **Zone delete protection.** Hetzner console, DNS: turn on delete protection for `ruum.space`
   and `ruumapps.net`. The code never manages the zones, but the token could delete them.
5. **Docker Desktop** on the Mac, running. The first step builds the tools image (above).
   The admin tunnel needs `host.docker.internal` (Docker Desktop has it).
6. Optional: `STG_ACME_EMAIL` for ZeroSSL (the trusted CA for the sign-in test).

## Secrets

The Mac's `secrets.env` holds everything; the cluster gets one Secret per consumer and namespace
(`k8s/apply.sh`). `HCLOUD_TOKEN`, the full Scaleway key, the state passphrase and the Stripe keys
never go to the cluster (`secrets-push.sh` refuses them; `check-plan.sh --repo` and the tests
check the files).

| Secret | Holds | Read by |
|---|---|---|
| `data/pg-backup-s3` | backup writer key | CNPG (Barman Cloud plugin) |
| `data/pg-role-{ruum,ruum-app,zitadel,spicedb}` | database passwords (`ruum` owns the database ruum; `ruum_app` is the serving role) | CNPG managed roles |
| `auth/zitadel-masterkey`, `auth/zitadel-db` | master key, DSN | Zitadel |
| `auth/zitadel-smtp` | SMTP login at Scaleway: `user` (the project ID, `SCW_DEFAULT_PROJECT_ID`), `password` (`SCW_SMTP_SECRET_KEY`) | Zitadel (setup of a new instance), `ops/zitadel-bootstrap.sh` |
| `authz/spicedb` | preshared key, DSN | SpiceDB |
| `ruum/ruum-server-env` | DSN of `ruum_app` (data rights only: no DDL, read-only `_sqlx_migrations`), Hetzner S3 key, SpiceDB key, token and content keys, allow-list | ruum-server (serving pods) |
| `ruum/ruum-migrate-db` | DSN of the owner `ruum` (DDL) | the migration Job only (created by the deploy controller; the deployer cannot reach it, backlog O-34) |
| `ruum/ruum-local-kek` | the key-encryption key of the tenant keys (`kek`: 32 raw bytes, from `STG_RUUM_LOCAL_KEK` of `secrets-init.sh`). `apply.sh` creates it once, immutable, with `kubectl create`; it never replaces it, and it stops on any read error other than "not found", because the tenant keys it wraps would be lost (backlog KEK-1: OpenBao). The value goes from `steps.sh` to `apply.sh` on file descriptor 3, never in a process environment or an argument list | ruum-server (a read-only file, `RUUM_LOCAL_KEK_FILE`); see "Who can read the server Secrets" |
| `ruum/ruum-oidc` | OIDC client ID (`client-id`) and the Zitadel IdP IDs of Google and Microsoft (`idp-google`, `idp-microsoft`, for `RUUM_OIDC_IDP_*`), made by `ops/zitadel-bootstrap.sh` | ruum-server |
| `ops/blob-copy` | Hetzner S3 key, backup writer key, rclone crypt password and salt | the nightly copy |
| `ruum/ruum-egress-control` | the certificate and key of the egress proxy's control port (`proxy.pem`) and the authority of both sides (`ca.pem`), from `STG_EGRESS_CONTROL_PROXY` and `STG_EGRESS_CONTROL_CA` of `secrets-init.sh` (card EGRESS-1). The authority's key exists nowhere | ruum-egress (read-only files) |
| `ruum/ruum-egress-client` | ruum-server's certificate and key for that port (`client.pem`, `STG_EGRESS_CONTROL_CLIENT`), `ca.pem` and the control token (`control-token`) | ruum-server (read-only files) |
| `ruum/ruum-gateway-telemetry` | the gateway's credential for the core's internal browser-telemetry, report, request count (`metrics`) and open connection (`activity`) routes (`token`: 48 letters and digits, `STG_GATEWAY_TELEMETRY_TOKEN` of `secrets-init.sh`; card REPORT-5, backlog O-65). It does not turn the report widget on | ruum-gateway and ruum-server (a read-only file, `RUUM_GATEWAY_TELEMETRY_TOKEN_FILE` in both) |
| `ruum/ruum-runtime-jobs` | the job scheduler's credential at the core's internal routes `jobs/*` (`token`: 48 letters and digits, `STG_RUNTIME_JOBS_TOKEN` of `secrets-init.sh`; card JOBS-1, backlog O-83). It turns nothing on (`jobs.enabled` of `charts/ruum`) | ruum-runtime-api and ruum-server (a read-only file, `RUUM_RUNTIME_JOBS_TOKEN_FILE` in both) |
| `ruum/ruum-workload-token-key` | the workload token key (`token-key`: an Ed25519 seed, base64url, `STG_RUUM_WORKLOAD_TOKEN_KEY` of `secrets-init.sh`; card RT-DEPLOY) | ruum-server (a read-only file, `RUUM_WORKLOAD_TOKEN_KEY_FILE`). ruum-server also mounts `token-key` of `ruum/ruum-gateway` as `RUUM_APP_USER_TOKEN_KEY_FILE` |

**Who can read the server Secrets (a documented gap, KEK-5).** The chart mounts
`ruum/ruum-server-env` (the `ruum_app` DSN, the token and content signing keys, the SpiceDB key) and
`ruum/ruum-local-kek` only into the ruum-server pods, and the RBAC gives no workload identity a rule on
Secrets of `ruum`. But a pod can mount any Secret of its namespace without the right to read
Secrets, and the deploy controller (backlog O-34) may create and update workloads in `ruum` and
read pod logs there. So a compromised or wrong deploy controller can read every server Secret,
the KEK included: the KEK is not more exposed than the database password and the signing keys.
The threat model accepts this for staging: the controller runs only an image of main, verified
by digest at the platform step, and takes nothing from a request but the checked fields
(decision 0008-2). The fix is an admission rule that lets only the server's own pod spec and
identity mount the server Secrets, and the KEK in OpenBao (backlog KEK-1, KEK-5 in
`docs/backlog/2026-12-02-kekfix.md`).

The Google and Microsoft keys go only into Zitadel's database (through the bootstrap), never into
a Secret. The SMTP key is in `auth/zitadel-smtp` and, encrypted, in Zitadel's database; never the
agents' full Scaleway key (`check-plan.sh --repo` refuses `SCW_SECRET_KEY` in a cluster file). The generated values (`STG_*`) are in `secrets.env` too, so a restore after the loss of
the whole cluster can read Zitadel's data.

Backups: HTTPS in transit. At rest, CNPG backups have only Scaleway's provider-side encryption;
the blob copy is encrypted by rclone crypt with a key that lives off the cluster.

### Changing a secret

Change the value in `secrets.env`, then run the platform step (`secrets-push.sh platform`). After it
wrote every Secret, `k8s/apply.sh` restarts the deployments whose Secrets changed, one after the
other, and waits for each (`ops/secret-readers.sh`, card OPS-9). Each Deployment records the Secret
versions that its pods started with (the annotation `ruum.space/read-secrets`; versions, no values).
`status.sh --checks` prints FAIL when a Secret is newer than the pods that read it, and a NOTE for a
Deployment that is newer than the last platform step (it has no record yet).

The restarts run after the sync of the operators and the platform chart, and before the last sync of all
charts. So the step stops at a Deployment that does not become ready, and a change that comes only with
the last sync (Zitadel's chart, for example) cannot repair it. Before the first platform step with this script, and
when the step stops there, look at the Deployment (`tool.sh kubectl -n NAMESPACE get pods`) and repair
it first: put the right value into `secrets.env`, or undo its last change (`tool.sh kubectl -n NAMESPACE
rollout undo deployment/NAME`). Then run the step again.

| Secret | What to know |
|---|---|
| Database passwords (`STG_PG_*`) | CNPG changes the role at once; new connections of the old pods fail until their restart, a few minutes |
| `STG_SPICEDB_PRESHARED_KEY` | SpiceDB restarts right before ruum-server; permission checks fail in between |
| `STG_GATEWAY_TOKEN_KEY`, `STG_RUUM_WORKLOAD_TOKEN_KEY` | rotated with an overlap (card RT-SEC) |
| Registry passwords (`STG_REGISTRY_*`) | delete the Secret `ruum-registry/ruum-registry-auth` first. The pull password is also in the nodes' Talos configuration: run `up.sh --apply` too |
| Google, Microsoft | `ops/zitadel-bootstrap.sh apply` (through `up.sh --apply`); a refused update stops it |
| **Never**: `STG_RUUM_LOCAL_KEK`, `STG_ZITADEL_MASTERKEY`, `STG_RCLONE_CRYPT_PASSWORD`, `STG_RCLONE_CRYPT_SALT` | what they encrypt becomes unreadable |

### The Postgres CA

The CNPG operator makes the CA of the database (`data/pg-ca`) for 90 days and renews it 30 days before
its end (`k8s/values/cnpg.yaml`). The platform step copies it to `authz`, `auth` and `ruum` and restarts
its readers: SpiceDB and Zitadel read it only at their start. So one platform step must run in the
30 days before the end. `status.sh --checks` prints FAIL 14 days before it, and when a copy differs.
To repair: run the platform step. If `data/pg-ca` itself was not renewed, look at the operator's log
(`tool.sh kubectl -n cnpg-system logs -l app.kubernetes.io/name=cloudnative-pg`).

### Zitadel's administrator

The machine user `iam-admin` is the only administrator. Its token (`auth/iam-admin-pat`) lasts 90 days.
Each platform step renews it when less than 45 days are left (`ops/zitadel-bootstrap.sh renew-if-due`);
`status.sh --checks` prints FAIL below 30 days. By hand: `deploy/staging/tool.sh bash
deploy/staging/ops/zitadel-bootstrap.sh renew`. After its end no renewal is possible. The machine key
that Zitadel made with the first token is not used and ends by itself.

### Restore test

Run it monthly and before the first real user. It writes one marker row into the live database (the
schema `ruum_ops`), and deletes its temporary cluster `data/pg-restore` at the end. One run at a time (the Lease
`data/pg-restore-test`); a run deletes only what carries its own label. Every difference and
every check that could not run is a failure. It needs at least five chunks older than two days in
the live system. When garbage collection removes a sampled chunk during the run, the test fails too:
run it again. It does not restore files: no script copies
`ruum-staging-blobs-copy` back into a bucket yet.

## Email

Zitadel sends its email (the email check of a Microsoft sign-in, backlog O-20) through Scaleway
Transactional Email: `smtp.tem.scaleway.com:587`, STARTTLS, sender `Ruum (staging)
<no-reply@notify.staging.ruum.space>`. The sending domain is verified in project `ruum-staging`
(region `fr-par`) with SPF, DKIM, DMARC and MX in public DNS.

- Port 587: Hetzner blocks outgoing ports 25 and 465 on new accounts. Scaleway also listens on 2587
  (STARTTLS) and 2465 (implicit TLS). Zitadel's `tls: true` tries implicit TLS first and, when the
  server answers in plain text, upgrades with STARTTLS and checks the host name; it logs a warning
  "could not connect using normal tls" for each connection on 587. That warning is expected.
- No egress network policy exists (only ingress policies), and the Hetzner firewall has inbound
  rules only, so Zitadel reaches port 587 without a rule. If egress policies are added, allow
  `auth/zitadel` to TCP 587 out (and DNS).
- `DefaultInstance.SMTPConfiguration` in `k8s/values/zitadel.yaml` applies only when Zitadel creates
  an instance. For the instance that exists, `ops/zitadel-bootstrap.sh` adds or updates the SMTP
  provider through the admin API (`/admin/v1/email/smtp`) and activates it, which makes the old
  Mailpit provider inactive. `zitadel-bootstrap.sh check` (also in `status.sh --checks`) reports
  drift: no active provider, another host, TLS off, another sender or user.
- Only the SMTP part: `deploy/staging/tool.sh bash deploy/staging/ops/zitadel-bootstrap.sh smtp`.
  One test email: `... zitadel-bootstrap.sh test-email you@example.com`.
- Mailpit stays deployed (ruum-server and laptop parity) but is not Zitadel's provider.

## Edge and certificates

- Caddy as a DaemonSet, one edge on every node (backlog O-26, design 12.7). Certificates, ACME
  accounts and challenge tokens are in Kubernetes Secrets of the `edge` namespace (the Caddy
  module `deploy/images/caddy-secret-storage`, locks as Leases), never in a bucket that
  ruum-server can read. A restart loads them and issues nothing; any edge answers the HTTP-01
  challenge that another one started. The ServiceAccount `ruum-edge` may touch only the Secrets
  and Leases of `edge` (`charts/platform/templates/edge-rbac.yaml`).
- An edge update starts the new pod on a node before it stops the old one (maxSurge 1,
  maxUnavailable 0), so every node keeps a ready edge for the load balancer's TCP check
  (`externalTrafficPolicy: Local`). Stopping: a 5 s pause, then Caddy's `grace_period` of 30 s.
- The ACME CA is never production Let's Encrypt, so staging never spends production's quota:
  `letsencrypt-staging` during bring-up (untrusted by browsers; HSTS max-age 300 then), `zerossl`
  for the sign-in test (`deploy.sh <sha> --acme zerossl`). CAA allows `letsencrypt.org` and
  `sectigo.com` (ZeroSSL), no wildcard.
- On-demand TLS only in the `*.content.staging.ruumapps.net` block; Caddy asks ruum-server's
  internal listener (port 8493, reachable only from the edge) and fails closed.
- `auth.staging.ruum.space`: sign-in and OIDC paths are public; the console and the admin APIs
  answer 403 to every public address (`adminSources` is empty). The person reaches the console
  through the cluster: `deploy/staging/tool.sh --port 8080 kubectl -n auth port-forward
  --address 0.0.0.0 svc/zitadel 8080`.

### Who reaches the edge (card CTRLSAFE)

Only the load balancer's own private address (`loadBalancerIP` of `charts/platform`, `lb_ip` of
`tofu/cluster`) reaches the edge pods, and only its proxy protocol header says who the client is
(`proxyProtocolFrom` of `charts/ruum`). Users' connections and the health checks both come from it. A wrong
address closes the site. So, around the platform step that changes it:

1. Before: `deploy/staging/tool.sh bash deploy/staging/ops/edge-source-check.sh`. It must pass on every
   node. It reads the connections of each node and names every other address. If it fails, do not go on.
2. The platform step.
3. Three minutes later (the nodes forget ended connections after two): the same command, then
   `deploy/staging/ops/smoke.sh`. Both must pass.
   `release.sh` does 1 to 3 itself and stops at a failure. It repeats a look that could not run (a node that
   was not read, the tunnel, an API) up to three times, and never one with a `FAIL` line; `deploy.sh` runs the smoke check at its end.
4. The way back, when the site is closed (the admin; it opens the edge to the node subnet again, as before
   this rule):

   ```sh
   deploy/staging/tool.sh kubectl -n edge patch networkpolicy edge-from-load-balancer --type=json \
     -p '[{"op":"replace","path":"/spec/ingress/0/from/0/ipBlock/cidr","value":"10.20.1.0/24"}]'
   ```

   It works at once and lasts until the next platform step. So correct the address on main before that step.

When only `proxyProtocolFrom` is wrong, the site stays open, but every client counts as the load balancer.
**A rollback alone does not repair that**: the charts and their values come from the image of the installed
deploy controller, so `deploy.sh <commit> --rollback` takes back the images of the platform and no value of a
chart. Correct the value on main and release again. Or run the platform step from a checkout of the release
before (it installs the controller of that release with its charts), then `deploy.sh <its commit> --rollback`.

## Releasing a commit (card REL-1)

`deploy/staging/release.sh <branch> [<sha>]` does what the orchestrator did by hand. Run it from a
checkout of `<branch>` whose `HEAD` is `<sha>` (the default) with no uncommitted change, because
the platform step installs the manifests and the deploy controller of this checkout. The steps:

1. The checks of the commits `origin/main..<sha>`: `<sha>` is the tip of `<branch>`; main can
   fast-forward to it; every author and committer is `neeme@praks.net`; no `Co-Authored-By` line;
   gitleaks (Docker, the repository's `.gitleaks.toml`) exits 0. The script reads the exit status
   of gitleaks directly, never through a pipe.
2. Push `<branch>`.
3. Wait for the `ci` run of that push, then for the `images` run of that push: every job
   `build <image> (no push)` must have run and passed (card OPS-7: run 27's main passed ci, but
   two images did not compile). `images.yml` builds every image on each push of a branch named
   `integ*`, `rel*`, `ops*` or `s3*`; on another branch it builds only when the branch changes a
   file of the images, so the release of such a branch stops here. On main the same jobs build and
   scan; then the job `publish` pushes those archives, only when every image passed.
4. Fast-forward main to `<sha>` and push it. If main moved and cannot fast-forward, the script
   stops: rebase the branch and release again.
5. Wait for the `ci` run of the push to main.
6. Wait for the `images` run of `<sha>`. A skipped run does not count: GitHub starts one for
   every ci run of main, also for a failed attempt that step 5 ran again, and its publish job is
   skipped. If no other run appears within 15 minutes of the ci success, start `images.yml` by `workflow_dispatch` with the full sha (GitHub did not fire the
   `workflow_run` on 2026-12-02) and wait for that run.
7. `RUUM_STAGING_APPLY=yes secrets-push.sh platform`. After a network error the step runs again,
   at most two more times. The `ERROR ... (a cluster read, not a check result)` line of a check
   in `ops/` counts as a network error too (card OPS-8). A `FAIL` line of a check (or the summary
   `gvisor check: FAILED`) is a check result: the step is never repeated then, also when the
   output has a network error next to it. Before the step, and three minutes after it, the script runs
   `ops/edge-source-check.sh` ("Who reaches the edge"); a failure stops the release.
8. `deploy.sh <sha> --acme zerossl`.
9. `status.sh --netpol` first: the other checks wake test apps, which then hold the room of its probe
   pods (card OPS-13). Exit 2 (a path without an answer) and exit 3 (a check could not run, for example
   no room on a node) stop the release too, and the message says that no path got a wrong answer. The
   other checks did not run then: run them by hand. After it `status.sh --checks` (it exits 0 also when a check fails, so a `FAIL` line in its output
   stops the release, and so does a missing last line of `ops/jobs-check.sh` or a missing success line of `ops/smoke.sh`, `ops/smoke-apps.sh`
   or `ops/error-log-check.sh`: a check that crashed prints no `FAIL` line; an `ERROR ... (a cluster
   read, not a check result)` line stops it as a read error of the admin tunnel: run
   `status.sh --checks` again (each check waits up to a minute for its tunnel first, `RUUM_STAGING_TUNNEL_WAIT`); a `BLOCKED ... (no place for a test app, not a check result)` line stops it
   too: "The test apps of the checks") and `tool.sh bash deploy/staging/ops/rbac-check.sh live`.

When a run of ci or images fails, the script saves the log of the failed jobs
(`RUUM_RELEASE_LOG_DIR`, default `~/.cache/ruum/release`). It runs the failed jobs again once
(`gh run rerun --failed`) only when every failed job shows an infrastructure error (runner DNS,
artifact upload, a GitHub 502 and similar) or a known flaky check (the Docker sandbox memory
checks, backlog T-75; not a memory row that says the driver missed the engine's oom event,
which is a driver bug). After the rerun it waits for the new attempt, never reads the old one.
Any other failure stops the release with the failed jobs and the link to
the run. The patterns are `INFRA_RE`, `FLAKY_RE` and `NET_RE` at the top of the script.
The log files are readable by their owner only. The GitHub token goes only to `gh` and to
`deploy.sh`, and it must belong to `RUUM_RELEASE_GH_USER`, the account of the pushes.
A read of GitHub (`gh api user`, `gh run list`, a run's state) that fails is tried again, at
most `RUUM_RELEASE_VIEW_TRIES` times (default 5), after `RUUM_RELEASE_VIEW_BACKOFF` seconds
(default 2, doubled for each next try; card OPS-8). An `HTTP 401` or `Bad credentials` answer is
not tried again.

The script is safe to run again after a failure: a step that is done finds its state (the pushed
branch, a green run, main already at `<sha>`) and the script goes on. It never prints a secret:
gh gets the token of the gh user `nemecec` in `GH_TOKEN`, and git gets it only through the
credential helper of a push. The settings (repository, user, poll interval, timeouts) are in the
header of the script. `tests/release.sh` (in `tests/run.sh`) tests it with a local origin and
fake gh, docker and staging steps.

### The test apps of the checks (card OPS-12)

A space runs at most 4 apps at once (`RUUM_WORKSPACE_MAX_SANDBOXES`), and an app sleeps 15 minutes after its
last call. The checks need four test apps of one space: the caller and the API that it calls
(`ops/runtime-api-check.sh`), the egress app and the job app. So `status.sh --checks` gives the caller also to the
checks that take any public node22 app (`smoke-apps.sh`, `egress-check.sh`). Without
`STG_SMOKE_RTAPI_CALLER_HOST` they take `STG_SMOKE_NODE22_HOST`. Do not visit another app of that space
in the 15 minutes before the checks.

`ops/app-call.sh` holds the rules of a call of a test app:

- **No place** (503 with the platform's whole answer for a full space; a part of the text is not enough): the check says so in a NOTE and asks again until a
  place is free, at most 22 minutes (`RUUM_APP_BUSY_WAIT`, seconds). Then it prints `BLOCKED ... (no place for a
  test app, not a check result)`, its last line says `INCOMPLETE`, and it exits 2. It never passes without the
  call. Let the other apps of the space sleep, then run `status.sh --checks` again. A call from one app to another has the
  same answer when the space is over its usage cap; no wait ends that.
- **Another answer that the check cannot use** (the first call to a sleeping app after a rollout can fail once): the
  check asks again, at most 2 minutes (`RUUM_APP_RETRY_WAIT`). A `NOTE app call: ... was asked N times`
  has the first answer's status, and `release.sh` prints it as a warning. After that it is a FAIL. The egress app
  has 4 minutes (`RUUM_EGRESS_WAKE_WAIT`), because it starts only once it is registered at the egress proxy.

### The waits of a release (measured at run 46, 2026-12-24)

The three longest waits, and what card OPS-12 did:

1. `ops/jobs-check.sh`, about 6 minutes: the next due time, and then 290 s in which a second start would show. The
   290 s stay (they cover the claim's lease and the longest wake). The check now runs beside the other
   checks; its output comes after theirs.
2. The gVisor and rbac checks of the platform step, about 3 minutes. The pods of `ops/gvisor-check.sh` now start on
   all nodes at once; every node still gives its own answer.
3. The rollouts: the restarts of the platform step's Secret readers (about 70 s), its second pass over the
   Helm releases (about 40 s; now Zitadel only, the one release that needs it) and the rollout of `ruum-server`
   in the deploy (about 73 s). The rollouts stay as they are: they keep one pod serving.

Run 46 needed a second run of all checks (9.5 minutes) because of false results. That was the longest wait of all.

### Known warnings that are harmless

Nothing hides these lines. A line that is not in this list needs a look.

| Line | Where | Why it is harmless |
|---|---|---|
| `the egress proxy names a deployment that the core cannot charge; not counted` (`ruum::usage`, WARN) | the log of `ruum-server`, once or more for each release | `ops/egress-check.sh` runs `ruum-server build-check` with a made-up tenant. Nobody pays for its bytes. For a tenant that exists it is **not** harmless: use is not counted. |
| `could not store the request counts of a space`, `could not store the runs of a space`, `could not store usage`, `could not count the egress ...` with `next flush` (`ruum::usage`, WARN) | the log of `ruum-server` during a rollout or a Postgres restart | The counts stay in memory or in the proxy and are sent again. Not harmless when they go on after the rollout. An ERROR of `ruum::usage` (`given up`) is a loss. |
| `ExperimentalWarning: EnvHttpProxyAgent is experimental` | stderr of `node` in a sandbox | Node says it once for each process that uses the proxy settings. The checks find an answer by its own mark, not by its place. |
| `Waited before sending request ... client-side throttling` | stderr of kubectl | kubectl slows itself down after many reads. |
| `WARNING build-pod: ... refused paths were open in the pod's first moment` | `status.sh --netpol` | A known gap of the policy agent at the start of a pod (card SBX-2); the probe counts it at each release. |
| `ORPHAN primary_ips: ...` (two) | `status.sh` | Addresses in the same Hetzner project without the label `env=staging`. Staging did not make them, and nothing deletes them. |
| `restore test: NOT TESTED` | `status.sh` | Nobody has run `ops/restore-test.sh` yet. Harmless for a release; it is a gap ("Restore test"). |
| `SKIP static app`, `SKIP the data cluster`, `SKIP jobs: no suspended app ...` | `status.sh --checks` | A part that has no test app or is off. It is not tested. |
| Pods `blob-copy-*` with the status `Error` | namespace `ops` | Old runs of the copy job, kept for their logs. Harmless only when a later run is `Completed`. |
| `NOTE disk of <node>: the kubelet removes unused images above 85 % ...` | `status.sh --checks` | The hand steps of "Room on the nodes' disks" are not done on that node. |

## Deploy rules

- By digest only: the chart accepts only `ghcr.io/nemecec/ruum-{server,edge}@sha256:...`.
  `deploy.sh` checks CI, the digest and the provenance attestation of `images.yml` on
  `refs/heads/main`, then writes a release request. The deploy controller checks the request by
  itself ("The deploy controller"), and `ops/deploy-chart.sh` in the controller validates every
  argument again (commit 40 hex, issuer from a fixed list, a plain email), checks that the tag
  `<commit>` is that digest, verifies the attestation again with `cosign`, and gives helm a values
  file, never `--set` (code review F-3).
- Migrations follow **expand and contract** (design 12.7, decision 42): a release only adds; a
  removal comes one release later. Old and new pods serve side by side in a rollout, and a
  failed rollout rolls the image back (`--rollback-on-failure`, Helm 4) but not the schema, so
  the previous image must work on the new schema. `deploy.sh` takes an on-demand CNPG backup
  before a release with new migrations.
- **Migrations are their own step** (backlog O-25): `ops/deploy-chart.sh` (in the deploy
  controller) renders the Job of
  `charts/ruum/templates/migrate-job.yaml` with the new server image, which runs
  `ruum-server migrate` under a Postgres advisory lock, and waits for it. If it fails, nothing is
  rolled out and the old release keeps serving; the full Job log goes to the controller's log (admin:
  `deploy/staging/tool.sh kubectl -n ruum-deploy logs deploy/deploy-controller`); the request
  that the deployer reads gets its last 100 lines, with secret-looking values masked, only when
  the step fails (backlog O-50: the deployer reads no pod log). A failed rollout puts helm's error
  and the warning events of ruum into the request. The Job stays for a week. The serving pods run with `RUUM_MIGRATE=false` and do not start on a database that lacks
  a migration of their release.
- **Rolling update**: ruum-server runs two replicas spread over the nodes, `maxUnavailable: 0`,
  a disruption budget of one, a readiness check every 5 s. Stopping: a 10 s `preStop` pause
  (the pod leaves the Service first), then SIGTERM: no new connections, open requests may finish
  for `RUUM_SHUTDOWN_GRACE_SECONDS` (35 s, longer than the 30 s long poll); longer WebDAV
  transfers and downloads are cut and the client retries. A move or a save over WebDAV that goes on
  after its client went away gets the same time. The background rounds of apps (sweeps,
  the keeper of always-on apps) begin nothing more at SIGTERM; the log shipper ends last. A signal
  that comes while a server still starts ends it before any background work begins.
- **The other parts stop the same way**: a 5 s pause, no new work after SIGTERM, a bounded time for
  what runs, the counters written, exit code 0. `tests/run.sh` compares these times with the grace
  time of the pod (35 s with the pause).

  | Part | What runs may go on for | Then |
  |---|---|---|
  | App gateway | Answers 20 s. A WebSocket closes with code `1012` (service restart) at a random moment of the first 10 s, and its client connects again | A longer download or stream is cut. The request counts and visits are written (at most 5 s) |
  | Runtime API | Requests, calls between apps (also without their caller) and runs of jobs 25 s. No job is claimed or started after the signal | A run that is cut counts as lost and does not start again. A run that was claimed and not started goes to another replica when its claim runs out |
  | Egress proxy | Tunnels 15 s | A longer tunnel is closed. The proxy waits at most 8 s until ruum-server took its last byte counters; without that it says in its log that they are not counted |

- **Old and new versions side by side**: a rollout needs no order and no step by hand. An old
  ruum-server does not ask an egress proxy whether it stops: a new proxy waits the 8 s, says so in
  its log and ends with 0. Its counts of the last 5 minutes are then lost, as before this rule. An
  old proxy does not say that it stops; a new server counts it at the usual times. Jobs, usage and
  the gateway feed have the same contracts in both versions.
- **Settings**: a setting that is set but empty, or that cannot be read, stops the start of every
  part with the name of the setting, never its value. The lists that let somebody in
  (`RUUM_SIGNUP_ALLOWED_EMAILS`, `RUUM_SIGNUP_ALLOWED_UNVERIFIED_EMAILS`, `RUUM_PLATFORM_ADMINS`)
  may be empty: then they let nobody in. So the rollout itself is the proof: a new pod with a wrong
  setting never gets ready, and the old pods go on. See the reason in the log of the pod that is not
  ready: `deploy/staging/tool.sh kubectl -n ruum get pods` names it, then
  `deploy/staging/tool.sh kubectl -n ruum logs <pod> --previous --tail=20` (without `--previous` when
  it did not restart yet). `logs deploy/<name>` may show an old, healthy pod.
- **Proof of a clean stop on staging, with looks only**: follow the log of one pod of each part while it
  stops: start `deploy/staging/tool.sh kubectl -n ruum logs -f <pod>` before the rollout. The stop was
  clean when its last lines say so: "every connection is closed and no publish runs; bye" (ruum-server),
  "the app gateway stops", "the runtime API stops", or that the egress proxy stops. A log that ends without
  them is from a process that was killed after the grace time. No event of Kubernetes says that.
- **Two database roles** (Kimi review of O-25, findings 1 and 5). The serving pods log in as
  `ruum_app`: select, insert, update and delete on the tables, select only on
  `_sqlx_migrations`, no `CREATE`, owns nothing. Only the migration Job logs in as the owner
  `ruum`, with the DSN in `ruum/ruum-migrate-db`, which the serving pods do not mount. CNPG makes
  both roles (managed roles); `k8s/apply.sh` runs `k8s/sql/ruum-runtime-grants.sql` on the
  primary on every platform step (idempotent; it fails when `ruum_app` could still change the
  schema). After each run the migration step takes the write rights on `_sqlx_migrations` from
  `ruum_app` again and checks its rights (`RUUM_DB_RUNTIME_ROLE`). A serving pod with
  `RUUM_MIGRATE=false` and no `DATABASE_URL` refuses to start; it never falls back to memory.
- **One deploy at a time** (finding 3). `ops/deploy-chart.sh` holds the Lease `ruum/ruum-deploy`
  (`ops/deploy-lock.sh`) from before it reads the live release until `helm upgrade` has
  finished. A second deploy stops with the holder's name and the lock's end. After it takes the
  lock, it reads `ruum-release` again and stops when the live commit is not the one `deploy.sh`
  checked (`--expect-deployed`). The Lease lasts 30 minutes and is renewed after the backup and
  after the migration step; a deploy that lost it stops before its next step. A crashed deploy
  leaves the lock until it expires (or the admin clears `spec.holderIdentity`).
- **After migration 0087 (card GATEWAY-LOAD), run no platform step from a checkout older than that
  card.** Its `k8s/sql/ruum-gateway-grants.sql` does not know `ruum_gateway_report_admit_v2` and stops
  with "ruum_gateway may execute 1 other security definer functions". A rollback of the release needs nothing: the
  older gateway uses the old function, which stays.
- An older commit than the deployed one needs `--rollback`: the same path; its migration step
  has nothing to do. The controller finds the order itself (GitHub's compare API) and refuses an
  older commit without a rollback. **`--rollback` goes back one release only** (finding 2): the target must be
  the release that was live before the current one (`previous` in the ConfigMap `ruum-release`),
  because design 12.7 promises only that the previous release runs on the new schema. An older
  target needs `--rollback-older`, which prints a warning: check every migration since the target
  for a contract step that it still uses. The deploy controller never runs it (Kimi review of
  O-34, finding 1): an admin does ("Going back past the previous release"). The first deploy with this rule records `previous`; until
  then a rollback needs `--rollback-older`. The chart and the migration Job always come from the
  deploy controller's image (the commit of main that the last platform step installed), and the
  platform from the checkout that runs the platform step; never from the target commit. **The rollback floor is backlog O-25** (the commit that added the migration
  step and the edge's certificate storage). An older commit has no `ruum-server migrate` (its
  Job would fail on a usage error) and its edge image has no `kubernetes_secret` storage module
  (Caddy would not load the Caddyfile). `deploy.sh` refuses such a commit before it touches the
  cluster (`ops/release-floor.sh`). To go back further, revert on main and deploy the revert.
- ruum-server keeps two limits in memory, per process. The ask limit of on-demand TLS
  (`server.tlsAskNewHostsPerHour`, 20) is for all replicas together: the chart gives each
  replica its share (20 / 2 = 10). The surge pod of a rollout adds one share for a short time,
  and a host that one replica allowed counts again on another. The rate limits of
  `ruum_api::limits` are per process, so N replicas allow N times as much. Shared counters are
  backlog O-28.
- **Running sandboxes over a release (card SANDBOX-2).** A sandbox pod keeps the supervisor image
  and the settings that it was started with: its seal holds the pod as it was sent, and every
  release answers it.
  - **The first release with SANDBOX-2 still breaks the running sandboxes once.** Their seals have
    no copy of the pod, so the new release refuses them: about 15 minutes later an app with
    bindings gets `401` from `ruum.internal`. It heals when the app sleeps and wakes, or with a new
    deployment of the app. After that release, stop the sandbox pods that started before it by hand
    (next point), or tell the owners of the busy apps. While that first release rolls out, a
    sandbox that starts can also fail, as in every release before it: an old replica refuses a pod
    with the new supervisor image. The next request starts it again.
  - **After a security fix of the sandbox supervisor, stop the old pods by hand.** A release alone
    does not replace them. List the pods with their start time and supervisor image, then delete
    each one that has the old image. The app starts again at the next request, with the new
    image, and no crash is counted:

    ```bash
    deploy/staging/tool.sh kubectl -n ruum-apps get pods \
      -o custom-columns='NAME:.metadata.name,STARTED:.metadata.creationTimestamp,SUPERVISOR:.spec.initContainers[0].image'
    deploy/staging/tool.sh kubectl -n ruum-apps delete pod <name>
    ```

    A job pod (a build or a migration) in the list is not started again: let it end first.
- Before the first deploy with these steps, apply the platform (`k8s/apply.sh`): it installs the
  deploy controller and its rights, the edge's ServiceAccount and Role, and the network policy
  rule that lets the migration Job reach Postgres. `deploy-chart.sh` stops when the controller
  cannot create Jobs.

## The deploy controller (backlog O-34)

Decision 0008-2 (option a). Before it, the deployer could create Pods, Jobs, Deployments and
DaemonSets in `ruum` and `edge`, and a pod mounts any Secret of its namespace, so the deployer
could read every Secret there (Kimi review of O-25, finding 1). Now:

- **The controller** (`deploy/images/deploy-controller`, Go, standard library only) runs in its
  own namespace `ruum-deploy` (Pod Security restricted, default deny ingress) as the
  ServiceAccount `ruum-deploy/deploy-controller`, one pod (`Recreate`). Its image
  `ghcr.io/nemecec/ruum-deploy-controller` is built, scanned and attested by `images.yml` like the
  other two, with kubectl, helm and cosign from `setup.sh` (the pins of `versions.env`), the chart
  `charts/ruum` and the deploy scripts. The platform step installs it by digest: `secrets-push.sh`
  takes the checkout's commit (it must be on `origin/main`; `RUUM_DEPLOY_CONTROLLER_COMMIT`
  picks another), and `k8s/apply.sh` resolves the tag and verifies the provenance with `cosign`
  before anything changes.
- **The deployer only writes release requests**: a ConfigMap in `ruum-deploy` with the label
  `ruum.space/release-request=true` and the keys `commit`, `server`, `edge` (the two digests),
  `expectDeployed` (the live commit `deploy.sh` read) and `rollback` (`none`, `previous` or
  `older`), optionally `acme` and `acmeEmail` (`ops/release-request.sh`). It may create and read
  them, never change or delete them. It reads `ruum/ruum-release` and the state of the workloads.
  It creates no workload anywhere, uses no pod subresource (no `pods/log`, no exec), reads no
  Secret, gets no token, holds no Lease and creates no CNPG Backup
  (`charts/platform/templates/deployer-rbac.yaml`).
- **The controller checks each request itself**, oldest first, one at a time: every field (the
  patterns of `ops/image-check.sh`, no other key); for each image, the tag `<commit>` is that
  digest, the provenance attestation of `images.yml` on `refs/heads/main` (`cosign`), and the
  attested image's revision label is the commit; with GitHub's API (no token, at most five calls)
  that the commit is on main, that it has the migration step and the edge storage (the O-25
  floor), and its order against `expectDeployed`: an older commit needs a rollback, a newer one
  must not ask for one; migrations in between (or a cut file list) mean an on-demand backup. A
  request that waited more than five minutes before the controller saw it is refused, so an old
  request never deploys by surprise.
- **Then it runs `ops/deploy-chart.sh`** with its own ServiceAccount: the deploy lock, the live
  release check, the rollback rule (previous release only; the controller refuses a request with
  `rollback: older` before any other check), the backup,
  the migration Job with the owner DSN of `ruum-migrate-db`, and `helm upgrade`. The rules of
  "Deploy rules" are unchanged.
- **The outcome** goes back into the request: the annotation `ruum.space/phase` (`Running`,
  `Succeeded`, `Failed`, `Refused`), `data.status` and `data.log` (the last 300 lines of the
  output, without the migration Job's log, credentials in URLs masked). `deploy.sh` prints it as
  it comes. The first line names the controller's commit (the chart that ran). The controller
  deletes every request after a week, whatever its phase (a request created with a preset phase,
  or one it cannot claim, is never run), and keeps at most the newest 50 finished ones. The
  ResourceQuota `release-requests` allows 100 ConfigMaps in `ruum-deploy`, so the deployer
  cannot fill etcd; the controller lists the requests in pages. `status.sh` prints only checked
  values of a request (a commit of 40 hex, one of the four phases); anything else shows as `?`.
- **The chart is the controller's.** The chart, the migration Job and the deploy scripts come
  from the controller's image, the commit of the last platform step (the annotation
  `ruum.space/commit` on `ruum-deploy/deploy-controller`). `deploy.sh` reads that commit and warns
  when the target's `charts/ruum` or deploy scripts differ from it: a chart change on main reaches
  staging only with the platform step from a checkout that has it, then a deploy.
- **The checks of the rights**: `ops/rbac-check.sh static` reads every binding of the deployer in
  the rendered manifests (CI, `tests/run.sh`: each way back to a Secret is refused: a pod, a Job,
  a Deployment patch, `pods/log`, exec, an ephemeral container, a token, a Secret by name, a
  wildcard, a ClusterRole, a group binding); `ops/rbac-check.sh live` asks the API server
  (`kubectl auth can-i --as`) for the deployer in every namespace and for the controller, and
  the platform step stops when an answer is wrong.
- **What the controller can reach**: what the deployer could before (it creates the pods and
  Jobs in `ruum` and `edge`, so through them it reaches the Secrets there). It runs only code
  from an image of main, installed by digest by the admin, and takes nothing from a request but
  the checked fields. Only the admin can change its Deployment, ServiceAccount or Roles.
- **What the deployer can still choose**: which signed commit of main at or after the O-25 floor
  runs: a newer one, or the previous release with `--rollback`. It cannot run anything else.
  It cannot go back past the previous release (Kimi review of O-34, finding 1): an older image
  ignores newer migrations that it does not know (`set_ignore_missing`), so the migration Job does
  not stop a release that reads a dropped column. The controller refuses `rollback: older`, so
  this stays an admin decision until backlog O-37 (`schema_floor`), also when the deployer
  kubeconfig is with an agent or CI.
- **A stop of the controller** (the platform step, a node drain): it takes no new request after
  SIGTERM and lets a running deploy finish (`terminationGracePeriodSeconds` 4320, longer than one
  deploy with its stop and its outcome). The platform step (`k8s/apply.sh`) stops before any
  change while a deploy runs (the deploy lock is held, or a request is `Running`); the admin can
  pass `secrets-push.sh platform --ignore-running-deploy`.

- **A deploy that runs out of time** (55 minutes) is stopped with all that it started: SIGTERM, three
  minutes in which helm can go back, then SIGKILL. Only then is the request `Failed` and the next one taken.
  The deploy lock is released when helm has ended; when it had to be killed, the lock stays until it expires
  (at most 30 minutes). When helm was killed in the middle, the next deploy says that another operation is in progress:
  "Known gaps" has the recovery.
- **The outcome is written again** for five minutes while the API server does not answer. A request that an
  earlier process of the controller left `Running` is `Failed` at the next start, also when the
  container restarted in the same pod.
  At a node drain the new pod starts while the old one still works on its request: it takes no
  request until the old pod has ended.
  When a node dies during a deploy, its pod stays in deletion for its whole stop time (72 minutes),
  and no request is taken until then. When the node is surely switched off, the admin can end the
  wait: `deploy/staging/tool.sh kubectl -n ruum-deploy delete pod <old pod> --force --grace-period=0`.

### Observer (troubleshooting)

The separate ServiceAccount `ruum/observer` can get, list and watch pods, events (both APIs),
deployments, daemonsets, replicasets and jobs in `ruum`, `edge` and `ruum-deploy`. It can read pod
logs. It never sees Kubernetes Secrets or ConfigMaps, cannot exec, attach or port-forward, and
cannot add ephemeral containers, mint tokens or write anything. The platform step writes its
own `observer.kubeconfig` beside `deployer.kubeconfig` in `~/.config/ruum/staging` on the Mac
(or `RUUM_STAGING_WORK`), mode 0600. Use that file for troubleshooting through the admin tunnel;
keep it separate from deploy credentials. `ops/rbac-check.sh` checks its bindings and rules
statically and its permissions on the live cluster after each platform step.

### Going back past the previous release (the admin)

The controller refuses a request with `rollback: older`, and `deploy.sh --rollback-older` stops
on the Mac with the warning. Only the admin, with the admin kubeconfig, can run such a rollback:

1. Check every migration since the target (`git diff --name-only <target> <live> -- migrations/`)
   for a contract step (a dropped or renamed column or table) that the target still uses. If
   there is one, do not go back: revert on main and deploy the revert.
2. Read the two digests that `deploy.sh` printed for the target (or `ghcr.io/nemecec/ruum-server:<target>`
   and `ruum-edge:<target>` resolved by digest) and the live commit (`status.sh`).
3. Run `ops/deploy-chart.sh` in the controller's pod, with its ServiceAccount, the deploy lock and
   every check of the script (the tag, the provenance with `cosign`, the live release):
   `deploy/staging/tool.sh kubectl -n ruum-deploy exec deploy/deploy-controller -- env RUUM_DEPLOY_IN_CLUSTER=1 bash /opt/ruum/deploy/staging/ops/deploy-chart.sh <target> <server@sha256:...> <edge@sha256:...> --expect-deployed <live> --rollback-older --backup`.
   It prints the warning again. No request is written, so `status.sh` shows no request for it.
4. `bash deploy/staging/ops/smoke.sh`.

### Moving live staging to the deploy controller (once, the orchestrator)

The order keeps the live release serving at every step. Until step 6 passes, the deployer
kubeconfig stays on the person's Mac only (decision 0008-2).

1. Merge to main. Wait for `images.yml` to publish `ghcr.io/nemecec/ruum-deploy-controller:<sha>`
   (`gh run list -R nemecec/ruum-server --workflow images.yml --branch main`).
2. The package is new at GHCR: check that it is public, like `ruum-server` and `ruum-edge`
   (`curl -s "https://ghcr.io/token?scope=repository:nemecec/ruum-deploy-controller:pull&service=ghcr.io"`
   gives a token, and the manifest of the tag answers 200). If not, the person sets it to
   public once (GitHub, the package's settings, "Change visibility"). The cluster pulls it
   without credentials.
3. On the Mac, in the main checkout: `git pull` (HEAD is now the merge commit, which has the
   controller image).
4. `RUUM_STAGING_APPLY=yes deploy/staging/secrets-push.sh platform`: the platform step. It
   checks the controller image's provenance, adds the namespace `ruum-deploy`, the controller,
   its Roles, and the deployer's new Roles (the old deployer rights in `ruum`, `edge` and `data`
   go), waits for the controller, and runs `ops/rbac-check.sh live`. It stops when any answer is
   wrong. The live release keeps serving: nothing of `charts/ruum` changes in this step.
5. Check: `deploy/staging/status.sh` shows the controller `Running`.
6. `deploy/staging/deploy.sh <sha of main>`: the first deploy through the controller (a
   redeploy of the live commit is fine). It prints the controller's checks and output and ends
   with `deployed <sha>`, then the smoke checks.
7. Only now may the deployer kubeconfig leave the Mac (an agent or CI), if the person wants that.

Going back: run the platform step from a checkout before this change. It restores the old
deployer rights (Pods, Jobs, Leases, Backups). The controller's ServiceAccount, Roles,
RoleBindings, ResourceQuota and Deployment are templates of the `platform` Helm release, so
`helmfile sync` of that checkout deletes them. Only the namespace `ruum-deploy` (from
`k8s/manifests/namespaces.yaml`, which `kubectl apply` never prunes) and the request ConfigMaps
in it stay; delete them with `deploy/staging/tool.sh kubectl delete namespace ruum-deploy`.
`deploy.sh` of that checkout runs `deploy-chart.sh` on the Mac again. The deployer kubeconfig is
then operator-only again (README S-4 of that checkout).

### Moving an existing staging to the two database roles (once)

The deploy after this change runs the migration Job with `ruum/ruum-migrate-db`, so the platform
step must run first. The order keeps the live release serving at every step:

1. Merge to main. On the Mac, in the main checkout: `git pull`.
2. `deploy/staging/secrets-init.sh`: adds `STG_PG_RUUM_APP_PASSWORD` to `secrets.env` (prints
   the name only).
3. `RUUM_STAGING_APPLY=yes deploy/staging/secrets-push.sh platform`: the platform step. It adds
   the role `ruum_app` (CNPG), its grants, the Secret `ruum/ruum-migrate-db`, the deployer's
   Lease rights, and then switches `ruum/ruum-server-env` to `ruum_app`'s DSN. The live pods keep
   their environment until they restart; a pod that restarts now logs in as `ruum_app`, which has
   its rights already (the live release does no DDL while it serves).
4. Check: `deploy/staging/tool.sh kubectl -n data exec pg-1 -c postgres -- psql -d ruum -tAc
   "select has_table_privilege('ruum_app', '_sqlx_migrations', 'INSERT')"` prints `f` (use the
   primary's name if it is not `pg-1`).
5. `deploy/staging/deploy.sh <sha of main>`: the migration Job logs in as `ruum`, restricts
   `ruum_app` again, and the rollout starts pods with `ruum_app`'s DSN. This deploy records
   `previous` in `ruum-release` for the first time.
6. `deploy/staging/status.sh --checks` and the smoke checks (deploy.sh runs them).

Going back: a rollback after step 5 to the release before it uses this checkout's chart, so its
migration Job also logs in as `ruum` and its pods as `ruum_app`; it needs `--rollback-older` this
once (no `previous` was recorded before step 5), which the admin runs ("Going back past the
previous release"). To undo the role split itself, run the platform
step from a checkout before this change: it writes the owner's DSN back into `ruum-server-env`
(`ruum_app` and its grants stay, unused); then restart ruum-server
(`deploy/staging/tool.sh kubectl -n ruum rollout restart deployment/ruum-server`).

### NATS is gone (card O-NATS, once)

Events of apps run in Postgres, and no code ever used NATS. The first platform step with this
change uninstalls the helm release `nats/nats` and deletes its Secret (`ops/nats-remove.sh
workload`), before the platform chart drops the network policies of that namespace. The volume and
the namespace stay. When the release is good, look and then delete:

```sh
deploy/staging/tool.sh bash deploy/staging/ops/nats-remove.sh volume            # only the proof
deploy/staging/tool.sh bash deploy/staging/ops/nats-remove.sh volume --delete   # no way back
```

Keep the line `STG_NATS_RUUM_PASSWORD` in `secrets.env` until then: a platform step from an older
commit still needs it. After that, delete the line by hand.

## Capacity (N-1)

The sum of the memory requests must fit on two nodes, or a node upgrade hangs. Requests in the
charts: Postgres 2 x 512 MiB, Zitadel 192 MiB, ruum-server 2 x 128 MiB, SpiceDB 128 MiB, the registry 128 MiB,
operators about 210 MiB, edge 3 x 64 MiB, deploy controller 64 MiB, Mailpit 32 MiB, the app gateway 2 x 32 MiB,
the runtime API 2 x 32 MiB and the egress proxy 32 MiB: about 2.3 GiB plus the system
pods (sandboxes come on top, each with the runtime class overhead of 64 MiB),
against about 6.2 GiB allocatable on two cx23. `ops/check-capacity.sh` measures it on the live
cluster, for each node in turn: the pods that stay with the node (DaemonSets, static pods, pods with
data on its disk) do not need a place elsewhere. If it does not fit, set `NODE_COUNT=4` before the next
upgrade.

## Room for a build (card CAPACITY)

A build needs 550m CPU and 832 MiB free on one server (500m and 768 MiB, plus gVisor), an awake app takes 300m and
320 MiB. On 2026-12-31, with three apps awake, no server had both: stg-3 missed 6 MiB, stg-1 missed 90m.
The servers were not busy: each used about 0.4 to 0.6 of its 2 CPUs and had 1500 to 2100 MiB of memory available. The room was only reserved.

**The rule, and its test.** `tests/capacity.sh` (in CI) renders the charts, adds up all requests and proves:

- While nothing else runs, one build fits next to four awake apps, wherever the pods and the apps are.
- While one of these runs, a build fits while no server has more than two of the four awake apps: the nightly copy of the
  blobs (`blob-copy`, from 02:30 UTC, at most 4 hours), the migration step of a release, or one Helm release that rolls out, with
  all its extra pods at once. With three on one server a build can wait for the end of it, but it waits only 2 minutes.
- **Not proven, and the test prints a NOTE:** a rollout of `charts/ruum` during the nightly copy. So do not release then.

"Four awake apps" are four sandbox pods of the default size (250m and 256 MiB, plus gVisor). A job of an app is one more
such pod, and so is the second pod of an app while its new version starts. An app with a larger size counts for more.

**The rule holds on staging only after the hand steps below.** The test reads the numbers of this repository, not of the
cluster. `ops/check-capacity.sh` reads the cluster and prints a NOTE when coredns, flannel or kube-proxy asks for more.

Not in the sum: the short pods of the release checks and of the restore tests, the jobs of other people's charts (Zitadel's
setup), and a server that is down. When you raise a request, run the test. With `DATA_CLUSTER=on` it fails: that needs larger servers first.

**What was measured** (read only, 2026-12-31). "Peak" is the kernel's highest memory of the container since it started,
page cache included; "over" is that time. "CPU" is the mean over the same time, then the highest value between two readings about
20 seconds apart in a sample of 70 minutes.

What this does not show: the sample had one or two awake apps and no build, so there is no highest CPU of a build or a release.
The peaks and the means do include a build that passed at 18:52 and the three awake apps of that hour. The containers of
the last release were only 3 hours old and Zitadel 13, not a day; so they keep the larger margins. A request is a share and no
limit: with a free CPU, each of them can use more.

| Container | Over | CPU: mean, highest | Memory now, peak | Request before | Request now |
|---|---|---|---|---|---|
| flannel (each server) | 37 days | 0.1m, 1m | 14, 56 MiB | 100m, 50 MiB | **10m**, 50 MiB |
| kube-proxy (each server) | 37 days | 0.2m, 4m | 23, 90 MiB | 100m, 50 MiB | **20m**, 50 MiB |
| coredns (2) | 37 days | 1.6m, 3m | 24, 70 MiB | 100m, 70 MiB | **20m**, 70 MiB |
| CNPG operator | 8 days | 3.9m, 5m | 34, 47 MiB | 50m, 128 MiB | **20m, 64 MiB** |
| Barman Cloud plugin | 37 days | 1.1m, 2m | 18, 26 MiB | 10m, 48 MiB | 10m, **32 MiB** |
| cert-manager cainjector | 37 days | 0.9m, 2m | 21, 27 MiB | 10m, 48 MiB | 10m, **40 MiB** |
| Zitadel | 13 hours | 9.8m, 14m | 84, 106 MiB | 100m, 384 MiB | **50m, 192 MiB** |
| SpiceDB | 8 days | 1.1m, 6m | 60, 123 MiB | 50m, 128 MiB | **20m**, 128 MiB |
| ruum-server (2) | 3 hours | 6.7m, 19m | 18, 21 MiB | 100m, 200 MiB | **50m, 128 MiB** |
| app gateway (2) | 3 hours | 0.3m, 2m | 4, 5 MiB | 50m, 64 MiB | **20m, 32 MiB** |
| runtime API (2) | 3 hours | 0.2m, under 1m | 3, 4 MiB | 50m, 64 MiB | **20m, 32 MiB** |

ruum-server keeps 107 MiB above its peak because it holds the output of a build (up to 64 MiB) until the push.

These keep their requests, and why:

- **The network policy agent** uses 45 to 53m all the time, and it drops new connections when it is late (`--fail-open=false`).
- **Postgres, the API server, etcd.** The API server uses more memory than the 512 MiB it asks for (554 to 749 MiB, peak
  1395 MiB).
- **The controller manager** (256 MiB; the active one has a peak of 190 MiB, the other two 75 MiB): what the two do not use
  covers the API server beside them.
- **SpiceDB's memory** (peak 123 of 128 MiB), **the registry** (peak 353 MiB, highest CPU 36m), **the deploy controller** (peak 108 MiB),
  **the edge** (mean 44m, highest 56m of 50m CPU, so it has no spare).

No limit changed.

**The hand steps** (the orchestrator, once, after the release with the new charts is live). Not during a release and
not while a build runs. They were not tried on a live cluster yet (read from the code of Talos v1.14.5; the config passes
`talosctl validate`). Until step 5 is done, flannel, kube-proxy and coredns still ask for 100m, and the rule above does not hold in full.

1. For stg-3 (`10.20.1.13`), look at the change without applying it. It must show only the requests of the two documents, and
   it must not ask for a reboot:

   ```sh
   F='{"apiVersion":"v1alpha1","kind":"KubeFlannelCNIConfig","resources":{"requests":{"cpu":"10m","memory":"50Mi"}}}'
   K='{"apiVersion":"v1alpha1","kind":"KubeProxyConfig","resources":{"requests":{"cpu":"20m","memory":"50Mi"}}}'
   deploy/staging/tool.sh talosctl -n 10.20.1.13 patch mc --patch "$F" --patch "$K" --mode=no-reboot --dry-run
   ```

2. Apply it. No pod restarts: Talos does not update a DaemonSet that exists by itself. Check that the server is `Ready`:

   ```sh
   deploy/staging/tool.sh talosctl -n 10.20.1.13 patch mc --patch "$F" --patch "$K" --mode=no-reboot
   deploy/staging/tool.sh kubectl get nodes
   ```

3. Do steps 1 and 2 for stg-2 (`10.20.1.12`), then for stg-1 (`10.20.1.11`).
4. See what the sync of Talos's manifests would change, with the Kubernetes version of `versions.env` (the same one that runs).
   It must name only the DaemonSets `kube-flannel` and `kube-proxy`, with only their requests. **Stop when it names
   anything else, or a deletion**:

   ```sh
   deploy/staging/tool.sh talosctl -n 10.20.1.11 upgrade-k8s --to 1.37.2 --dry-run
   ```

5. Do it. The version is the same, so no other part restarts. Each DaemonSet replaces its pod on one server and goes on when
   that pod is ready. Open connections stay: the routes and the rules are in the kernel. At its end the script sets the
   requests of coredns (`COREDNS_REQUESTS` in `versions.env`): Talos has no setting for them and puts its own 100m back at
   every run. Its check at the start still prints the three NOTE lines.

   ```sh
   deploy/staging/tool.sh bash deploy/staging/ops/upgrade-k8s.sh
   deploy/staging/tool.sh kubectl -n kube-system rollout status ds/kube-flannel
   deploy/staging/tool.sh kubectl -n kube-system rollout status ds/kube-proxy
   ```

6. Check: `deploy/staging/tool.sh bash deploy/staging/ops/check-capacity.sh` prints no NOTE, and `status.sh --checks` passes.
7. Bring the OpenTofu state to the same config. The plan must show an update in place of the three machine configs
   and nothing else:

   ```sh
   deploy/staging/up.sh
   RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply --infra-only
   ```

**The way back.** Set `COREDNS_REQUESTS=cpu=100m,memory=70Mi` in `versions.env`. Then steps 1 to 5 with the requests of before
(`"cpu":"100m","memory":"50Mi"` in both patches): one server after the other, then the sync, which also sets coredns. Then revert
the lines in `talos/patches/cluster.yaml` and `versions.env` on main and do step 7. For the charts: the values of before, and a release.

**An open question for the owner (nothing of it is built).** When no server has room, may Ruum put a preview of the same
space to sleep? Today the build waits 2 minutes (`KUBE_SCHEDULE_WAIT`) and ends with "not enough resources, try again in
a few minutes". An app sleeps 15 minutes after its last use, so "a few minutes" is often too early.

- **What it would do.** After 20 seconds without room, Ruum picks a preview of the same space that nobody used for 2
  minutes: no open request, no WebSocket, no job, no change of its database. The one with the oldest use goes first. It
  goes to sleep on the normal way and wakes at its next request. At most two for one build.
- **What it would never do.** Touch a live app, an app of another space, or a preview that somebody has open.
- **What the person sees.** While waiting: "Waiting for room to build." After it: "The preview of <app> went to sleep to make
  room. It wakes when somebody opens it." When it did not help: "There is no room to build now. Apps that nobody uses
  go to sleep after 15 minutes; try again then."
- **What it costs.** What a preview keeps only in memory is lost, as with every sleep. A person can see by the message
  that a preview exists; so the name appears only for those who may see that app.
- **To decide.** (1) May Ruum do this at all? Recommended: yes, for previews only. (2) Also for a preview of another person in the
  same space? Recommended: yes, with the message. (3) The waiting time: recommended 5 minutes in place of 2, because a
  rollout and an app that ends both give room in that time; the build slot is taken for as long.
- On servers with more memory (question 69) this is needed less often, but the rule stays useful.

## The data cluster (card DATA-STG): customer databases

`DATA_CLUSTER` in `versions.env` is the one switch. It is `off`: `createDatabase` answers `422` and nothing
below exists. With `on` the platform step makes, in the namespace `ruum-data`:

- **`data`**, a CloudNativePG cluster with one instance, apart from the platform's `data/pg` in everything: the
  image `ruum-postgres-data` (Postgres with PostGIS and pgvector), a volume of its own on `DATA_NODE`, a CA of
  its own, no superuser password. Its log holds no statement and no error of a customer.
- **`data-pooler`**, PgBouncer, the only way from a sandbox to a database (`docs/STEP3.md` "How an app runs"
  rule 2). An app logs in as its own role with its short-lived password; the pooler asks Postgres at every
  login whether that password still holds. `charts/platform/files/pgbouncer.ini` says how.
- the roles, with the set-up script of the laptop stack (`deploy/dev/postgres-data/initdb/10-ruum-data.sh`), and
  a check of what must be closed (`k8s/sql/ruum-data-check.sql`);
- last, the Secrets `ruum/ruum-data-cluster` and `ruum/data-ca`, which turn the databases of ruum-server on. The
  step ends before them when a part is not right: no volume, no checked image, no archived WAL.

TLS is `verify-full` on every way. A sandbox gets the pooler as `db.ruum.internal` in its `/etc/hosts` and the
CA as a file, both named in the URL of its binding.

### Does it fit? (measured 2026-12-23, read only)

| | The three cx23 nodes | The data cluster | Fits |
|---|---|---|---|
| CPU requests | 0.95 to 1.05 of 1.95 per node | 0.12 | yes |
| Memory requests | 1684, 2366 and 2036 of 3190 MiB | 800 MiB | on stg-3 (354 MiB left there) |
| One node away | at most 4848 of 6381 MiB to place | 5648 MiB | yes (`ops/check-capacity.sh`) |
| `/var` (images, logs) | 3.1, 3.2 and 5.1 GB free; eviction at 2.2 GB | about 1.3 GB for the image | on stg-3 only (backlog O-85; "Room on the nodes' disks") |
| Disk for data | one partition of 22 GB per node, without a limit per volume | 20 GB | **no** |

local-path gives a volume no size limit, and on stg-2 and stg-3 its partition holds the platform's Postgres. A
customer's import could fill it and stop the platform. So customer data needs a disk of its own:

- **A Hetzner volume of 20 GB on stg-3: EUR 1.42 a month** (EUR 0.0709 per GB, VAT included). Staging then costs
  about EUR 40 of the EUR 50. This is what the code does. It is **the owner's decision**, because it costs.
- A fourth node instead: a cx23 (EUR 7.43 with its address) could not be ordered on 2026-12-23 (Hetzner's price page
  showed every cost-optimized type as unavailable). A cpx22 is EUR 24.79 and breaks the budget.

With the data cluster on stg-3 a node22 build (832 MiB) does not always find room next to four awake apps, also after
card CAPACITY: `tests/capacity.sh` then fails ("Room for a build"). So larger servers come first (question 69). A second instance (a replica) needs a
second volume and more memory than the nodes have: while stg-3 is down, the databases are down.

### Turning it on (the orchestrator, after the owner's yes to the volume)

The whole order, with what must be true before, what is checked after each step and the way back, is in
`docs/STEP3.md`, "Switching the data cluster on". These are its commands:

1. The live release and the one before it contain this code, with `DATA_CLUSTER=off`. The platform step checks it by
   a label of the images: a rollback then always goes to a server that knows the pooler. While it is on, do
   not go back further (`--rollback-older`): an older server starts no app that has a database. `images.yml` published `ghcr.io/nemecec/ruum-postgres-data`; the
   person makes the package public once (like the other images).
2. `deploy/staging/secrets-init.sh` (it makes `STG_PG_DATA_DBHOST_PASSWORD` and `STG_PG_DATA_POOLER_PASSWORD`).
3. In a commit on main: `DATA_CLUSTER=on` and `DATA_POSTGRES_IMAGE=ghcr.io/nemecec/ruum-postgres-data@sha256:...`.
4. `deploy/staging/up.sh`: the plan shows one new volume and a changed machine config of stg-3, nothing else.
   Then `RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply`. It attaches the volume, Talos mounts it at
   `/var/mnt/ruum-data` (no reboot), and the platform step makes the cluster and restarts ruum-server.
   Check: `tool.sh talosctl -n <stg-3> get volumestatus u-ruum-data` says `ready` and `/dev/sdb1`.
5. `CHECK_BACKUP_CLUSTER=ruum-data/data`: `tool.sh env CHECK_BACKUP_CLUSTER=ruum-data/data bash
   deploy/staging/ops/check-backup.sh` (a whole base backup).
6. `deploy/staging/status.sh --netpol` and `--checks`: both have a part for the data cluster.
7. The test app and the restore test (below).

**Off again**: `DATA_CLUSTER=off` and the platform step. ruum-server has no databases then, and the pooler goes; the
cluster, its network policies, its backups and the volume stay (`helm.sh/resource-policy: keep`), and `up.sh` refuses a plan that would delete
the volume. To remove them for good is a decision of its own: `kubectl -n ruum-data delete cluster data`, the
PersistentVolume `ruum-data-1`, then the volume with `check-plan.sh --allow-delete`.

### The test app (the person, about 10 minutes; then the orchestrator)

1. In a test space make a Postgres database `datastg-db` and, in the folder `datastg-app`, an app from
   `deploy/staging/testapps/node22-db` (create). Its preview runs the migration on a branch with masked data
   (migrate, branch). Publish it (publish). Make a second database, so that the wall between two is tried.
2. `tool.sh bash deploy/staging/ops/data-app-check.sh --app <app ID>`: the app reads its rows, reaches nothing
   that it must not, cannot take the server's memory, and its preview has pseudonyms only.
3. The restore: make a restore point of `datastg-db`; run the check with `--delete-rows` (it prints N); restore
   the database in place in the web UI; run it with `--expect-rows N`.

### Backups

As the platform cluster: WAL all the time and a base backup each night, to the bucket with the compliance lock,
under `data-<generation>`. Once a month `tool.sh bash deploy/staging/ops/restore-test-data.sh` restores the newest
backup into a temporary cluster and compares every customer's tables with the live ones (all rows, inside the
pods: `ops/table-digest.sh`). One run at a time (the Lease `ruum-data/data-restore-test`); a run deletes only its
own cluster. The status check counts a passed test only for the generation of now. `up.sh --apply --restore-from <generation>` restores both clusters, each to its own
newest state. It needs a backup of the data cluster under that generation: when the switch was off then, the data
cluster does not become Ready. Restore such a generation with `DATA_CLUSTER=off`.

### Limits (provisional, with the measurement)

| Limit | Value | Why |
|---|---|---|
| Private memory of one Postgres process | 128 MiB (`RLIMIT_DATA`, backlog T-401) | `create extension postgis` needs over 96 and at most 102 MiB. A session over it gets "out of memory"; the server goes on. |
| Memory of the cluster | 1 GiB | It holds 8 sessions that all use their whole limit (`scripts/pooler_check.sh --memory`); one app has at most 5. More does not fit on a cx23 (backlog DS-6). |
| Connections of an app role, and of its pool | 5 | `PostgresConfig::app_connection_limit`; more clients wait up to 30 s. |
| App roles of one space | 4 (`RUUM_DATA_APP_TENANT_SHARE=20`) | One app with two databases, or one with a live and two preview roles. All apps together have 50 of the 100 connections. |
| Clients of the pooler | 500, and 25 per app role | Not measured. |

`scripts/pooler_check.sh` tests the image, the set-up, the pooler and the test app in containers (CI runs it);
`tests/data-cluster.sh` tests the scripts.

## Connection budget of the platform cluster (backlog T-327)

The CNPG cluster `pg` has `max_connections` 100 (`charts/platform/templates/cnpg.yaml`); Postgres
keeps 3 of them for superusers (`superuser_reserved_connections`, the default), which CNPG's
instance manager and the backup plugin use. The roles share the other 97. Every pool but one is
lazy: it opens a connection only when a request needs one, and the side pools of the server close
idle connections after 60 s. The gateway opens the report store's 4 connections at its start and
keeps them (card GATEWAY-LOAD), so 8 are always in use, and 12 during a rollout. "Pods"
counts a rollout too: the replicas plus `maxSurge` 1 of the Deployment.
`tests/connection-budget.sh` reads every number of this table from the charts and the code and
fails when one changes without this table (run it at every pool or replica change).

| Role | Who | Pods | Main pool per pod | Side pools per pod | Worst case | Role limit |
|---|---|---|---|---|---|---|
| `ruum_gateway` | ruum-gateway | 3 | 8 | 5 | 39 | 40 |
| `ruum_app` | ruum-server | 3 | 10 | 40 | 150 | none |
| `ruum` | the migration Job | 1 | 2 | 0 | 2 | none |
| `zitadel` | Zitadel | 2 | 10 | 0 | 20 | none |
| `spicedb` | SpiceDB | 2 | 30 | 0 | 60 | none |

- `ruum_gateway`: the host lookups (8, `crates/ruum-gateway/src/main.rs`), the report store's own
  pool (4, `REPORT_POOL_SIZE`, the shared report state, card GW-SHARED) and the visit store's own
  pool (1, `VISIT_POOL_SIZE`, the shared visit map, card REPORT-5; its own pool since Kimi's final
  re-check of run 39, so the visit map never takes the report state's connections). The role's
  `connectionLimit` 40 covers two replicas and a surge pod.
- `ruum_app`: the core pool (`RUUM_DB_MAX_CONNECTIONS`, 10 by default; the chart does not set it)
  and six lazy side pools of the core: the plan-limit holds (8, `LIMIT_LOCK_CONNECTIONS`), the
  error-group admission (8, `ADMISSION_CONNECTIONS`), the site locks (8, `SITE_LOCK_CONNECTIONS`),
  the live switch (4, `LIVE_SWITCH_CONNECTIONS`), the migration locks of databases (8,
  `LOCK_CONNECTIONS`; missing here until run 47) and the held release records (4,
  `RUN_HOLD_CONNECTIONS`, card PUBLISH-2: as many as live switches, never fewer).
- `ruum`: the migration Job of a release (`RUUM_DB_MAX_CONNECTIONS` 2, `migrate-job.yaml`).
- `zitadel`: `MaxOpenConns` 10, Zitadel's default (v4.19.5, `ZITADEL_DATABASE_POSTGRES_MAXOPENCONNS`
  is not set); one replica.
- `spicedb`: SpiceDB's default read pool (20) and write pool (10) (v1.56.2, the
  `SPICEDB_DATASTORE_CONN_POOL_*` settings are not set); one replica.

**Steady state** (no rollout, every main pool full): 2 x 13 + 2 x 10 + 10 + 30 = 86 of 97. A
release of the ruum chart with every main pool full: 3 x 13 + 3 x 10 + 2 + 10 + 30 = 111, and the
server's side pools can add up to 3 x 40 = 120 more. So the worst case does not fit: the budget
counts on lazy pools and a short rollout. Only the gateway's role has a limit. When the cluster
is out of connections, a new connection of any role fails ("too many clients"), Zitadel and
SpiceDB included. Backlog row (ops owner): limit `ruum_app` and pin SpiceDB's pools, or raise
`max_connections` with a measured memory budget (limits come from measurements).

## The app runtime (card I-6)

Milestone M2 on staging: apps are served at `<app>.<tenant slug>.apps.staging.ruumapps.net`
(previews `<short id>--<app>.<tenant slug>.apps.staging.ruumapps.net`).

- **gVisor on the nodes.** `talos/schematic.yaml` adds the Talos system extension
  `siderolabs/gvisor`; `TALOS_SCHEMATIC` in `versions.env` is that file's SHA-256 (Image
  Factory's ID; `tests/run.sh` checks it), and the installer image and the snapshot follow it.
  Running nodes get it only through `ops/upgrade-talos.sh` (one node at a time; a node is
  current when it runs `TALOS_VERSION` with that schematic and every extension of the file).
  New nodes boot the snapshot labelled `schematic=<first 32 hex>`; `tofu` never replaces a
  running node for a new snapshot. The runtime class `gvisor` (handler `runsc`,
  `k8s/manifests/runtimeclass.yaml`) is applied by the platform step only after
  `ops/gvisor-check.sh --class-only` found the extension on every node; at its end the step
  runs a pod of that class and a control pod on every node (`ops/gvisor-check.sh`): the control
  must see the node's kernel and the gVisor pod must not.
- **The gateway and the egress proxy** (`charts/ruum` `gateway.yaml`, `egress.yaml`) run from
  `ghcr.io/nemecec/ruum-gateway` and `ruum-egress`, built, scanned and attested by `images.yml`
  with the other images. `ops/deploy-chart.sh` takes them from the tag `<commit>` and checks
  their provenance and their revision label like the server's. One image without the other
  stops the deploy, and so does a registry or network error of either lookup. A commit without
  both images (older than I-6, or the packages are private) deploys without the app runtime only
  when the live release has none, or on `deploy.sh --rollback`: otherwise helm would delete the
  running gateway and egress proxy (review of I-6, 2). The gateway: two replicas,
  `RUUM_GATEWAY_*` settings from the chart, its database role `ruum_gateway` (it may only execute
  the narrow lookups and the `ruum_gateway_report_*` functions of the shared report state,
  migration 0045, card GW-SHARED; `k8s/sql/ruum-gateway-grants.sql` fails the platform step when
  it can do more) and the user-token key as a file (`STG_GATEWAY_TOKEN_KEY`). It holds **no object
  store key** (decision 0008-4): ruum-server writes static app files into a bucket of their own,
  `ruum-staging-static-768usm` (`tofu/cluster`, `RUUM_STATIC_S3_BUCKET`), and for each request
  signs a link that reads one file object for one minute; the gateway fetches the bytes with it
  on 443. ruum-server signs only for a deployment that serves now and is static. Hetzner keys
  cannot be limited to one bucket or to reads, so a read-only gateway key would need Garage as
  well; signed links need no extra service. ruum-server copies site objects that an earlier
  release wrote into the blob bucket over to the static bucket (each sweep, every 5 minutes; until
  a site is copied, its links point into the blob bucket). The copies in the blob bucket stay in
  this release, so `deploy.sh --rollback` to the earlier release finds every site it wrote; a
  later release deletes them (backlog I6-3D-3; `RUUM_STATIC_DELETE_LEGACY`, off: `docs/STEP3.md`,
  "Old versions make room"). The static bucket has no copy job:
  every site can be built again from its deployment archive in the blob bucket. The egress proxy: one replica, CONNECT on 443, `EGRESS_DENY` from the Hetzner API
  (the cluster ranges and every public address of staging and of the build server, ConfigMap
  `ruum/ruum-egress-deny`; the platform step stops when an API answer fails or misses a node, the
  load balancer or the build server, and restarts the proxy when the list changed), its control
  socket inside the pod.
- **Network policy** (`charts/platform` `networkpolicies.yaml`): nothing reaches the gateway but
  the edge (8494); the gateway reaches only ruum-server's internal listener (8493), Postgres,
  the sandboxes, DNS and public addresses on 443 (the static bucket, through the signed links); sandboxes in `ruum-apps` get
  ingress only from the gateway and egress only to the egress proxy (3128: no DNS, no other
  pod, no metadata address); only `ruum-apps` reaches the egress proxy, which reaches DNS and
  public addresses on 443. "Public" excludes the private and special-use ranges that
  `crates/ruum-egress/src/addr.rs` refuses (IPv6: global unicast `2000::/3` only).
  `status.sh --netpol` probes each path, a sandbox of the runtime class gvisor included.
- **The policy agent** (`k8s/manifests/kube-network-policies.yaml`) runs with `--fail-open=false`
  (card SBX-2, finding S-4). It decides new flows in userspace, over one queue per node. With its
  default, packets pass unchecked when the queue is full. The price of `false`: while the agent of a
  node starts (its caches took 31 s on staging), new connections of pods with a policy on that node
  fail; open connections go on. The first platform step with this change restarts the agents, one
  node at a time. `status.sh --netpol` checks the running agent of every node.
- **After the rollout of card SBX-2**: a sandbox that ran before it keeps its old supervisor, which
  sets no file size limit (finding S-1), until its run ends; a busy app may never scale to zero.
  List the pods of `ruum-apps` whose supervisor image is not the release's and end them; until then
  S-1 is not closed on the cluster.
- **The edge and DNS.** The site `*.*.apps.staging.ruumapps.net` goes to the gateway with
  on-demand TLS and no HSTS; ruum-server's `ask` endpoint answers 200 only for a host that can
  serve (`ruum_api::internal`): the live host of an app with a live deployment that is not in
  the trash, or the preview host whose short ID is a pending, running or ready preview of that
  app. It shares the hourly limit with the content hosts, checks an allowed name again after
  10 minutes, remembers a refused name for a minute and runs at most 8 lookups at a time. `tofu/cluster/dns.tf`: `*.apps.staging` A, AAAA and CAA.
  `RUUM_APPS_DOMAIN` is the same in ruum-server and the gateway (the app addresses, the sign-in
  redirect to an app origin).
- **Smoke checks** (`ops/smoke-apps.sh`, in `status.sh --checks`): DNS, no certificate for an
  unknown app host, and for the hosts in `STG_SMOKE_STATIC_HOST` (and, later,
  `STG_SMOKE_NODE22_HOST`) a certificate, no HSTS, and the gateway's sign-in chain to the
  platform. The page behind the sign-in is the person's browser check.

**Staging apps of different tenants are not separate sites yet** (backlog I6-11). Browsers
group origins into sites by the Public Suffix List. `ruumapps.net` is not on it, so every app
origin under `apps.staging.ruumapps.net` (and the content hosts under
`content.staging.ruumapps.net`) is one site, `ruumapps.net`. One tenant's app can set a cookie
for `.apps.staging.ruumapps.net` or `.ruumapps.net` that other tenants' apps and the content
hosts receive, and per-site reputation (Safe Browsing) crosses tenants. The gateway's
`__Host-` cookies and the platform sign-in are not affected; tenant apps' own cookies are. The
PSL entry of decision 0006 E-1 (`*.ruumapps.net`) is not enough for staging: it makes
`apps.staging.ruumapps.net` one site. Do not put anything on staging apps that needs the
separation.

**Not on staging yet** (backlog I6-2 to I6-6): node22 deploys (built by card I6-13, off on
staging: the server has no builder, so the pipeline refuses `runtime: node22` with
`runtime_not_ready` and the node22 smoke check prints BLOCKED; "node22 apps on staging" below
turns on the Kubernetes builder and the cluster registry); the database pooler, the telemetry listeners, the
key set of user tokens for apps (P-97).

### The runtime driver (backlog I6-1, I6-20, S-89)

ruum-server starts app sandboxes as pods with `RUUM_RUNTIME_DRIVER=kubernetes`
(`crates/ruum-runtime` `src/kube`, the same trait, spec and limits as the Docker driver of the
laptop; its README "Kubernetes driver" lists every API call). **On, on staging, since 2026-11-29**
(decision 0008-5): `charts/ruum` sets it only with the app runtime and `runtime.kubernetes=true`
(the default since then), and then
it also needs `runtime.supervisorImage` (by digest; `ops/deploy-chart.sh` pins the image of the
deployed commit, backlog I620-1) and a launch channel: `runtime.supervisorNetwork: tls` (the
default, backlog I620-2) or `encrypted` with `runtime.nodeNetworkEncrypted=true`, or the chart
refuses to render.

- **The pod of a run** (`ruum-i-<instance>-<run>` in `ruum-apps`): `runtimeClassName: gvisor`,
  the ServiceAccount `ruum-sandbox` (no rights) with one projected token of the audience
  `ruum-supervisor` (600 s), no host namespace, user 10001, read-only root, `drop: [ALL]`, no
  privilege escalation, `RuntimeDefault` seccomp, CPU and memory limits (requests = limits), a
  memory-backed `/tmp` of the disk limit, no DNS (`/etc/hosts` lines for the routes),
  `restartPolicy: Never`, `activeDeadlineSeconds` for a job. The init container
  `ruum-supervisor` copies the sandbox supervisor into a memory volume, which the app container
  mounts read-only and runs as its first process (`docs/STEP3.md` "The sandbox supervisor"):
  the supervisor fetches the secret values once from the server's supervisor listener and
  redacts the app's output before the kubelet writes it. The driver reads the stored pod back
  and deletes it when any setting differs.
- **The record**: a ConfigMap `ruum-i-<instance>` holds the instance's state (every server
  replica answers for every instance, also after a restart) and its values **sealed** under the
  record key (Secret `ruum/ruum-runtime-record-key`, mounted only into the server pods), with the
  `uid` of the pod a server process made for the run. No Secret in `ruum-apps`.
- **Its rights** (`charts/platform` `runtime-rbac.yaml`): the ServiceAccount `ruum/ruum-server`
  with a Role in `ruum-apps`: pods (create, get, list, delete), `pods/log` (get), ConfigMaps
  (create, get, list, update, delete); and one ClusterRole rule: `tokenreviews` (create). No verb
  on Secrets, no exec, attach or port-forward, no token request, no RBAC change. The server pod
  mounts the account's token only as a projected volume (one hour) for the API server.
  `ops/rbac-check.sh live` checks each right and each refusal (also every Secret verb, a no-op
  patch of a Secret, and that `ruum-apps/ruum-sandbox` has no right).
- **Admission** (`k8s/manifests/apps-admission.yaml`): every pod in `ruum-apps` must have the
  supervisor's shape (gVisor, the account `ruum-sandbox`, only `emptyDir` volumes and the
  supervisor's projected token, no `valueFrom` or `envFrom`, at most the init container
  `ruum-supervisor`, a read-only supervisor volume, the termination message from its file), and
  no Secret is admitted in `ruum-apps`. `ops/gvisor-check.sh` proves the rules with server-side
  dry runs and a positive control.
- **The supervisor listener**: port 8091 of each server pod, the Service `ruum/ruum-supervisor`;
  `charts/platform` `networkpolicies.yaml` lets only `ruum-apps` reach it, and the sandboxes reach
  only it and the egress proxy. TLS 1.3 (backlog I620-2): every server replica derives the same
  Ed25519 key and self-signed certificate from the record key, and the driver puts the
  certificate's SHA-256 into each pod's command (`--server-pin`), so the supervisor talks only to
  a holder of the record key; no node network change is needed. Each request costs at most one
  `TokenReview` after cheap checks (the token reads as the sandbox account's projected token of
  a pod that exists at the caller's address), and the reviews are bounded per address (6 a
  minute), per tenant (16 a second, a burst of 32) and for all sandboxes together (128 a second,
  a burst of 256; backlog I620-12, sized for the instance caps). Whole requests are bounded per
  tenant and in all too (backlog I620-17).
- **The launch ledger** (backlog I620-9): the generation mark of each sealed record and the pods
  that took their launch data live in the platform database (`runtime_seal_marks`,
  `runtime_launches`, migration 0018), shared by both server replicas; a seal put back into a
  ConfigMap opens no second launch on any replica.
- **Not yet**: no registry on staging (`runtime.registry` empty: every app image is
  `image_not_found`; the cluster registry of card I6-13 is off, "node22 apps on staging" below), logs are read only
  by the replica that started the instance, and stdout and
  stderr come as one stream unless the API server has the feature gate
  `PodLogsQuerySplitStreams` (`runtime.splitLogStreams`).

#### Turning the Kubernetes runtime driver on

The binding that S-89 asked for exists (card I6-20), and the gate rows of card I620-G are built
(I620-1 the published supervisor image, I620-2 TLS on the launch channel, I620-3 the gVisor
proofs, I620-9 the shared launch ledger, I620-12 the bound on TokenReviews, I6-19 the kubelet
PID limit; T-85 and I620-13 before them). Card I620-R built the last driver rows (I620-16 the
first seal binds the record as made, I620-8 a pod that its seal does not name is ended, I620-10
the platform PriorityClass setting, I620-14 a clear error for a record too large for its
ConfigMap, I620-11 parked Docker rings, and the start deadline of I6-21). The driver stays off
until the person decides (decision 0008-5). Each step stops on the first error; the live release
keeps serving.

The person:

1. Decide to turn it on: a line in `docs/decisions/0008-person-decisions-2026-11-13.md` item 5
   (or a new decision), after reading `docs/STEP3.md` "The sandbox supervisor" (threat model,
   known limits) and decision 0006 I. The open rows that stay accepted while only test values
   run: `docs/backlog/2026-11-26-i620.md` "Open after card I620-R" (I620-4, I620-5, I620-7 and
   the person's I620-6 and I620-15, both a hostile app's harm to its own run only).
2. GitHub, once, after the first `images.yml` run on main that publishes it: the package
   `ruum-supervisor` public (Your profile, Packages, `ruum-supervisor`, Package settings, "Change
   visibility", Public), like `ruum-gateway`. Until then `ops/deploy-chart.sh` finds no
   supervisor image, `runtime.supervisorImage` stays empty and the chart refuses the driver.
3. Delete any Secret left in `ruum-apps` by an older release: `deploy/staging/tool.sh kubectl -n
   ruum-apps get secrets` must answer "No resources found"; otherwise `deploy/staging/tool.sh
   kubectl -n ruum-apps delete secret <name>` for each (the policy does not check existing
   objects).

The orchestrator (the platform first, then the checks, then the switch):

4. **The release with the gate**: deploy a commit of main that holds cards I620-G and I620-R
   (`deploy/staging/deploy.sh <sha>`; no migration of its own in I620-R). Its migration step adds `runtime_seal_marks` and
   `runtime_launches` (expand only); its `images.yml` run published
   `ghcr.io/nemecec/ruum-supervisor:<sha>` with provenance (the Digest line of the run's summary,
   `GH_TOKEN=$(gh auth token --user nemecec) gh run view <run id> --repo nemecec/ruum-server`).
   Check: `deploy/staging/tool.sh kubectl -n ruum get configmap ruum-release -o
   jsonpath='{.data.commit}'` answers that sha.
5. **I6-19, the kubelet PID limit**: `deploy/staging/up.sh` (read-only plan) shows
   `talos_machine_configuration_apply.node["stg-1"]` to `["stg-3"]` changed in place (the
   `KubeletConfig` document with `podPidsLimit: 4096`, `talos/patches/cluster.yaml`) and nothing
   else; then `RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply` through the admin tunnel.
   `deploy/staging/tests/talos-validate.sh` passed in CI for that commit.
6. **The record key**: `deploy/staging/secrets-init.sh` (adds `STG_RUUM_RUNTIME_RECORD_KEY`, 64
   hexadecimal characters; a name that is present is never changed), then
   `RUUM_STAGING_APPLY=yes deploy/staging/secrets-push.sh platform`. This step also applies the
   admission policy, the ClusterRole `ruum-runtime-tokenreview`, the ServiceAccount
   `ruum-apps/ruum-sandbox` and the network policies, and runs `ops/rbac-check.sh live`. The
   record key also derives the supervisor listener's TLS key (I620-2): no other secret.
7. **Live checks** before the switch, all on the deployed commit:
   - `deploy/staging/tool.sh bash deploy/staging/ops/gvisor-check.sh --supervisor-image
     ghcr.io/nemecec/ruum-supervisor@sha256:<digest of step 4>`: every line `PASS`, among them
     "ruum-apps refuses a pod that mounts a Secret", "a restricted gVisor pod in the shape of the
     sandbox supervisor passes the admission rules (the positive control)", "ruum-apps refuses a
     Secret named for an instance (Opaque)", "stg-N: the kubelet limits every pod to 4096 PIDs
     (I6-19)" for every node, and the supervisor's own (I620-3): "the supervisor check pod in the
     driver's shape passes the admission rules (dry run)", "the supervisor redacts the app's
     output before the kubelet's log (the CRI canary)", three "under gVisor the app is refused
     /proc/1 (...)", "under gVisor RLIMIT_NPROC bounds the app's processes" and "... threads",
     and the signal line (on gVisor: "the app's SIGKILL to PID 1 ended the whole sandbox ...").
     The same checks passed on the build server under runsc
     (`RUUM_RUNTIME_DRIVER=runsc cargo test -p ruum-runtime --test supervisor_sandbox`).
   - **The pod read-back** (review of I6-20): the same run ends with "the API server stores the
     driver's sample pod as committed, ...". The committed answer
     (`k8s/sandbox-sample-pod.stored.json`) is the live capture of I6-16 with the command of the
     TLS launch channel (`https://`, `--server-pin`), which the API server stores as sent. When
     the line fails, the check wrote the API server's answer to
     `~/.config/ruum/staging/sandbox-sample-pod.stored.json`: copy it to
     `deploy/staging/k8s/sandbox-sample-pod.stored.json` in a card; CI's test
     `the_api_servers_answer_to_the_sample_pod_passes_the_read_back` (crates/ruum-runtime
     `tests/kube.rs`) must pass with it (a default the driver's check does not know: fix
     `pod::verify` first, its exact value only). Then run the check again. The driver is not
     turned on before every line passes.
   - `deploy/staging/tool.sh bash deploy/staging/ops/rbac-check.sh live` ends with "... the
     runtime driver has its sandbox rights in ruum-apps and TokenReviews only and no verb on
     Secrets ...; the sandbox account has none".
   - `deploy/staging/tool.sh kubectl -n ruum get secret ruum-runtime-record-key -o name` answers
     the Secret (never print its data).
   - **No cluster-wide default PriorityClass** (backlog I620-10): `deploy/staging/tool.sh kubectl
     get priorityclass -o custom-columns=NAME:.metadata.name,DEFAULT:.globalDefault` shows `true`
     for no class (the system classes show `<none>` or `false`). With one, the Priority admission
     plugin writes it into every sandbox pod and the driver's read-back refuses each (fails
     closed; the pod read-back line of step 7 fails the same way). Then stop: a card adds a class
     for the sandboxes (value and preemption policy) and the chart's
     `RUUM_KUBE_PRIORITY_CLASS`, `RUUM_KUBE_PRIORITY_VALUE` and `RUUM_KUBE_PREEMPTION_POLICY`
     with exactly the class's values.
8. **The switch**: in a change of the chart values (`charts/ruum/values.yaml`, a card, after the
   person's line of step 1), `runtime.kubernetes: true` (`runtime.supervisorNetwork` stays `tls`;
   `runtime.supervisorImage` comes from `ops/deploy-chart.sh`). Merge it to main, then in this
   order (Kimi, run 17, finding 5):
   1. Wait for the `images.yml` run of the switch commit on main: it publishes
      `ghcr.io/nemecec/ruum-supervisor:<switch sha>` with provenance. Note its Digest line (as in
      step 4). This is the image the switch deploys, not the one of step 4.
   2. The platform step from a checkout of the switch commit (`git checkout <switch sha>`, then
      `RUUM_STAGING_APPLY=yes deploy/staging/secrets-push.sh platform`). The deploy controller
      runs its own chart ("The chart is the controller's"): without this step the switch does
      not reach staging and the driver stays off. Its gVisor check (`ops/gvisor-check.sh
      --from-release`) prints `SKIP` for the supervisor, since the live release still has the
      driver off.
   3. Step 7's live checks again, the supervisor's with the digest of step 8.1:
      `deploy/staging/tool.sh bash deploy/staging/ops/gvisor-check.sh --supervisor-image
      ghcr.io/nemecec/ruum-supervisor@sha256:<digest of step 8.1>`, every line `PASS`.
   4. `deploy/staging/deploy.sh <switch sha>`. `ops/deploy-chart.sh` resolves the supervisor of
      that commit: the digest of step 8.1, which step 8.3 checked.
9. **Checks after the deploy**:
   - `deploy/staging/tool.sh kubectl -n ruum logs deploy/ruum-server | grep -E 'runtime driver|supervisor listener|the sweep|seal ledger'`:
     per pod one line `runtime driver: Kubernetes (backlog I6-1)` and one `supervisor listener
     (sandboxes only) listening` with `tls=true`, the expected warnings (no
     registry; no egress control listener while `egress.control` is false), and no `the sweep cannot list the instance records` and no `the seal
     ledger failed`.
   - `deploy/staging/tool.sh kubectl -n ruum get service ruum-supervisor` shows port 8091.
   - `deploy/staging/tool.sh kubectl -n ruum get deploy ruum-server -o yaml | grep -A1 -E
     'RUUM_KUBE_SUPERVISOR_(NETWORK|IMAGE)'` shows `tls` and the supervisor's digest of step 8.1
     (the one step 8.3 checked). From now on every platform step runs the supervisor check with
     the live release's image (`--from-release`).
   - `deploy/staging/status.sh --checks`: as before; the node22 line stays `BLOCKED` until "node22
     apps on staging" below.
10. **The first sandbox** (card SBX-1; once a registry and node22 deploys exist; only test values
    until the person says otherwise). The test app is `deploy/staging/testapps/node22-secret`
    (node22, no dependency): its start prints the app secret `SBX1_TEST_SECRET` on stdout and
    stderr, it answers `/healthz`, and `/proc1` tries to write to `/proc/1/fd/1` and answers the
    result. The secret must hold only the fixed fake test value `ruum-sbx1-fixed-test-value-0001`
    (in `server.js`), never a real value. Its `app.yaml` lists the entered secret
    (`secrets: [SBX1_TEST_SECRET]`, card W-4): the value is stored sealed with the tenant key,
    never shown again, and reaches the pod only through the supervisor's launch channel (no
    Kubernetes Secret, nothing in the pod spec). A publish without the value is refused (`409`,
    hint `secret_missing`).

    The person (about 10 minutes; needs a release with card W-4 on staging):
    1. Sign in at `https://staging.ruum.space` with a test account (public apps approved for the
       test tenant, as for the smoke app in "node22 apps on staging" step 6).
    2. Upload the folder `deploy/staging/testapps/node22-secret` and deploy it from the web UI
       (new app, pick the folder; an app made before W-4 also works: deploy a new preview of
       the uploaded folder so that its `app.yaml` with `secrets` is the one deployed). Wait until
       the preview's stages `build`, `image`, `start` and `check` are done. (The preview runs
       without the secret: previews get an entered value only with "Previews get this value
       too".)
    3. Open the app's page, tab **Settings**, card **Secrets**. The row `SBX1_TEST_SECRET` shows
       "No value yet". Click **Enter value**, type `ruum-sbx1-fixed-test-value-0001` exactly, and
       click **Save value**. Leave **Previews get this value too** off. The row now shows "Value
       set"; the value is never shown again.
    4. Publish the app (redeploy: the live instance starts with the value). If the app was
       live before step 3, Ruum restarts it within a minute after the save; publish again anyway
       when the check said the copy ended its run (step 3 of the orchestrator). Give the
       orchestrator its host (`<app>.<tenant slug>.apps.staging.ruumapps.net`) and its app ID
       (from the app's address in the UI), and open the host once in the browser so that the
       app runs.

    The orchestrator:
    1. Find the pod: `deploy/staging/tool.sh kubectl -n ruum-apps get pods -l
       ruum.managed=ruum-runtime,ruum.env=live -L ruum.app,ruum.instance` shows one Running pod
       for the app ID.
       `deploy/staging/tool.sh bash deploy/staging/ops/one-pod-check.sh` (card I6-15) confirms one
       pod per deployment and environment across the server replicas (`--app <app id>` for one
       app); run it after every deploy too. Exit 1 names a deployment with two pods.
    2. `deploy/staging/tool.sh bash deploy/staging/ops/first-sandbox-check.sh --app <app id>
       --host <host>`. The app ID from the person is what lets the check change a pod: it takes
       only the pod with the driver's label `ruum.app=<app id>`, named for its instance, whose log
       starts with `sbx1-app=node22-secret`; otherwise it stops before it changes anything. It
       checks, printing counts only, never app output: `kubectl -n ruum-apps logs <pod> -c app`
       shows `<hidden secret>` for both secret lines and not the value; the node's CRI file
       (`talosctl -n <node IP> read /var/log/pods/ruum-apps_<pod>_<uid>/app/<n>.log` through the
       admin tunnel) holds no copy of the value; `kubectl -n ruum-apps exec <pod> -c app -- sh -c
       'echo x > /proc/1/fd/1'` fails with "/proc/1/fd/1: Permission denied" and the app's
       `/proc1` reports its write refused (the supervisor is not dumpable under gVisor);
       `runtime_launches` (the platform database, as postgres) holds exactly one row for the
       pod's uid; the server logs (current and previous containers) have no `refused` line and no
       second launch for it. Then it waits until the app scales to zero (the node22 idle timeout,
       15 minutes; nobody may open the app meanwhile), wakes it with requests to the host, and
       checks that the new pod got exactly one launch and `runtime_launches` of the app's
       instances grew by exactly one. Last, a pod made by hand as a copy of the new pod: the
       check deletes the pod (its uid as precondition) and creates the copy under the same name;
       the copy gets no launch (no row; `a supervisor request was refused` in the server log), and
       within about a minute the server ends the run as killed and deletes the copy (`... that its
       run's seal does not name ... is ended (backlog I620-8)`; the check reads the server logs
       again for up to `RUUM_SBX_LINE_WAIT` seconds, default 120, until both lines are there, and
       without the I620-8 line after that the line fails: card OPS-3). A log read that reaches the
       byte limit fails (incomplete). Exit 0: every line `PASS`; 1: a `FAIL` (a defect: stop and
       report it; one exception: the FAIL of the I620-8 line after a `PASS` of the refusal line
       can be the check's own race, where the server saw the pod gone before the copy was made and
       ended the run without the I620-8 line, so publish the app again and run the check once
       more, and a second such FAIL is a defect; a later fix that tells the two cases apart
       removes this exception); 3: `BLOCKED` lines only (the app started without its secret: the person does
       steps 3 and 4 again; the server ended the copy before its supervisor asked: publish again
       and run the check again). `--no-copy` leaves out
       the copy; without `--host` the wake is left out. Run it first with `--host`; record the
       result (the PASS, FAIL and BLOCKED lines, never app output) in `docs/STATUS.md` (backlog
       T-121).
    3. After the copy the app's run has ended as killed, and a request does not restart an
       exited instance (it answers "crashed"): the person deploys and publishes the app again
       (steps 2 and 4) before the next run of the check.
    4. Not part of the check: an app whose image does not pull stays `starting` and ends as
       killed after 10 minutes (`... past the start deadline is ended (backlog I6-21)`). In normal
       operation neither that line nor the I620-8 line appears. (`kill -9 1` from the app ends the
       sandbox under gVisor, I620-15: not a check.)

Going back: `runtime.kubernetes: false` with `runtime.builder: false` (the chart refuses the
builder without the driver) and a deploy. The ServiceAccounts, the Role, the
ClusterRole, the admission policy and the record key stay; they are harmless (nothing else
makes pods in `ruum-apps`).

#### node22 apps on staging (card I6-13)

The deploy pipeline builds node22 apps when ruum-server has a builder (`RUUM_BUILDER=kubernetes`,
chart value `runtime.builder`): the stages `build` (a gVisor build pod in `ruum-builds`,
`crates/ruum-runtime` `src/builder/kube.rs`), `image` (the digest on the deployment, migration
0019), `start` (the instance must be healthy, then it scales to zero) and `check`; a publish
copies the image digest. The sandbox directory starts an instance on the first request with the
node22 spec maker. The pieces on staging, all **on since 2026-11-29** (decision 0008-5; the
chart values `registry.enabled`, `runtime.builder` and `runtime.registry`):

- **The cluster registry** (`charts/platform` `registry.yaml`, value `registry.enabled`): zot by
  digest in `ruum-registry`, a local-path volume, the fixed Service address `10.96.0.50:5000`.
  Users from the Secret `ruum-registry/ruum-registry-auth` (`k8s/apply.sh`, bcrypt): `ruum-pull`
  reads (the nodes), `ruum-push` reads and creates (the builder), `ruum-sweep` reads and deletes
  app images (`ruum/**`) and nothing else (the platform's sweep, card REG-CAP, `docs/STEP3.md`
  "App images: sweep, quota, erasure"); no anonymous access. Garbage collection removes blobs
  that no manifest names after a day. zot itself never deletes a manifest: the retention policy
  `deleteUntagged: false` for every repository keeps them, and only the platform's sweep deletes
  the images that no deployment can still run or roll back to. Without it zot
  deletes every manifest without a tag a day after its push, and app images are pushed by digest
  only: from 2026-12-02 to card APPS-STG staging lost every app image and, again and again, the
  node22 base image, and each sandbox start failed with `image_not_found` (gateway 502). A
  change of the registry's config file rolls its pod (the file's hash is in the pod template).
  Only ruum-server, the node subnet and each node's flannel.1 address (one /32 per node, the
  network address of its `spec.podCIDR`; `k8s/apply.sh` derives them with
  `k8s/registry-node-sources.jq` at every platform step: a pull from another node arrives from
  it) reach it; never the pod range. A host-network pod shares its node's addresses, so it
  counts as the node (as with the node subnet); Pod Security allows host-network pods only in
  `kube-system` and `local-path-storage` (the node's system components), every other namespace
  enforces restricted. `ops/netpol-probe.sh` checks that an unknown pod on every node, the edge
  and a sandbox cannot reach it, that ruum-server and every node's containerd can, that a
  host-network pod is refused and that no other namespace enforces less than restricted.
- **The sweep and the quota of app images** (card REG-CAP): ruum-server turns node22
  deployments on only with the sweep user (`RUUM_BUILD_SWEEP_USER`, the password file from the
  Secret `ruum/ruum-registry-sweep`, mounted as optional). **The person, once, before the first
  release with REG-CAP:** run `deploy/staging/secrets-init.sh` (it adds
  `STG_REGISTRY_SWEEP_PASSWORD`) and `deploy/staging/secrets-push.sh platform`; the platform step
  then adds the user to the registry's htpasswd and restarts the registry. Until then the server
  starts with node22 deployments off and logs an error that names the two settings. An erasure
  request: `ruum-server registry-sweep <tenant>` in a server pod deletes the tenant's image
  manifests now, also those of a deleted tenant (the periodic sweep and the command without a
  tenant never erase a tenant whose row is missing; they log an error that names it). For a deleted
  tenant a run that deleted images ends with an error on purpose: a build may still push, so run
  it again 2 hours after the deletion; the erasure is proven when that run deletes nothing. A
  server from before card APP-HEAL knows nothing of rebuilds and reports such a run as done: after a
  rollback past that card, delete no tenant until every newer server pod has been gone for 10 minutes,
  and prove an erasure of that time with a run of a newer server. The
  bytes of the deleted images stay on the registry volume until zot's garbage collection
  (`gcDelay` 24 h from the push, a run every `gcInterval` of 6 h): within about 30 hours. It
  cannot be forced today (`docs/STEP3.md` "App images: sweep, quota, erasure").
- **Lost app images come back** (card APP-HEAL): when the image of a published node22 version is
  missing from the registry, the platform rebuilds it from the version's stored source on the
  next request (the gateway shows its starting page meanwhile), at the next sweep, or before a
  rollback; the owner gets an issue only when the source is gone too or the build fails. An
  operator can ask at once: `/app/ruum-server image-heal <tenant> <app>` in a server pod. The check
  of a release with the card: `deploy/staging/tool.sh bash deploy/staging/ops/image-heal-check.sh
  --tenant <uuid> --app <uuid> --host <node22-smoke host> --body ruum-node22-smoke` (it deletes
  the smoke app's live image and waits until the app serves again; `docs/STEP3.md` "Lost app
  images come back").
- **Always-on apps** (cards LR-5a and LR-5b; `RUUM_APPS_ALWAYS_ON`, off): the check before the setting goes
  on in production is `ops/always-on-check.sh`. A person starts it. Without options it only looks. With
  `--move <node>` it moves one test app away from its node. Its head says how to test a lost server
  without harm to the live data (`docs/STEP3.md` "Always-on apps").
- **The containerd mirror** (`talos/registry-mirror.yaml.tmpl`, in `config_patches` of
  `tofu/cluster/talos.tf` with the sensitive variable `registry_pull_password` from
  `STG_REGISTRY_PULL_PASSWORD`): the image name `registry.ruum.internal:5000` goes to
  `http://10.96.0.50:5000` with the pull user. `check-plan.sh` refuses a plan JSON that holds the
  value; `tests/talos-validate.sh` validates the documents with a test value.
- **The builder** in ruum-server (`runtime.builder`): build pods in `ruum-builds` (its Role:
  pods and `pods/log` there, `charts/platform` `builder-rbac.yaml`; the account `ruum-build` has
  no right and no token; `k8s/manifests/builds-admission.yaml` admits only the build pod's shape
  and no Secret), the build channel on port 8092 of the server pod that started the build (its own
  address: the channel entry lives in that process; TLS with the supervisor listener's pinned
  key; only `ruum-builds` reaches it), the push password as a
  file (Secret `ruum/ruum-registry-push`). At start it copies the node22 base image from Docker
  Hub into the registry (`ruum-base/node22`, by digest).
- **The build pod's size** (`runtime.buildCpuMillis` and `runtime.buildMemoryMib`, the server's
  `RUUM_BUILD_CPU_MILLIS` and `RUUM_BUILD_MEMORY_MIB`; requests = limits): staging sets 500m and
  768 MiB. With the gVisor overhead (50m, 64Mi) a build needs 550m and 832 MiB free on one node;
  a cx23 node has 1950m and 3190 MiB allocatable, and 910 to 1000m and 1716 to 2142 MiB were
  requested on 2026-12-01, so the first build at 1000m stayed Pending. A build pod that no node
  can take for 2 minutes fails the stage `build` with "not enough capacity to build" (the
  server log has the scheduler's message). What keeps that room free: "Room for a build". Check the room with
  `deploy/staging/tool.sh kubectl describe nodes` ("Allocated resources") before a change.
- **The internet of builds**: "Internet for apps and builds" below. While it is off, only apps whose
  `package-lock.json` has no dependency build (`testapps/node22-smoke`).
- **One instance per replica** (backlog I6-15) is still open: two server replicas can each start
  an instance of the same deployment (a cost, not a leak between apps).

The person, once: decide to turn on node22 apps on staging (a line in
`docs/decisions/0008-person-decisions-2026-11-13.md` item 5, next to the driver's line of step 1
above), accepting the open rows of `docs/backlog/2026-11-28-i613.md` while only test apps run:
among them I613-4 (the registry keeps every image: a tenant can fill its 20 GiB volume) and
I613-5 (plain HTTP to the registry on the private node network). Nothing in a console.

The orchestrator, in this order (each step stops on the first error; the live release keeps
serving). The driver's steps 4 to 9 above come first, or with step 5 below.

1. **The release**: `deploy/staging/deploy.sh <sha>` of a main commit with card I6-13. Its
   migration Job adds `app_deployments.image_digest` (0019, expand only).
2. **The secrets**: `deploy/staging/secrets-init.sh` (adds `STG_REGISTRY_PULL_PASSWORD` and
   `STG_REGISTRY_PUSH_PASSWORD`; prints names only). The tools image is built again on its next
   use (it now has `htpasswd`).
3. **The containerd mirror** (a card: it changes `tofu/cluster`): add
   `talos/registry-mirror.yaml.tmpl` to `config_patches` of `tofu/cluster/talos.tf`, with the
   pull password as a sensitive variable `registry_pull_password` (`TF_VAR_registry_pull_password`
   from `STG_REGISTRY_PULL_PASSWORD` in `steps.sh` `tofu_env`, the name in `TOFU_NAMES`), the same
   variable with a test value in `tests/talos-validate.sh`, and the plan checks
   (`check-plan.sh`, `plan-scrub.jq`) for a sensitive variable. Then `deploy/staging/up.sh`
   (read-only): only `talos_machine_configuration_apply.node["stg-1"]` to `["stg-3"]` change in
   place; then `RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply --infra-only` through the
   admin tunnel.
4. **The registry** (a card: `charts/platform/values.yaml` `registry.enabled: true`), merged, then
   from its checkout `RUUM_STAGING_APPLY=yes deploy/staging/secrets-push.sh platform`. It applies
   the namespaces `ruum-builds` and `ruum-registry`, the builds admission rules, the registry,
   the builder's Role and the network policies, and runs `ops/rbac-check.sh live` (now with the
   builder's lines). Then the live checks:
   - `deploy/staging/tool.sh bash deploy/staging/ops/build-check.sh`: every line `PASS` (the
     build pod's shape passes, each broken variant and a Secret are refused).
   - `deploy/staging/tool.sh kubectl -n ruum-registry rollout status deploy/ruum-registry`.
   - No anonymous access: `deploy/staging/tool.sh --port 5000 kubectl -n ruum-registry
     port-forward --address 0.0.0.0 svc/ruum-registry 5000`, and in another shell
     `curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:5000/v2/` answers `401`;
     with `-u ruum-pull:<STG_REGISTRY_PULL_PASSWORD>` it answers `200`; with the pull user,
     `curl -s -o /dev/null -w '%{http_code}\n' -X POST -u ruum-pull:<password>
     http://127.0.0.1:5000/v2/ruum-check/blobs/uploads/` answers `403` (pull may not push).
     Never paste the passwords into a log.
5. **The builder** (a card: `charts/ruum/values.yaml` `runtime.builder: true` and
   `runtime.registry: registry.ruum.internal:5000`, with `runtime.kubernetes: true` of the
   driver's switch), merged; the platform step from its checkout (as step 8.2 above); then
   `deploy/staging/deploy.sh <sha>`. Checks:
   - `deploy/staging/tool.sh kubectl -n ruum logs deploy/ruum-server | grep -E 'node22|build channel|base image'`:
     per pod `node22 deployments: the Kubernetes builder (card I6-13)` and `build channel (build
     pods only) listening`, and once `the node22 base image is mirrored into the cluster
     registry` (or nothing when it is there already; `trying again in a minute` while the
     registry or Docker Hub is not reachable).
   - The nodes pull from the registry: `deploy/staging/tool.sh talosctl -n 10.20.1.11 image pull
     registry.ruum.internal:5000/ruum-base/node22@sha256:12f54cafa58d0e96554ae05871e29663ff7241836377dc9a7916449b8adb062c`
     succeeds (and for `10.20.1.12`, `10.20.1.13`). A pull from a node other than the
     registry's arrives from that node's flannel.1 address (`talosctl -n <node> get addresses`
     shows `flannel.1/10.244.N.0/32`); `registry-clients` lets in exactly those /32s (the platform
     step derives them). If a node joins, run the platform step again.
6. **The smoke app**: sign in at `https://staging.ruum.space` with a test account, ask the platform
   admin to approve public apps for the test tenant (decision 22), upload the folder
   `deploy/staging/testapps/node22-smoke` and deploy it (web UI, MCP `createAppDeployment` with
   `source.kind: folder`, or the CLI); wait for the preview's stages (`build`, `image`, `start`,
   `check` done), then publish it. Put its host into `secrets.env`:
   `STG_SMOKE_NODE22_HOST=<app>.<tenant slug>.apps.staging.ruumapps.net`,
   `STG_SMOKE_NODE22_PUBLIC=1`, `STG_SMOKE_NODE22_BODY=ruum-node22-smoke`.
7. **The smoke check**: `deploy/staging/status.sh --checks` (it sets
   `RUUM_STAGING_SMOKE_NODE22_READY=1` since card APPS-STG; `RUUM_STAGING_SMOKE_NODE22_READY=`
   prints the node22 checks as BLOCKED):
   for that host its own certificate, no HSTS, no Server header, `200` and the text
   `ruum-node22-smoke` (from the instance in its gVisor pod). The page says `postinstall: yes`
   (the build ran the install script). Then the first-sandbox checks of step 10 above.

**An app image is gone** (`a sandbox start failed code="image_not_found"` in the ruum-server log
for every request, the app's host answers 502): the deployment's `image_digest` is not in the
app's repository `ruum/<tenant id>/<app id>` of the cluster registry. Read-only checks: the
digest (`select image_digest from app_deployments where id = <apps.live_deployment_id>` on the
data cluster, in a `begin read only` transaction) and the registry's log
(`deploy/staging/tool.sh kubectl -n ruum-registry logs deploy/ruum-registry | grep -E 'removed
untagged|removing repo'`). The image cannot be pushed again by hand: the archive is built again
only by a new deployment. The app's owner deploys the same folder again and publishes it (step
6; the host and `secrets.env` stay); an agent has no sign-in for that (card APPS-STG, 2026-12-16).
Do it after the platform step of a release with the retention policy (the cluster registry
above), or zot deletes the new image again a day later.

Going back: `runtime.builder: false` and a deploy (node22 manifests are `runtime_not_ready`
again; running node22 apps keep their images); `registry.enabled: false` removes the registry
but not its volume.

### The person, once

1. GitHub, after the first `images.yml` run on main that publishes them: the packages
   `ruum-gateway` and `ruum-egress` (Your profile, Packages, the package, Package settings,
   "Change visibility", Public), like `ruum-server`. Until then `deploy-chart.sh` finds no
   image and deploys without the app runtime.
2. Nothing for static apps (decision 0008-4): the gateway gets no key. If `secrets.env` still has
   `STG_GATEWAY_S3_ACCESS_KEY` and `STG_GATEWAY_S3_SECRET_KEY` from an earlier release, delete
   the two lines, and delete that credential in the Hetzner Console (project of staging, Object
   Storage, "S3 credentials", the one with the description `ruum-staging-gateway`, Delete). No
   script sends it any more; `k8s/apply.sh` deletes the Secret `ruum/ruum-gateway-s3`.
3. After the deploy: sign in at `https://staging.ruum.space`,
   deploy one static app over MCP or the web UI and publish it, put its host into `secrets.env`
   as `STG_SMOKE_STATIC_HOST`, and open it in the browser (a certificate of the configured CA,
   the page after the app sign-in).

### The orchestrator: from main to the app runtime

Each step stops on the first error; the live release keeps serving through all of them.

1. `deploy/staging/up.sh` (read-only plan). Expected: the persistent root unchanged; the cluster
   root creates `hcloud_zone_rrset.apps_a["*.apps.staging"]`, `apps_aaaa["*.apps.staging"]`,
   `app_origins_caa` and the static bucket `minio_s3_bucket.static` (decision 0008-4), and changes `talos_machine_configuration_apply.node["stg-1"]` to `["stg-3"]`
   in place (the installer image); Talos access `tunnel`; nothing else; price unchanged.
2. `deploy/staging/tool.sh bash deploy/staging/ops/upgrade-talos.sh --check` shows each node's
   version, schematic and extensions (read-only). Then
   `deploy/staging/tool.sh bash deploy/staging/ops/upgrade-talos.sh`: one node at a time, through
   the admin tunnel (capacity check, etcd, pods, CNPG switchover, `talosctl upgrade` with the new
   installer image, wait, the schematic and gvisor checked before the next node). About 10
   minutes per node. `--check` again: all current.
3. `RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply --infra-only`: uploads the snapshot of the
   new schematic (a temporary server for about 10 minutes), applies the three DNS records, the
   static bucket (before any server of this release starts, which writes static sites there) and
   the machine configs through the admin tunnel (the nodes already run that installer image, so
   nothing reboots).
4. `deploy/staging/secrets-init.sh` (adds `STG_PG_RUUM_GATEWAY_PASSWORD`, `STG_GATEWAY_TOKEN_KEY`,
   `STG_EGRESS_CONTROL_TOKEN`; prints names only), then
   `RUUM_STAGING_APPLY=yes deploy/staging/secrets-push.sh platform`: the extension check, the
   runtime class, `ruum-apps`, the network policies, the role `ruum_gateway` and its grants, the
   Secrets `ruum/ruum-gateway`, `ruum/ruum-egress` (the Secret `ruum/ruum-gateway-s3` of an
   earlier release is deleted), `ruum/ruum-egress-deny`, the new deploy controller (whose chart has the
   gateway), and the gVisor pod check.
5. `deploy/staging/deploy.sh <sha of main>`: the controller resolves the gateway and egress
   images of that commit and rolls out the chart; ruum-server gets `RUUM_APPS_DOMAIN`.
6. `deploy/staging/status.sh --checks` (smoke and smoke-apps) and `deploy/staging/status.sh
   --netpol`.

Going back: `deploy.sh --rollback` to the previous release removes the gateway and the egress
proxy with the chart (the controller's chart renders them only with both images; the previous
commit has none); the older ruum-server ignores `RUUM_APPS_DOMAIN` and gives no certificate to
app hosts. The runtime class, `ruum-apps`, the policies and the Secrets stay (the platform step of an
older checkout removes the policies; the rest is harmless). The nodes keep gVisor.

## The runtime API on staging (card RT-DEPLOY)

The runtime API (`crates/ruum-runtime-api`: the runtime operations, `issueBindingToken` and the
internal gateway of app-to-app calls) runs as the Deployment `ruum/ruum-runtime-api`
(`charts/ruum` `runtime-api.yaml`), two replicas, from the `ruum-gateway` image (it holds both
binaries). Sandboxes reach it as `ruum.internal` and `<binding>.<api>.ruum.internal`: the runtime
driver writes the address of the Service `ruum-runtime-api` (port 80, the pod's 8495) into their
`/etc/hosts` (`RUUM_KUBE_INTERNAL_GATEWAY` of ruum-server). It renders with the app runtime and
the Kubernetes driver; `runtimeApi.enabled: false` and a deploy turn it off (calls then fail
closed in the sandboxes), but then the release checks fail (`ops/runtime-api-check.sh` and the
netpol probe want the runtime API whenever the app runtime runs). A failed step 3b of the deploy
goes back to the newest deployed helm revision of a full release: the values of a step 3a carry
`deployStep`, so a revision of an earlier try that stopped after step 3a (of any commit) is never
the target. The `ruum-gateway` image says that it holds the
runtime API in its label `space.ruum.runtime-api`; an image without it (a commit from before
RT-DEPLOY) runs none, and `ops/deploy-chart.sh` lets such a commit replace a live runtime API only
on a rollback. After a rollback to such a release the checks say so (no runtime API image in
`ruum-release`) instead of reporting a broken deploy. Its memory limit (768 MiB) covers the call
bodies the internal gateway may hold at once (`HELD_BYTES_GLOBAL`, 512 MiB); change both together.

- **Keys.** `secrets-init.sh` makes `STG_RUUM_WORKLOAD_TOKEN_KEY` (no console step); the platform
  step makes the Secret `ruum/ruum-workload-token-key` (ruum-server only) and the ConfigMap
  `ruum/ruum-runtime-api-jwks` with the public key sets of that key and of the gateway's user-token
  key (`k8s/ed25519-jwks.sh`: the seed goes from its stdin to openssl through a pipe, never into
  a file; the `kid` is the RFC 7638 thumbprint, as the server computes it).
  The runtime API holds no private key and no service account token. A new key (card RT-SEC,
  backlog T-276): put the new seed in the settings and run the platform step; no hand restart.
  The step publishes the new key next to the key that signs now (`k8s/jwks-rotate.sh`), waits
  until every runtime API pod and every `ruum-server` pod logged the new `kid` (both read the
  key set files again every 10 s and log their `kid`s at each change and every 5 minutes,
  `crates/ruum-core/src/apps/key_files.rs`), and only then writes the new seed to the Secrets
  and restarts `ruum-server` (and `ruum-gateway` for the user-token key). The core checks each
  workload token a second time: it accepts its own key and the published workload keys
  (`RUUM_WORKLOAD_PUBLISHED_JWKS_FILE`, the same ConfigMap, public keys only). So the new key is
  accepted before it signs. For the user-token key the step also waits until every `ruum-server`
  pod logged "the app key set is loaded" with the new `kid`
  (`RUUM_APP_USER_PUBLISHED_JWKS_FILE`, `user.json` of the same ConfigMap), and then 90 s more
  (`SANDBOX_KEY_WAIT_SECONDS`): the server puts these public keys into every sandbox
  (`/var/run/ruum/app-jwks.json`), and a running sandbox asks for them every 30 s (card APP-KEYS). So
  replicas with different keys accept each other's tokens during the
  restart, and tokens of the old key pass until they expire. A published key is dropped by a
  later step only when the signers have run with their key for 20 minutes (annotation
  `ruum.space/signing-since`): quick rotations keep every key, at most 4, and a fifth is refused.
  When a pod does not log the new key within 5 minutes, the step stops before any signing key
  changes; run it again. A step that stopped later, before the signers restarted, restarts them at
  its next run (annotation `ruum.space/signing-kids` on both Deployments; a Deployment without it
  restarts once, at the first platform step after the release with card RT-SEC). One platform step
  at a time does this: it holds the Lease `ruum/ruum-key-rotation`, and a second one stops (after a
  killed step, for up to 15 minutes). Do not rotate before a release with card RT-SEC is live: older
  processes do not log their keys, so the step stops at the wait.
- **One issuer.** ruum-server's `RUUM_PUBLIC_URL`, the gateway's `RUUM_GATEWAY_ISSUER` and the
  runtime API's `RUUM_RUNTIME_ISSUER` are the same origin (`tests/run.sh` on the chart,
  `ops/runtime-api-check.sh` on the cluster).
- **Network policy.** Only the runtime API is a new source of the core's internal listener (8493);
  sandboxes reach only the runtime API's port 8495 (with the egress proxy and the supervisor
  listener); the runtime API reaches 8493, the sandboxes and DNS. `ops/netpol-probe.sh` proves the
  paths, also that a sandbox cannot reach 8493 by the Service or a server pod's own address.
  `POST /internal/runtime/v1/peer/tenant`, the one internal route without a token, has a listener
  of its own (8496, `RUUM_PEER_TENANT_BIND`, Service `ruum-server-peer-tenant`; card RT-SEC,
  backlog T-275) that only the runtime API reaches (`RUUM_RUNTIME_PEER_TENANT_URL`); it is not on
  8493, which the edge and the gateway reach. The netpol probe proves that the edge, the gateway
  and a sandbox are refused there. A new runtime API next to an older core asks the internal
  listener once when 8496 fails. An older
  runtime API (its image has no label `space.ruum.peer-tenant-listener`) knows 8493 only, so
  `ops/deploy-chart.sh` keeps the route on 8493 too while one runs next to a new core
  (`RUUM_PEER_TENANT_ALSO_INTERNAL`): in steps 3a and 3b of the deploy that brings the listener,
  then step 3c takes it off 8493; on a rollback past it, one step before step 3a gives it back.
  So each tenant keeps its own connection share in every pair of versions.
- **Release starts in a rollback** (card RT-SEC, backlog T-307). A publish of a node22 app without
  bindings starts its image once before the switch, and the core gives that start a token only
  with a stored record (`app_release_starts`). In the 30 minutes after its migration a start of
  an older core counts without one. In a later rollback past card RT-SEC (and the deploy after
  it), while old and new cores run side by side, a publish on the old core can fail at that start
  when a new core answers it. It fails closed: the live version stays; publish again after the
  rollout. The same holds when a deploy stops for more than 30 minutes between its migrations and
  the new core (an index of 0049 or 0050 to repair, a dead controller): the 30 minutes start when
  0047 is installed.
- **Order.** `ops/deploy-chart.sh` rolls out the core first, next to the live runtime API (step
  3a; none on the first deploy, only its Service), then the new runtime API (step 3b). A rollback
  goes the other way: first the older runtime API (or none) next to the live core, then the older
  core. So the pair between the steps is always the newer core with the older runtime API. The
  live runtime API image is in `ruum-release` (`runtimeApi`).
- **On the cluster.** `ops/runtime-api-check.sh` (`status.sh --checks`; the release needs its
  line `runtime-api-check: all checks passed`): it wakes a public node22 app (the caller below, or
  `STG_SMOKE_NODE22_HOST` without it; "The test apps of the checks") and finds its sandbox by the app's identity only: the platform
  database names the tenant and app of the host, and the pod must carry those labels of the
  runtime driver (never another tenant's pod; none or two is a FAIL). It sends a request with the
  sandbox's own token from its own pod (200:
  the runtime API sees the pod's own address; staging runs Flannel with kube-proxy, which
  translates the Service address without SNAT for pod traffic), the same token copied through a
  pipe to a stand-in pod of the sandbox shape (401, and the runtime API's `runtime_peer_refused`
  log line for the stand-in's address; a failed copy or an empty token is a FAIL of its own), and
  checks that the stand-in cannot open the sandbox's port. A 401 of the sandbox's own request
  names the reason that the runtime API logged since the request (for example `exp has passed`,
  backlog T-277). The leftover stand-in pod of an earlier run is deleted first. A cluster read
  that keeps failing (the sandbox's address or image, the runtime API's log, the own request or
  the port check through `kubectl exec` that keep losing the admin tunnel, a token copy that lost
  it) is an `ERROR ... (a cluster read, not a check result)` line, never a FAIL: the summary is
  `INCOMPLETE`, there is no success line, and the exit status is 2 (the same without a place for a
  test app; a FAIL stays exit 1; the
  settings `KUBE_READ_TRIES`, `KUBE_READ_PAUSE` and `KUBE_POLL` are those of `gvisor-check.sh`).
  The token copy is never run again (it carries the token), and an answer it did give still
  counts: a copied token that is not refused is a FAIL also when the copy then lost the tunnel.
  `tests/runtime-api-check.sh` tests these rules offline with a fake kubectl.
- **The binding path (the person, once).** Deploy `testapps/node22-api` as the folder
  `rtdeploy-api` and `testapps/node22-caller` as `rtdeploy-caller` next to it in one space, approve
  the binding's scope `hello.read` when asked, and put the caller's host in `secrets.env` as
  `STG_SMOKE_RTAPI_CALLER_HOST=rtdeploy-caller.<tenant slug>.apps.staging.ruumapps.net`. Until
  then the check prints BLOCKED for this part, its last line says `(binding path BLOCKED)` and
  `release.sh` prints a warning. With it, the check wants `GET /v1/self` 200 and the
  bound API 200 with a `Ruum-User` from inside the caller, an unbound name that does not resolve,
  the runtime API's binding check (a request to `ruum.internal`'s address with the `Host` of a
  binding the caller does not have, and of its binding name on an API it is not bound to: 403 or
  404, never 200), and the caller pod's `hostAliases` at the runtime API's Service. Sandboxes
  get `.ruum.internal` in `NO_PROXY`, so the binding addresses never go to the egress proxy.
- **Measured (backlog T-271, 2026-12-16).** The peer lookup is one pod list (label and field
  selector `status.podIP`) and one ConfigMap read. From a pod in the cluster, with a new TLS
  connection per call (curl; the driver keeps its connection): 32 ms per lookup at the median
  (p95 43 ms, p99 86 ms) one at a time, and 48 lookups a second with 8 workers (p50 100 ms, p95
  140 ms; the 100m client pod was the limit). The same in kube-system (20 pods). No cache was
  added (impl notes of RT-DEPLOY).

## Internet for apps and builds (card EGRESS-1)

Apps and builds reach the internet only through the egress proxy (`crates/ruum-egress/README.md`):
HTTPS on port 443, public addresses only. A build reaches the npm registry and nothing else. An app
reaches the hosts of `egress.allow` in its `app.yaml`; without the list, every public host. ruum-server
registers each pod at the proxy's control port (3129), over TLS with a certificate on both sides
(`egress.control` in `charts/ruum/values.yaml`; on). Only ruum-server reaches that port
(`charts/platform` `networkpolicies.yaml`; the netpol probe has a row for each other caller).

**The first release with it** (the orchestrator; nothing in a console):

1. `deploy/staging/secrets-init.sh` on the Mac, once: it adds `STG_EGRESS_CONTROL_CA`,
   `STG_EGRESS_CONTROL_PROXY` and `STG_EGRESS_CONTROL_CLIENT` (names only are printed). Without them
   `secrets-push.sh` stops before it changes anything.
2. `deploy/staging/release.sh` as always. Its platform step makes the Secrets
   `ruum/ruum-egress-control` (the proxy's key) and `ruum/ruum-egress-client` (the server's key) and the
   network policy; its deploy turns the control port on; its checks run `ops/egress-check.sh`, and a
   FAIL there fails the release.
3. The person, once: deploy the folder `testapps/node22-egress` as a public app, publish it, and put
   its host into `secrets.env` as `STG_SMOKE_EGRESS_HOST=<app>.<space>.apps.staging.ruumapps.net`. The app
   needs an npm dependency, so it can be built only when the internet is on, which is after the first
   release. Until the setting is there, the check prints `SKIP egress: NOT TESTED ...`, the release
   goes on with a loud `WARNING`, and everything else of the check must pass. Once it is there, a
   failure of the app fails the release. Run `status.sh --checks` right after setting it.
4. Apps that already run keep running without internet until their next start: their process has no
   credential. Publish an app again, or wait until it scales to zero, to give it one. This is true
   for the smoke app too (`STG_SMOKE_NODE22_HOST`): do not visit it in the 15 minutes before the deploy.
   If the check says that no process of its sandbox has a proxy credential, wait until it sleeps and
   run the check again.

`ops/egress-check.sh` proves on the live cluster, at every release: a **new build pod**
(`ruum-server build-check` in a server pod, with its channel on port 8098, as `image-heal`; it pushes no image) installs
an npm dependency, is refused an undeclared host and the metadata address, and opens nothing
around the proxy, and its scripts do not see the build's credential; an app's own
credential opens a public host; the same address without it, another pod with a copy of it, the
metadata address, a platform pod, a name of the cluster and another port are refused; and with step
3, an app with a dependency works and an undeclared host is refused. It fails when the chart has the
internet on and the running server has not. Without a place for a test app it says `INCOMPLETE` ("The
test apps of the checks"). The check build needs room for a small build pod (300m,
448 MiB with the gVisor overhead).

**Turn it off at once** (an egress abuse, a fault of the proxy):

1. `deploy/staging/tool.sh bash deploy/staging/ops/egress-off.sh`. It stops the proxy (every tunnel
   closes within seconds), takes the four settings `RUUM_KUBE_EGRESS_CONTROL*` from ruum-server and
   waits for its rollout, and starts the proxy again, which then knows no pod. Between the first and
   the second step an app that starts has to wait; after it apps start and answer, without internet. If it
   stops half-way it says what holds; run it again.
2. Set `egress.control: false` in `charts/ruum/values.yaml` on main: the next deploy turns it on again
   without that, and `status.sh --checks` fails until the chart and the cluster agree. To turn the
   internet on again, deploy with `egress.control: true`.

While it is off, a deploy with `egress.allow` is refused (`runtime_not_ready`), and builds with
dependencies fail. A rollback of an app to a deployment with `egress.allow` is refused too. A sleeping
app with a list still wakes.

**A rollback to a release from before this card**: the chart is always the deploy controller's, and the
server of such a release does not start with the settings of the control port. So `ops/deploy-chart.sh` reads
the label `space.ruum.egress-control` of the server image and leaves the settings out
(`server.egressControlTls`); the check then says that the internet is off. That release does not know the allow list of a
running app, so it ends the runs of apps with `egress.allow` (they never get more than their list).
They need a new publish after the next release. Other apps are not affected; they lose the internet.

**New certificates** (they are valid for 10 years; a leaked key): delete the three `STG_EGRESS_CONTROL_*`
lines with a certificate from `secrets.env`, run `secrets-init.sh` and `secrets-push.sh platform`. The
platform step restarts ruum-server and ruum-egress by itself, because their Secrets changed (card OPS-9).
Between the two, apps that start wait; running apps keep their internet for up to 4 minutes.

## Scheduled jobs on staging

Card JOBS-1 (backlog O-83, T-468). An app with `jobs` in its `app.yaml` gets a `POST` to a path at each due
time (`docs/STEP3.md` "Scheduled jobs as built"). `ruum-server` holds the queue, the runtime API runs the
jobs, and both mount one Secret, `ruum/ruum-runtime-jobs`.

- **The one setting** is `jobs.enabled` in `charts/ruum/values.yaml` (`true`). `ops/deploy-chart.sh` sets
  `jobs.scheduler` and `jobs.accept` in every step; nobody sets them by hand, and a render without them
  has jobs off.
- **The order.** `ruum-server` never takes an app with jobs that nobody runs. When jobs go on, steps 3a
  and 3b of a deploy have the scheduler in the runtime API only, and step 3c lets `ruum-server` take
  jobs. Until then a manifest with `jobs` answers `409 runtime_not_ready`, and the scheduler gets `401` (a
  warning every 5 seconds in the runtime API's log). When a deploy stops before step 3c, run it
  again. A rollback to a runtime API without the scheduler (its image has no label
  `space.ruum.job-scheduler`) first makes the live `ruum-server` refuse jobs, then changes the runtime
  API. `ruum-release` records the state (`jobs`: `on`, `scheduler` or `off`).
- **Turning them off**: `jobs.enabled: false`, the platform step (it installs the chart) and a deploy. Both
  sides go off in that release, `ruum-server` first (in step 3a, or in a step of its own when the
  runtime API stays the same). An app with jobs that is live already stays live, but **its jobs do not run**: the
  deploy says so, and `ops/jobs-check.sh` prints how many apps that are.
- **The first release with this card**: run `secrets-init.sh` (it adds `STG_RUNTIME_JOBS_TOKEN`), then
  release as always (`secrets-push.sh platform` refuses to run without the name).
- **A new credential**: delete the line in `secrets.env`, run `secrets-init.sh` and `secrets-push.sh platform`.
  The platform step restarts `ruum-server` and `ruum-runtime-api` by itself, because their Secret changed
  (card OPS-9). Between the two restarts no job starts; due times up to 10 minutes old start after that.
- **The check** (`ops/jobs-check.sh`, in `status.sh --checks`; `release.sh` needs its last line). It fails when
  only one side has the credential. It prints a NOTE when the scheduler had no free place or when due
  times were missed in the last 24 hours (backlog T-472); `release.sh` shows a NOTE as a warning. With
  the test app it waits for the next due time and 5 minutes more (5 to 11 minutes in all) and wants exactly one start of
  that due time in the logs of all runtime API pods together (`a job run starts`, with `due`), that run
  once in the app, and the app's `403` for a request from outside to the job's path with a
  made-up `Ruum-User` (the gateway removes it). In the test
  app's own space it also looks at apps with a job that are in the trash or suspended: no start of
  that due time and no new sandbox. When a runtime API pod or the test app restarts meanwhile, a part of the
  evidence is gone: the check says INCOMPLETE (exit 2), run it again. The same when the test app gets no
  place in its space. In `status.sh --checks` it runs beside the other checks.
- **The test app (the person, once).** Deploy `testapps/node22-job` as a folder in the test space and
  publish it (`access: public` needs the platform's approval, as for the node22 smoke app). Put its
  host in `secrets.env`: `STG_SMOKE_JOBS_HOST=<app>.<tenant slug>.apps.staging.ruumapps.net`. Until then
  the check prints `SKIP jobs: ...`, its last line says `(job app SKIPPED)` and the release goes on with a
  warning. For the trash: deploy the same folder as a second app, publish it and put the app in
  the trash; the check finds it until it is purged. Nobody can suspend an app by hand today (a usage cap
  or the state of the space does it), so that line says SKIP. The live test
  `crates/ruum-runtime-api/tests/jobs_live.rs` covers both kinds with two real runtime API processes and
  Postgres; `tests/jobs-check.sh` tests the check offline.
- **A running sandbox keeps the settings of its start** (card APP-ENV). An app gets `RUUM_ISSUER`,
  `RUUM_AUDIENCE` and `RUUM_ENV` at the next start of its sandbox, without a new deployment. A sandbox that starts
  during an update or a rollback, when its supervisor or the server that answers it is of a release
  before the card, does not get them either: its app refuses every visitor until its next start. The test app
  never sleeps (a job every 5 minutes, an idle time of 15), so after the first release with the card
  delete its sandbox pod once (`ruum-apps`, the labels `ruum.tenant` and `ruum.app` of the app): the next job
  or request starts it again. Do it after step 8 of that `release.sh` (the deploy) and before its jobs
  check. When the release already stopped at step 9 with the FAIL of `jobs-check.sh`, delete the pod, then run the rest
  by hand: `status.sh --checks`, `status.sh --netpol` and `tool.sh bash deploy/staging/ops/rbac-check.sh live`.

## Recreate

A recreate makes a new Zitadel instance: new OIDC client ID and IdP IDs (the bootstrap writes them to
`ruum/ruum-oidc`), no users. The person repeats the
sign-in test. Postgres starts a new backup path (`pg-<generation>`, a tofu output), so the kept
backup bucket never blocks archiving; `--restore-from` reads an older path.

## Sign-in test (the person, about 5 minutes)

Agents cannot sign in with a real Google or Microsoft account. When `status.sh --checks` shows
that both providers redirect correctly, the person opens `https://staging.ruum.space` (with the
ZeroSSL CA), signs in with Google, signs out, signs in with Microsoft. Microsoft emails are not
trusted as verified (nOAuth), so Zitadel asks to verify the address once: the code goes by email
to that address, from `no-reply@notify.staging.ruum.space` (see "Email"; check the spam folder). Accounts are
never linked automatically. After the test, staging and its backups (for the retention window)
hold the person's name and email.

## Platform admin (card ADMIN-1)

The admin console (`/platform` in the web UI, `contracts/admin/openapi.yaml`) approves public apps
and custom domains per space (decision 22). Its admins are the identities in `RUUM_PLATFORM_ADMINS`:
`<issuer>#<subject>` of a sign-in, never an email (design 4.2). Only a web session made by a
sign-in with that identity counts: if the person signs in with Google and with Microsoft, only the
listed one opens the console. Unset, nobody is an admin.

The person, once (about 3 minutes):

1. Sign in to `https://staging.ruum.space` with the sign-in method to use for admin work (Google is
   the default choice).
2. Open `https://staging.ruum.space/platform`. The page says "You are not a Ruum admin" and shows
   "Your sign-in identity" (for example `https://auth.staging.ruum.space#3021...`). Copy it.
3. Add it to the Mac's `secrets.env`: `STG_PLATFORM_ADMINS=<the copied value>`. More admins:
   separate the entries with a comma.

The orchestrator, after step 3:

1. `deploy/staging/secrets-push.sh platform`: writes `RUUM_PLATFORM_ADMINS` into the Secret
   `ruum/ruum-server-env` (`k8s/apply.sh`; the value is not printed).
2. `deploy/staging/tool.sh kubectl -n ruum rollout restart deployment/ruum-server` and
   `deploy/staging/tool.sh kubectl -n ruum rollout status deployment/ruum-server`: the server
   reads the setting at start. An entry that does not parse stops the server (the log names the
   entry's position, not its value); fix `secrets.env` and repeat.
3. The person reloads `/platform` (sign in again first if the session is from before this
   release: older sessions do not carry their sign-in identity). "Ruum admin" is now in the
   navigation; the page lists every space with its approvals.

A change of approvals needs a sign-in from the last hour; the console says "Sign in again"
otherwise. To remove an admin, take the entry out of `STG_PLATFORM_ADMINS` and repeat the orchestrator's
steps. Each approval change is in the changed space's audit log (`platform.app_approval_changed`,
with the reason; the actor is the admin's user, with no IP, user agent or sign-in identity).

## Old records (card ERASE-1, decision 0011-1)

The server deletes the audit log after a year, the network address and browser in it after 90 days, and
the journal, the kept addresses of email grants, the payload of finished hook deliveries and the database
query log after 90 days. On staging
this starts as a **dry run**: `server.retention: "dry-run"` in `charts/ruum/values.yaml` (`RUUM_RETENTION`).

To turn it on:

1. Deploy, wait for a pass (one at the start of each server, then one each hour) and read the counts:
   `kubectl -n ruum logs deploy/ruum-server | grep "retention dry run"`. The numbers are rows of all spaces:
   `audit`, `audit_clients`, `journal`, `addresses`, `deliveries`, `queries`; `tenants` is the spaces that have such
   rows, `unfinished` the ones with more than a million of one kind, `failed` must be 0.
2. Compare them with the age of the oldest space. A space younger than 90 days must have none.
3. Turn it on only when the previous release has the card too: then the servers after a
   rollback of one release still know what to do with a shorter journal. Set `server.retention: "on"` in a commit and deploy it.

Deleted rows come back only from a database backup. A backup holds them until it expires. To
stop the deletion, set `"dry-run"` again.

## Events between apps (cards R-6b3 and R-6c)

Off by default (`apps.events.enabled: false`), also on staging. The one setting turns on both sides:
`RUUM_APP_EVENTS` of `ruum-server` and `RUUM_RUNTIME_APP_EVENTS` of the runtime API.

**Do not turn it on for people yet.** What must be done first is the list in section 18 of
`docs/design-proposals/2026-12-22-app-events.md`. Who turns it on sees this:

- Apps with `topics` and `events.subscribes` in `app.yaml` can be deployed and published.
- `publishAppEvent` answers `202` with the number of subscribers, and the event is stored.
- Each runtime API with `RUUM_RUNTIME_JOBS_TOKEN_FILE` delivers events to the subscribing apps, and wakes them for it. It logs
  `this process delivers events between apps` at its start. Each try is a record in the logs of the receiving app.
- An event that no app takes waits up to 7 days or becomes a dead letter for 14 days. No page shows them, and nobody can send one again yet (R-6d). When the room of a
  space is full (16, 64 or 256 MiB, by plan), its apps get `429` (`event_storage_full`). `ruum-server` logs one warning at 80 %
  (target `ruum::app_events`).
  One app can fill the room of its space, and it stays full for days.

It may be on only when every running `ruum-server`, also after a rollback of one release, is of a later release than card
EVT-A (run 51): an older one publishes topics that no person saw.

Off again: nothing is claimed or started any more, and a request that goes on ends. `publishAppEvent` answers `501` as before, a new deploy with topics is refused, live apps go on, and the stored
events stay until the clean-up removes them. During the rollout the two sides can differ for a moment: then the answer is `501`,
or `503` from a server that does not know the call, and nothing is stored.

## Custom domains (card W-5; the person's checklist)

Custom domains are off by default (`apps.customDomains.enabled: false` in the Helm chart and
`RUUM_APPS_CUSTOM_DOMAINS` off on `ruum-server`). Certificates are issued by the edge's on-demand
TLS (Caddy calling `/internal/tls-ask`, keys only in the `edge` namespace; never ACME in the
gateway).

Without a real domain, an agent can turn on the switch on staging and test the API flow up to
`pending_dns` (validation, approvals, conflicts, 7-day expiry). End-to-end verification and
certificate issuance need one host on a domain the person owns:

1. **Turn on the approval for the test space.** Open `https://staging.ruum.space/platform` (with a
   sign-in from the last hour) and enable **Custom domains** (`custom_domains`) for the test space.
2. **Deploy with custom domains enabled.** Render and roll out with
   `--set apps.customDomains.enabled=true` (adds the catch-all `https://` on-demand TLS block to
   the edge Caddyfile, sets `RUUM_APPS_CUSTOM_DOMAINS=on` on `ruum-server` and
   `RUUM_GATEWAY_CUSTOM_DOMAINS=on` on `ruum-gateway`).
3. **Add the custom domain and create its two DNS records.** Call `POST /v1/apps/<app_id>/domains`
   with `{"host": "<your-host>"}`. The response returns two records to create in your DNS provider:
   - `CNAME` `<your-host>` -> `edge.apps.staging.ruumapps.net` (or the configured
     `RUUM_APPS_CUSTOM_DOMAIN_CNAME`; `*.apps.staging.ruumapps.net` already points at the staging
     load balancer)
   - `TXT` `_ruum-challenge.<your-host>` -> `ruum-verify=<token>`
4. **Check CAA records.** If your domain (or its parent zone) publishes `CAA` records, confirm they
   allow `0 issue "letsencrypt.org"` (for `letsencrypt-staging`) or `0 issue "sectigo.com"` (for
   ZeroSSL). Wildcard issuance (`issuewild`) is not needed because Caddy issues per-host
   certificates.
5. **Let the agent finish the test.** Once DNS propagates, the verifier moves the domain from
   `pending_dns` to `pending_certificate`. The first HTTPS request to `https://<your-host>/`
   triggers `/internal/tls-ask` (`200`), Caddy issues the certificate, the gateway activates the
   domain (`active`, recording one `domain_certificates` usage event), and the live app answers.
   Keep both records in place. Active domains are re-checked daily, also while the app is in the
   trash, and the re-check looks at both records:
   - the `CNAME` no longer points at the edge name (or the answer has more than one target): the
     domain returns to `pending_dns` at once and stops serving (also when the `TXT` query gets no
     answer);
   - the `TXT` record is missing: the domain still serves, but it is no sign-in target (platform
     sign-in with `app_host` refuses it) until the record is seen again; after 3 days missing it
     returns to `pending_dns` and stops serving.

   A DNS answer that does not arrive (timeout, `SERVFAIL`, a lame delegation) is no proof. The
   domain still serves, but it is no sign-in target until an answer arrives, and the domain
   shows a warning. The verifier tries again after an hour. After 3 days without any answered
   check, the domain returns to `pending_dns` and stops serving, as with a missing `TXT` record.
   An answered check older than 48 hours is no sign-in proof either. So keep the DNS servers of
   the domain reachable from Ruum. Apex domains (`example.ee` itself) do not work: the apex cannot have a `CNAME`,
   and a flattened `CNAME` (ALIAS) fails the check. A host can have at most 237 characters, so
   that `_ruum-challenge.<host>` is a valid DNS name.

## Turning the report widget on for a test app

The report widget button stays **off by default** (`reports.widgetEnabled: false` in
`deploy/staging/charts/ruum/values.yaml`, which sets `RUUM_GATEWAY_REPORTS_WIDGET_ENABLED=off` on
`ruum-gateway`). The staging edge already routes `https://staging.ruum.space/.ruum-report/*` to
`ruum-gateway` and serves `/report`, `/report/*` and `/r` with `Referrer-Policy: no-referrer` and
`Content-Security-Policy: frame-ancestors 'none'` (cards G-4 and U-4b, backlog T-238).
`ops/report-headers-check.sh` checks these headers on the live edge, and that the gateway answers
`/.ruum-report/*` with its own `no-referrer` and `no-store`; `status.sh --checks` runs it (backlog
T-242, card REPORT-4).

Before turning the widget on for a test app on staging:

1. **Gateway telemetry credential (backlog O-65, card REPORT-5):** provisioned. `secrets-init.sh`
   makes `STG_GATEWAY_TELEMETRY_TOKEN`, the platform step writes it into the Secret
   `ruum/ruum-gateway-telemetry`, and the chart mounts it as `RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`
   on `ruum-gateway` and `ruum-server`. A cluster whose `secrets.env` predates it: run
   `deploy/staging/secrets-init.sh`, then `RUUM_STAGING_APPLY=yes deploy/staging/secrets-push.sh
   platform`, before the release (the gateway pods do not start without the Secret). With it,
   the gateway's browser telemetry batches and report calls reach the core; without it they
   answer `503`. The credential does not turn the widget on.
2. **Replicas (backlog T-235, T-325, T-326):** the handoff codes, report sessions and limit
   windows (migration 0045) and the visit map (migration 0046: the traces and raw-copy locators
   of a visit; migration 0073: which page has a trace) are shared by every gateway replica. `ops/report-replicas-check.sh` checks the
   handoff across the two pods in `status.sh --checks` (with `STG_SMOKE_REPORT_HOST` in
   `secrets.env`, the host of a public live app that takes reports, see 4). `ops/report-edge-check.sh` (backlog T-348) checks
   there that the edge gives the gateway each reporter's address, so anonymous reporters do not
   share one limit.
3. **Enable the chart switch:** deploy with `reports.widgetEnabled: true` in the values file
   (sets `RUUM_GATEWAY_REPORTS_WIDGET_ENABLED=on`).
4. **Check the report setting of the test app:** `report_widget.enabled` in the app's **Settings**
   tab (`updateAppSettings`): on for a platform app by default, **off for a public app** until a
   person turns it on. With it off the gateway answers the handoff with `404`, whatever the chart
   switch says (card GATEWAY-3). So the app of `STG_SMOKE_REPORT_HOST` needs it on, or
   `ops/report-replicas-check.sh` and `ops/report-edge-check.sh` fail. The chart switch hides the
   button only.
5. **Turn it back off** after the test by deploying with `reports.widgetEnabled: false`.

## Costs

`up.sh` prints the plan's price from the live `GET /pricing` (gross, VAT included as the API
reports it) and refuses above EUR 50. `status.sh` prices what exists and lists resources without
`env=staging` as orphans. Estimates not in the API: Hetzner Object Storage base fee (EUR 6.19)
and Scaleway (about EUR 1). Scaleway keeps the old versions that a lifecycle expiry leaves in the
backup bucket; they cost cents and go with `destroy.sh --purge-backups`.

## The review items and where they are fixed

| Item | Fix |
|---|---|
| B-1 | No `user_data` (`tofu/cluster/main.tf`); config applied from the Mac (`talos.tf`); `check-plan.sh` refuses user data; `steps.sh apply` checks every node after the apply. |
| B-2 | `firewall_ids` at create, IPv4 and IPv6 sources; `check-plan.sh` refuses a server without it. |
| B-3 | Backup writer key only in the cluster; compliance lock 7 days (`tofu/persistent`); no barman retention; no email permission in the cluster; `up.sh` stops without the key. |
| B-4 | `images.yml`: publish only on a green ci of a push to main in this repository, exact commit, no PR code. |
| B-5 | `RUUM_SIGNUP_ALLOWED_EMAILS` in ruum-server (sign-in and `createTenant`, tests in `signup.rs`); `ask` rate limit. |
| B-6 | `GET /internal/tls-ask` on `RUUM_INTERNAL_BIND` (tests in `internal.rs`); network policy: edge only; on-demand only in the content block. |
| B-7 | `autoLinking` unspecified for every provider; Microsoft `emailVerified: false`; `zitadel-bootstrap.sh check` reports drift. |
| B-8 | Machine-only first instance, PAT 90 days; no password login, no registration; console and admin APIs 403 to every public address; smoke and drift checks. |
| B-9 | Zones are data sources; `check-plan.sh` refuses any `hcloud_zone` resource and any DNS name outside staging. |
| F-4 (code review) | `check-plan.sh` also refuses firewall rules other than inbound tcp 50000, tcp 6443 and ICMP from the build server's /32, a delete or replace of any resource except DNS records, load balancer services and targets, and the machine config apply (`--allow-delete`, for the destroy plan, lets deletes and replaces through; `--allow-replace`, on purpose, lets replaces through; neither lets through a replace of a bucket, the cluster secrets, the bootstrap or the generation; card OPS-9), firewall attachments, LB targets and server networks outside the plan or on the build server, label selectors other than `env=staging,role=node`, and any object lock other than COMPLIANCE for `BACKUP_LOCK_DAYS`; servers in child modules count. |
| G-1 (code review 2) | `check-plan.sh` also refuses a known server firewall ID that is not the staging firewall of the plan, `apply_to` on a firewall with or without rules (also unknown; only an existing firewall may keep an unchanged `apply_to` that lists the plan's own servers, which Hetzner reports there), firewall rules unknown at plan time, and a primary IP assigned to a server outside the plan or to the build server. |
| G-2 (code review 2) | No longer applies: `install-ops-user.sh` and its `allowed_signers` check are gone with the build-server mode. |
| Mac only (2026-11-11) | `lib.sh`, `steps.sh`, `tools-image.sh`, `tool.sh`: every step on the Mac in the tools container; no ruum-ops, no credential on the build server; `STG_ADMIN_CIDRS` exactly one IPv4 /32 (`check-plan.sh`, the `admin_cidrs` validation in `tofu/cluster`). |
| Talos through the tunnel (backlog O-21) | `tofu/cluster/talos.tf`: endpoints `127.0.0.1:1500N` (variable `talos_endpoints` keeps the state's endpoint of an untouched resource; a precondition per resource); `talos-access.sh`; `steps.sh plan_cluster`, `apply servers`, `talos-access`; `up.sh --apply` phases; `ops/tunnel-setup.sh --before-bootstrap`; `lib.sh` `STG_TUNNEL_NO_KUBE_CHECK`, `STG_TUNNEL_WAIT`, `stg_tunnel_wait_kube`. |
| Load balancer cutover (Kimi re-check of O-53) | `lb-guard.sh check` in `steps.sh apply`: a plan that moves a port of an existing load balancer service to a new NodePort is refused while no Service of the namespace `edge` has that NodePort (deploy the chart first, then apply). A new cluster is not checked. |
| Admin tunnel (2026-11-11) | The firewall source is the build server's /32 from the Hetzner API (no Mac address detection); `tunnel.sh`, `lib.sh stg_tunnel_up`, `tunnel-relay.sh`, `ops/tunnel-setup.sh`, `ops/buildbox-tunnel-user.sh`: an SSH local forward as `ruumtunnel`, restricted to the node API ports; the credentials stay on the Mac. |
| Kimi review (2026-11-11) | `check-plan.sh` refuses every `hcloud_firewall_attachment` change (deletes included), an in-place change of an existing server's `firewall_ids`, a server firewall ID unknown at plan time when the plan creates no firewall, `apply_to` that is cleared or loses a server, and `apply_to` on a replaced firewall. `lib.sh` names the control socket after a fingerprint of the build server, host key, key and forwards, closes other tunnels, and checks every forward before use; `tunnel-setup.sh` always tests a new tunnel. `buildbox-tunnel-user.sh` rolls back the key file and drop-in on any failure. `tunnel-relay.sh` runs the command only when every relay listens. |
| S-1 | kube-network-policies, default deny per namespace, explicit allows; Postgres TLS `verify-full`; no service account token in workloads, except the edge's (Secrets and Leases of `edge` only, for the certificate storage, backlog O-26) and the deploy controller's (`ruum-deploy`, backlog O-34). |
| S-2 | The admin credentials only on the person's Mac (`~/.config/ruum`), never on the build server; namespaced `deployer` ServiceAccount for deploys, which only writes release requests for the deploy controller (backlog O-34). |
| S-3 | One Secret per consumer; `secrets-push.sh` fixed list, refuses forbidden names; tests. |
| S-4 | Certificates, ACME account keys and challenge tokens in Secrets of the `edge` namespace (backlog O-26); only the edge's ServiceAccount `ruum-edge` has a Role on them; no Hetzner key in the edge. **Since backlog O-34 (decision 0008-2) the deployer cannot read a Secret through any path**: it may only create release requests (ConfigMaps in `ruum-deploy`) and read them, `ruum/ruum-release` and the state of the workloads; it creates no Pod, Job, Deployment, DaemonSet or other workload, uses no pod subresource, reads no Secret, gets no token ("The deploy controller"; `ops/rbac-check.sh` static in CI and live after every platform step). Before O-34 it could read every Secret of `ruum` and `edge` through pods it created (Kimi review of O-25, finding 1; backlog O-29 corrected). The deploy controller now holds those rights, in its own namespace, running only an image of main installed by digest. Until the move to the controller is done on live staging ("Moving live staging to the deploy controller"), the deployer kubeconfig stays on the person's Mac. |
| S-5 | rclone crypt for the blob copy; provider-side encryption stated for CNPG; HTTPS endpoints only. |
| S-6 | Generated secrets in `secrets.env` (`secrets-init.sh`); `--restore-from`. |
| S-7 | Deploy by digest; provenance attestation checked; Trivy scans vulnerabilities and secrets in the layers before the push. The job that publishes builds nothing and runs no code of the repository; it pushes the scanned archive, attests its digest and moves the tag `main` last. |
| S-8 | Proxy protocol only from the load balancer's address; CAA on both staging names; HSTS without preload; smoke checks for HSTS, 403 and unknown hosts. |
| S-9 | Pod Security `restricted` on every Ruum namespace (Talos default and labels); non-root, read-only root file systems. |
| C-1 | `stg-4` priced at EUR 7.43; `node_count` 3 or 4 only. |
| C-2 | `price.sh` refuses above EUR 50; `status.sh` and `ops/cost-report.sh` price what exists and list orphans. |
| R-1 | The Mac drives and runs (tools container), secrets on stdin. |
| R-2 | `serverName: pg-<generation>`; `--restore-from`. |
| R-3 | Never production Let's Encrypt; certificates not in a destroyed bucket. |
| R-4 | `steps.sh` checks that hcloud-upload-image left no temporary server. |
| D-1 | No health or kubeconfig data source in OpenTofu; `-refresh=false` fallback. |
| D-2 | `destroy.sh --plan` compares the state with the labelled resources; `--sweep`. |
| D-3 | Three lists in `--plan`. |
| D-4 | The passphrase is in `secrets.env`; keep a copy in the password manager. |
| U-1 | `ops/upgrade-talos.sh`, `ops/upgrade-k8s.sh`; Renovate on `versions.env`. |
| U-2 | Requests sized for N-1; `ops/check-capacity.sh` before upgrades. |
| U-3 | Expand and contract; on-demand backup before new migrations. |
| U-4 | Helm 4 `--rollback-on-failure`. |
| O-1 | As S-2. |

## Storage (local-path)

Talos v1.14 has no kubelet `extraMounts`, and the kubelet sees `/var/mnt` read-only. The writable
host path of local-path-provisioner is the Talos user volume `local-path`
(`talos/patches/local-path-volume.yaml`): a partition of 20 to 22 GiB on the system disk, which
Talos mounts at `/var/mnt/local-path` and propagates into the kubelet. No kubelet setting is
needed. `k8s/manifests/local-path-storage.yaml` points `DEFAULT_PATH_FOR_NON_LISTED_NODES` at that
path. The same patch caps EPHEMERAL (`/var`: images, etcd, logs) at 14 GiB. Without the cap,
EPHEMERAL takes the whole 40 GB disk and Talos cannot create the user volume; then the helper pod
fails with `mkdir /var/mnt/local-path/: read-only file system` and every local-path PVC stays
`Pending`. `tests/talos-validate.sh` checks both documents in the config of every node.

Talos applies a `VolumeConfig` only when it creates the volume. On a node that was installed
without the cap, EPHEMERAL already fills the disk, and a config apply alone does not shrink it.
Do this one node at a time (no reboot is needed for the apply itself):

1. `up.sh --apply` (the new machine config; in-place, no reboot).
2. Check: `talosctl -n <node> get volumestatus u-local-path` (phase `ready` means done; a missing
   or `waiting` volume means EPHEMERAL has no room).
3. If it is not ready: `talosctl -n <node> reset --graceful --reboot --system-labels-to-wipe EPHEMERAL`.
   The node leaves etcd, wipes `/var` (images, the etcd member, pod data on that node), keeps its
   machine config in STATE, reboots, creates EPHEMERAL (14 GiB) and the user volume, and joins
   etcd again. Wait for `talosctl -n <node> etcd members` to show three members and for the node
   to be `Ready` before the next node.

A new cluster (`destroy.sh` and `up.sh --apply`) gets the right layout on first boot. A pending
PVC binds by itself when a node has the volume: the provisioner retries.

## Room on the nodes' disks (backlog O-85, card OPS-12)

`/var` of a node has 15 GB: images, etcd, logs. The kubelet evicts pods when less than 15 % is free
(2.24 GB). By default it starts to remove old images at 85 % used, which is the same point. So the clean-up
never came before the pressure. `talos/patches/cluster.yaml` now sets:

| Setting | Before | Now | On these nodes |
|---|---|---|---|
| `imageGCHighThresholdPercent` | 85 | 75 | the clean-up starts at about 3.7 GB free |
| `imageGCLowThresholdPercent` | 80 | 65 | it stops at about 5.2 GB free |
| `imageMaximumGCAge` | off | off | It would remove the images of sleeping apps also when there is room. |

Measured on 2026-12-24 (read only):

| | stg-1 | stg-2 | stg-3 |
|---|---|---|---|
| Free on `/var` | 2.42 GB | 2.55 GB | 4.17 GB |
| Images on the disk | 10.24 GB, 279 images | 10.01 GB, 254 | 8.39 GB, 194 |
| Of these in use (compressed size) | about 1.0 GB | about 1.3 GB | about 0.95 GB |

Most of the rest are images of old releases. (`kubectl get node -o yaml` lists at most 50 images; that is
the kubelet's limit for the report, not the number on the disk.)

**What the clean-up removes.** Only an image that no container on that node uses, and never the pinned `pause`
image. Talos keeps the images of etcd and the kubelet in another containerd namespace; the kubelet does not see
them. An image that was removed is pulled again when a pod needs it. So every image must still be where it came
from: `ops/image-gc-check.sh` proves that. It asks for the manifest and the first byte of every layer of each public
image, and compares the files of the cluster registry with the manifests. On 2026-12-24 all 353 public images
could be pulled. One app image was only on the nodes: the preview of the smoke app that ended that day at 16:14 UTC (a
test had dropped its image from the registry).

**What stays a risk.** The images of apps and of the build base are in the cluster's own registry, on stg-1. When stg-1 is
down, a sleeping app cannot start on a node whose copy was removed. Before this change a copy on that node
could still start it. The registry's own image is public, so the registry itself can always start again.

**What applying it does.** Talos v1.14 applies a kubelet setting without a reboot. It writes the kubelet's config and
restarts the service `kubelet` on that node only. The containers keep running. The node can be `NotReady` for a
few seconds. The first clean-up comes within about 5 minutes. After a restart the kubelet does not know when
an image was last used, so the first round may also remove images of apps that sleep.

**The hand steps** (the orchestrator, once; not in a release, and not while a build runs). `up.sh --apply` alone
would change all three nodes at the same time, so first do one node after the other:

1. Check the images (about 5 minutes). Go on only after `image-gc-check: every image can be pulled again`:

   ```sh
   deploy/staging/tool.sh bash deploy/staging/ops/image-gc-check.sh
   ```

2. Prove that stg-3 can log in at the cluster registry (the check of step 1 does not log in): pull the app image that step
   1 names (`for the pull test of the hand steps: ...`). It must end without an error:

   ```sh
   deploy/staging/tool.sh talosctl -n 10.20.1.13 image pull --namespace cri <the image>
   ```

   Then look at the change on stg-3 without applying it, then apply it for a trial of 10 minutes. Talos takes a trial back by
   itself when the time is over:

   ```sh
   P='{"apiVersion":"v1alpha1","kind":"KubeletConfig","config":{"imageGCHighThresholdPercent":75,"imageGCLowThresholdPercent":65}}'
   deploy/staging/tool.sh talosctl -n 10.20.1.13 patch mc --patch "$P" --mode=no-reboot --dry-run
   deploy/staging/tool.sh talosctl -n 10.20.1.13 patch mc --patch "$P" --mode=try --timeout=10m
   ```

3. Check the node. All of these must hold:

   ```sh
   deploy/staging/tool.sh kubectl get --raw /api/v1/nodes/stg-3/proxy/configz | jq '.kubeletconfig | {imageGCHighThresholdPercent, imageGCLowThresholdPercent}'
   deploy/staging/tool.sh kubectl get nodes
   deploy/staging/tool.sh kubectl get pods -A -o wide --field-selector spec.nodeName=stg-3
   deploy/staging/tool.sh kubectl get --raw /api/v1/nodes/stg-3/proxy/stats/summary | jq '.node.fs.availableBytes / 1e9'
   ```

   - The two values are 75 and 65.
   - The node is `Ready`, and no pod of it is in `ImagePullBackOff` or was restarted.
   - stg-3 has 4.17 GB free, so its clean-up may not start yet. On stg-1 and stg-2 the last command gives about 5 or more
     within 10 minutes.

4. Make it permanent on stg-3 before the 10 minutes are over, and check again after the trial's end:

   ```sh
   deploy/staging/tool.sh talosctl -n 10.20.1.13 patch mc --patch "$P" --mode=no-reboot
   ```

   `Apply was skipped: no changes detected.` is possible here, because the trial already runs with this config. In Talos
   v1.14.5 the call was sent all the same: it writes the config to the disk and ends the trial. The check after the
   10 minutes proves it.

5. Do steps 2 to 4 for stg-2 (`10.20.1.12`), then for stg-1 (`10.20.1.11`: the registry and the Kubernetes API of the
   tunnel), with that node's address and name in every command. Finish step 4 of a node, with its check after the
   10 minutes, before you change the next one.
6. Bring the OpenTofu state to the same config. The plan must show an update in place of the three machine
   configs and nothing else; the nodes already have it, so nothing restarts:

   ```sh
   deploy/staging/up.sh
   RUUM_STAGING_APPLY=yes deploy/staging/up.sh --apply --infra-only
   ```

7. `status.sh --checks`: three lines `PASS disk of <node>: the kubelet removes unused images above 75 % of /var, down to 65 %`.

**The way back**, one node after the other, with the kubelet's defaults:

```sh
B='{"apiVersion":"v1alpha1","kind":"KubeletConfig","config":{"imageGCHighThresholdPercent":85,"imageGCLowThresholdPercent":80}}'
deploy/staging/tool.sh talosctl -n <node address> patch mc --patch "$B" --mode=no-reboot
```

Then revert the two lines in `talos/patches/cluster.yaml` on main and do step 6. An image that was removed comes back
by itself at the next start of a pod that needs it.

## Known gaps

- One API endpoint (code review F-8): `cluster_endpoint` is the private IP of stg-1, and the
  tunnel port 16443 goes to stg-1's public IP. KubePrism covers the kubelets and pods, but joins
  and the Mac need stg-1. If stg-1 is lost (or reboots in an upgrade), the Kubernetes API through
  the tunnel is down until it is back; `tunnel_forward_args` in `tunnel.sh` picks stg-1.
- A fresh create through the tunnel (backlog O-21, "Admin access") is written and tested
  offline only; it has not run against real nodes yet. The first one should be watched: the
  Talos provider sends the machine config to a node in maintenance mode through
  `127.0.0.1:1500N`, with the node's public address as `node`. On the live nodes the state still
  holds the public address as the endpoint; a node's resource moves to its tunnel endpoint with
  its first machine config change through OpenTofu (for example backlog I-6).
- `ops/buildbox-tunnel-user.sh` turns TCP forwarding off for every user of the build server
  except `ruumtunnel` (`AllowTcpForwarding no` before `Match User ruumtunnel`).
- The provenance check with `cosign` in the tools container (`ops/image-check.sh`) is written for
  the attestation that `actions/attest-build-provenance` pushes to GHCR. Check it on the first
  image that `images.yml` publishes from main.
- If the build server is down, kubectl, talosctl and the steps that need the cluster fail; the
  public endpoints of staging are not affected.
- `k8s/apply.sh` uses `helmfile sync`, not `apply`: `apply` needs the helm-diff plugin, which the
  tools image does not carry.

- The Talos dashboard on the Hetzner server console is on. Talos v1.14 has no kernel argument in
  the machine config (`talos.dashboard.disabled=1` was in `machine.install`); turning it off
  needs an Image Factory schematic with that argument (a new snapshot and installer image).
- kube-network-policies needs the `nfnetlink_queue` kernel module; check after bring-up that a pod
  in `default` cannot reach `pg-rw.data:5432` (stgsec section 5).
- The first `helmfile apply` waits for the CNPG cluster before SpiceDB and Zitadel can start; a
  slow image pull can need a second `up.sh --apply`.
- Scaleway bucket policies that bind the backup key to the two buckets are not set (the key's
  permission sets and the compliance lock are the controls).
- The deploy controller (backlog O-34): a pod killed during a deploy anyway (SIGKILL after the
  grace period, a node lost) kills its `deploy-chart.sh`. The next pod marks the request
  `Failed`, and the deploy lock stays until it expires (30 minutes). If `helm upgrade` was running,
  the Helm release stays `pending-upgrade` (or `pending-rollback`) and the next deploy fails with
  "another operation is in progress". Recovery (admin): `deploy/staging/tool.sh env
  HELM_DRIVER=configmap helm -n ruum history ruum`, then `deploy/staging/tool.sh env
  HELM_DRIVER=configmap helm -n ruum rollback ruum <the last revision with status deployed>`, then
  `deploy.sh` again. The controller uses GitHub's API without a token (60 calls per hour per
  address); a failed call fails the request, and `deploy.sh` can run again. The deployer can
  fill the ResourceQuota of `ruum-deploy` (ConfigMaps without the label, or with a finalizer,
  stay until the admin deletes them); that blocks only its own deploys. The controller's checks
  were run against a throwaway k3s on the build server, not yet on live staging (the move above).

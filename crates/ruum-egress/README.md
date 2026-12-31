# ruum-egress: the egress proxy

The only way from an app or build sandbox to the internet (decision 23, decision 0006 answer 5
and section G, STEP3 "How an app runs" rule 2). A small Rust `CONNECT` proxy:

- It identifies the app **by the network the connection comes from** (the source address inside
  a registered subnet), never by a header or a credential that the app sends. On Kubernetes the
  network is one pod's address, which the next pod can get, so there the request must also carry
  the pod's credential ("Credentials and leases"). The credential can only refuse: it never names
  another app.
- It accepts `CONNECT host:port` only. Every other method gets `405`, so the proxy never sees a
  path, a query string, a header of the app's request or a body.
- It checks the host against the network's `egress.allow`, resolves the name **once**, refuses
  the request when **any** answer is not a public address, and connects to the checked address.
  It never resolves again for that tunnel, so a DNS answer that changes cannot redirect it.
  (When the first checked address does not answer, it tries the other answers of the same
  resolution, which all passed the rules.)
- It limits tunnels per identity (at once, and a rate), closes idle and old tunnels, counts bytes
  per identity and hour, and logs one line per tunnel (no path, no query string, no header).
- The rate counts every client connection of an identity at accept, before the request head is
  read, so refused requests (a wrong method, port or host) use it up too. A connection over the
  rate gets a fixed `403` (`limit`, or `unknown_source` for sources in no registered network,
  which share one bucket of 600 a minute, 128 at once) only if the new socket takes it without
  waiting, and is closed in the accept loop. The socket is usually not yet known writable then,
  so the client usually sees a close, or a reset when its head was already sent. Such refusals are logged as one line per identity and 10 s with
  `refused=<count>`; each one is counted as denied at once (backlog S-69). An address with a
  credential pays at its door first ("Before the credential").

Plain `http://` is not proxied: an app that calls a plain HTTP API through the proxy gets `405`
(absolute-form requests carry the path). UDP is not proxied at all.

## Proxy listener

`RUUM_EGRESS_LISTEN` (default `0.0.0.0:3128`). The app sets `HTTPS_PROXY=http://<proxy>:3128`.

| Answer | When |
|---|---|
| `200 Connection Established` | The tunnel is open. |
| `403` with `X-Ruum-Egress-Deny: <reason>` | The proxy refused. Reasons: `address`, `allow`, `port`, `unknown_source`, `limit`. |
| `405` with `X-Ruum-Egress-Deny: method` | Not a `CONNECT` request. |
| `407` with `X-Ruum-Egress-Deny: credential` | The network needs a credential and the request has none, or another pod's. The log line and the counters name no app. |
| `400` | The request head is not a valid `CONNECT host:port` request (no deny header). |
| `502` (no deny header) | The name did not resolve, or the checked address did not answer. |

A refusal counts only with the deny header (decision 0006 G); a test that sees a `502` or a
timeout has not seen a refusal.

### Connections per source

The proxy identifies a connection by its source address right after accept, before it reads the
request head, and counts it against that identity at once:

- An identity holds at most `max_tunnels + 16` client connections (tunnels plus connections that
  are still sending their head). A connection above that gets `403` with `deny=limit` at once,
  without its head being read, and is closed (over TCP the client may see only the close).
- Sources in no registered network share 64 connections. Above that, a connection gets
  `deny=unknown_source` at once and is closed.
- `RUUM_EGRESS_MAX_CONNECTIONS` stays the last bound over all sources.

- All identities of one tenant together hold at most `RUUM_EGRESS_MAX_TENANT_CONNECTIONS` (an
  eighth of the global cap; backlog S-55). Above it: `deny=limit`.

So connections that send nothing (slowloris) use up only their own app's share, and many apps of
one tenant only their tenant's, never the egress of others.

#### Before the credential

An address with a credential ("Credentials and leases") may be another pod's by now, so its
connections are nobody's until the head has shown the credential. Until then they use only the door
of that address:

- twice the rate and the burst of the registration, so the pod's own refusals over its rate are
  still read and counted for the app;
- at most 32 connections at once, and half of `RUUM_EGRESS_MAX_TENANT_CONNECTIONS` for all addresses
  that are registered for one tenant. (This keeps the pods of one tenant from filling the proxy
  with silent connections. It is not a part of the tenant's own share.)

A refusal at the door (`limit`, or `407 credential`) is logged with `network=-` and counted for
nobody. With the credential the connection pays the identity's rate and takes its slots, as above.
A renewal keeps the door; the registration of another pod gets a new one. These limits are
provisional.

### Name lookups

`getaddrinfo` blocks a thread, also after its request gave up. So a lookup holds a permit until its
thread is free: `RUUM_EGRESS_MAX_LOOKUPS` in all, `RUUM_EGRESS_MAX_TENANT_LOOKUPS` per tenant
(above it `deny=limit`; RUNTIME-6). The limits are provisional. A name is looked up as an absolute
name, never with the pod's search list. A name without a dot and a name that ends in `svc`,
`local`, `localhost` or `internal` gets `deny=address` before any lookup, so the answers do not
tell which names of the cluster exist.

### Address rules (decision 0006 G point 1)

Checked after resolution on every answer, and on IP literals the same way. Host names given as
numbers are parsed the way a resolver does (`inet_aton`: decimal `2852039166`, octal `0251.0376.0251.0376`,
hex `0xa9fea9fe`, short forms `127.1`) and then checked like any answer. The proxy refuses:

- IPv4: `0.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10` (CGNAT), `127.0.0.0/8`, `169.254.0.0/16`
  (link-local, the metadata address `169.254.169.254`), `172.16.0.0/12`, `192.0.0.0/24`,
  `192.0.2.0/24`, `192.88.99.0/24`, `192.168.0.0/16`, `198.18.0.0/15` (benchmarking),
  `198.51.100.0/24`, `203.0.113.0/24`, `224.0.0.0/4` (multicast), `240.0.0.0/4` and
  `255.255.255.255` (broadcast).
- IPv6: everything outside global unicast `2000::/3` (so loopback `::1`, `::`, IPv4-compatible
  `::a.b.c.d`, NAT64 `64:ff9b::/96`, unique local `fc00::/7` with the metadata address
  `fd00:ec2::254`, link-local `fe80::/10` and multicast `ff00::/8`), and inside it
  `2001::/23` (IETF protocol assignments: Teredo `2001::/32`, benchmarking `2001:2::/48`,
  ORCHID), documentation `2001:db8::/32` and `3fff::/20` (exactly `3fff:0000::` to
  `3fff:0fff:...`), and 6to4 `2002::/16`.
- An IPv4-mapped answer (`::ffff:a.b.c.d`) is checked, denied and connected to as its IPv4
  form, so `::ffff:<host IP>` meets the deny entry `<host IP>`.
- Every entry of `EGRESS_DENY`: the platform ranges and the host's public addresses (addresses
  or CIDR prefixes; the host's IPv6 is a `/64`).
- Every address inside a registered app subnet (the registrations as they are at the request),
  also when the subnet is in a public range. The proxy is attached to every app network, so it
  is the only hop between them (decision 0006 G); an app never reaches another app's (or its
  own) containers through it.

## Control listener

A separate listener that app networks can never reach. `RUUM_EGRESS_CONTROL` is
`unix:/path/to/socket` (the laptop: a socket on a volume that only the server mounts),
`<loopback IP>:<port>`, or `tls://<IP>:<port>` (the cluster, card EGRESS-1): TLS 1.3 that takes
only a client with a certificate of the authority in `RUUM_EGRESS_CONTROL_CLIENT_CA_FILE`, on a port
of its own. The TLS listener closes a connection from a registered address before the handshake,
and it takes only registrations of pods: each needs `credential_sha256` and `lease_secs`, and each
removal names its tenant. `deploy/staging/egress-control-certs.sh` makes the certificates (the
proxy's name is `ruum-egress-control`). The proxy refuses to start when the control address is on a network it
also serves: a TCP control address must be loopback, and then the proxy listener must be on a
specific address that is neither unspecified nor loopback.

Every request carries `Authorization: Bearer <token>`. The token is read from the file
`RUUM_EGRESS_CONTROL_TOKEN_FILE` (at least 32 bytes; a trailing newline is removed), never from an
environment value, and is never logged. The comparison takes constant time.

The types are in `ruum_egress::api` (the runtime driver's `EgressRegistry` client uses them).

### `PUT /v1/networks/{id}`

Registers or replaces one app network. `id`: 1 to 128 characters of `A-Z a-z 0-9 _ . -` (the
driver uses the Docker network name or id).

```json
{
  "subnet": "172.30.5.0/24",
  "identity": {
    "tenant": "0190f0e2-...",
    "app": "0190f0e3-...",
    "deployment": "0190f0e4-...",
    "environment": "live"
  },
  "allow": ["registry.npmjs.org", "*.example.com"],
  "limits": { "max_tunnels": 16, "per_minute": 60, "burst": 10, "idle_timeout_secs": 120, "max_lifetime_secs": 900 }
}
```

- `allow` is `egress.allow` of the manifest: at most 50 entries matching
  `^(\*\.)?([a-z0-9-]+\.)+[a-z]{2,63}$` (entries are lowercased first). Absent or `null`: every
  host passes the allow step. `[]`: no host passes. `*.example.com` matches one or more labels
  below `example.com`, never `example.com` itself and never `evilexample.com`. Matching ignores
  case and one trailing dot. The address rules still apply after the allow step.
- `limits` is optional; each field may only lower the proxy's configured limit. Every value must
  be at least 1 (`0` is `400 invalid_request`).
- `credential_sha256` (optional; 64 hex characters) and `lease_secs` (optional; 1 to 3600): see
  "Credentials and leases".
- Unknown fields are refused (`400`), so a misspelled `allow` never means "every host". So a
  new optional field needs a rollout order: upgrade the proxy first, then let the server send
  the field.
- Answers: `204` (registered), `400 invalid_request`, `401 unauthorized`, `409 subnet_overlap`
  (another id holds an overlapping subnet), `409 too_many_networks` (`RUUM_EGRESS_MAX_NETWORKS`),
  `403 wrong_tenant` (the id holds a registration of another tenant).

#### Credentials and leases

A pod's address is free as soon as the pod ends, and the next pod may have another tenant (backlog
I6-17). So a registration can carry the SHA-256 of a credential that only its pod has. Every
request must send it: `Proxy-Authorization: Basic`, any user name, the credential as the
password (`HTTPS_PROXY=http://ruum:<credential>@<proxy>:3128`; npm, Node.js and curl send it).

- A registration of a single address with a credential takes the address from another such
  registration: the newest one holds. The old one's open tunnels are closed. (Two pods never have
  one credential, so whichever holds, neither pod runs as the other.) A network without a
  credential never gives way (`409`).
- With `lease_secs` the registration ends that long after its last `PUT`, with its tunnels. So a
  registration that nobody knows of any more goes away (backlog S-86).
- A `PUT` with the same id, subnet and credential renews it: open tunnels stay.

Registrations live only in the proxy's memory. After a proxy restart every app gets
`deny=unknown_source` until the runtime driver registers its networks again. The driver (or the
deployment, card I-4) must reconcile: register every live network again when the proxy
restarts, and on `409 subnet_overlap` delete the stale registration that holds the subnet (a
network Docker removed whose subnet it gave to a new network). The proxy fails closed meanwhile.

### `DELETE /v1/networks/{id}`

Removes the registration. `204` (also when it did not exist). With `?tenant=<uuid>` only that
tenant's registration goes; another tenant's is `403 wrong_tenant` (backlog S-102). Open tunnels of
a network without a credential keep running until they end or hit a limit; those of a pod close.
New connections from the subnet get `unknown_source`.

### `GET /v1/status`

`{"instance": "<uuid>", "networks": 12}`: `instance` is new at each start of the proxy, so a caller
that sees another value registers everything again.

### `GET /v1/usage`

Drains the byte counters (the core's metering, card I-8, calls it):

```json
{
  "entries": [
    { "identity": { ... }, "hour": "2026-11-15T10:00:00Z", "bytes_up": 1200, "bytes_down": 53000, "tunnels": 3, "denied": 1 }
  ],
  "overflow": { "bytes_up": 0, "bytes_down": 0 }
}
```

Counters are per identity and hour (UTC), never per visitor. A second call returns only what was
counted after the first. `overflow` holds bytes that found no free counter (the proxy bounds its
memory at 65,536 entries between two drains).

Errors use the API's form: `{"error": {"code": "...", "message": "...", "hint": "..."}}`.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `RUUM_EGRESS_LISTEN` | `0.0.0.0:3128` | The proxy listener (the service port on app networks). |
| `RUUM_EGRESS_CONTROL` | required | `unix:/path`, `<loopback IP>:<port>` or `tls://<IP>:<port>`. |
| `RUUM_EGRESS_CONTROL_CERT_FILE`, `RUUM_EGRESS_CONTROL_KEY_FILE`, `RUUM_EGRESS_CONTROL_CLIENT_CA_FILE` | required with `tls://` | PEM files: the listener's certificate and key (one file may hold both), and the authority of its clients. |
| `RUUM_EGRESS_CONTROL_TOKEN_FILE` | required | The file with the control token (32 bytes or more). |
| `RUUM_EGRESS_PORTS` | `443` | The ports a `CONNECT` may name, separated by commas. |
| `EGRESS_DENY` | required, unless dev mode | The platform ranges and the host's public addresses: addresses or CIDR prefixes, separated by commas or spaces. An entry that does not parse stops the start. |
| `RUUM_EGRESS_DEV` | unset | `1` allows an empty `EGRESS_DENY` (the start log says dev mode); `0` is the same as unset. Another value stops the start. |
| `RUUM_EGRESS_MAX_TUNNELS` | `64` | Open tunnels per identity at once. |
| `RUUM_EGRESS_PER_MINUTE` | `120` | New client connections per identity per minute (token bucket refill), refused requests included. |
| `RUUM_EGRESS_BURST` | `30` | New client connections per identity at once (token bucket size). |
| `RUUM_EGRESS_IDLE_TIMEOUT_SECS` | `300` | A tunnel with no bytes for this long closes. |
| `RUUM_EGRESS_MAX_LIFETIME_SECS` | `3600` | A tunnel closes after this long. |
| `RUUM_EGRESS_CONNECT_TIMEOUT_SECS` | `10` | Resolving plus connecting to the upstream. |
| `RUUM_EGRESS_MAX_NETWORKS` | `4096` | Registered networks at most. |
| `RUUM_EGRESS_MAX_CONNECTIONS` | `4096` | Client connections at once, all sources together (the proxy's memory bound). Each identity also has its own cap of `max_tunnels + 16`, unknown sources 64 together. |
| `RUUM_EGRESS_MAX_TENANT_CONNECTIONS` | an eighth of the line above | Client connections at once of one tenant. |
| `RUUM_EGRESS_MAX_LOOKUPS` | `256` | Name lookups at once. |
| `RUUM_EGRESS_MAX_TENANT_LOOKUPS` | an eighth of the line above | Name lookups at once of one tenant. |
| `RUUM_EGRESS_LOG` | `info` | The log filter (`tracing` syntax). |

A setting that is set but empty, or wrong, stops the start; the error names the setting, never its
value.

The request head must arrive within 10 seconds and be at most 8 KiB.

## Stopping

At SIGTERM the proxy takes no new connection. The open tunnels may go on for 15 seconds, then they
are closed. The control listener still answers, and `GET /v1/status` says `"stopping": true`:
ruum-server asks every 3 seconds and takes the last byte counters (`POST /v1/usage/batches`). The
proxy ends when every batch is confirmed, or after 8 seconds with a line in its log that says that
its last counters are not counted. The exit code is 0.

## Logs

One line per request at `info`, target `ruum_egress::tunnel`: the source network, the identity
(tenant, app, deployment, environment), host, port, resolved address, bytes up and down, duration,
status and deny reason. Never a path, query string, header or body: the proxy reads only the
first line of the request head, and an absolute-form request is logged with host `-`.

## Tests

- `cargo test -p ruum-egress`: the conformance suite (`src/conformance.rs`) against the
  in-memory policy (`tests/memory.rs`) and against the running proxy on `127.0.0.1` with a fake
  resolver (`tests/binary.rs`, which also starts the built binary for the start-up checks, the
  control listener and the literal-address cases). Linux only for the source-address cases (the
  whole `127.0.0.0/8` is loopback there).
- The container check on the build server (acceptance test 2):
  `crates/ruum-egress/tests/container_check.sh` builds the image, starts it on an
  `internal: true`, `inhibit_ipv4` network and probes from a container on that network
  (npm reached; the metadata addresses, the host's public IPv4, its IPv6 and /64 neighbour, and
  encoded forms refused with `deny=address`; the allow-list; an unregistered network; no direct
  way out; the token and paths not in the log; no test hook in the release binary). It needs
  Docker and the internet; it is not part of `cargo test`. Its containers, networks and image
  carry the label `ruum.test=s3w3r2e` and are removed at the end.
- The test-only switch that treats one loopback socket address as public
  (`MemoryPolicy::set_test_public`) exists only with the `test-hooks` feature, which only the
  crate's dev-dependency on itself turns on. No environment variable reaches it, and the release
  build of the image does not contain it (the container check looks).
- Mutations: `crates/ruum-testkit/mutations/egress-*.sh`
  (`crates/ruum-testkit/scripts/mutation_check.sh egress-...`).

## Image

`deploy/images/ruum-egress/Dockerfile`: a multi-stage build on pinned bases, a
distroless non-root runtime, no shell, read-only root friendly.

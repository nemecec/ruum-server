//! The file size limit of app and build code (card SBX-2, finding S-1 of the step 3 security
//! review): the kubelet mounts `/dev/termination-log` writable from the node's disk, with no size
//! limit, and does not count it as the pod's storage. So `RLIMIT_FSIZE` must bound a write into a
//! bind-mounted file of the host, however the code writes it: plain, appended, with `SIGXFSZ`
//! ignored, by growing the file (`truncate`, `fallocate`), and after it tried to raise the limit.
//!
//! - an app gets the limit from the sandbox supervisor (the launch data's `file_size_limit`);
//! - a build gets it from the build pod's own command (`builder::kube::pod_body`).
//!
//! `RUUM_RUNTIME_DRIVER=runsc` runs both under gVisor (the proof for the cluster), the default
//! with runc (CI). Needs a Docker engine and the musl supervisor.

mod common;

use common::{LABEL, docker, engine_or_skip, runtime_kind, supervisor_bin};
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::{Environment, Limits, WorkloadIdentity};
use ruum_runtime::RuntimeKind;
use ruum_runtime::builder::kube::{ChannelTls, KubeBuilderConfig, PodInput, pod_body};
use ruum_supervisor::protocol::{LAUNCH_VERSION, Launch, TERMINATION_LOG};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The limit of these runs (the drivers' values are the disk limits).
const LIMIT: u64 = 4 << 20;
/// What the code tries to write each time: far over the limit, and still small on a disk.
const TRIED: u64 = 32 << 20;

/// Tries each way to grow the file at `$F` and prints `<way>=<size>` after each.
const SCRIPT: &str = r#"
size() { stat -c %s "$F"; }
head -c 3145728 /dev/zero > "$F" && echo "control=$(size)"
: > "$F"; head -c TRIED /dev/zero > "$F"; echo "write=$(size)"
: > "$F"; ( trap '' XFSZ; head -c TRIED /dev/zero >> "$F" ); echo "append=$(size)"
: > "$F"; ( trap '' XFSZ; truncate -s TRIED "$F" ); echo "truncate=$(size)"
: > "$F"; ( trap '' XFSZ; fallocate -l TRIED "$F" ); echo "fallocate=$(size)"
: > "$F"; ( trap '' XFSZ; node -e '
const fs = require("fs");
const fd = fs.openSync(process.env.F, "r+");
const b = Buffer.alloc(1 << 20, 1);
for (let i = 0; i < 32; i++) { try { fs.writeSync(fd, b, 0, b.length, i << 20); } catch (e) { console.log("node-error=" + e.code); break; } }
' ); echo "pwrite=$(size)"
ulimit -f unlimited && echo raised || echo not-raised
: > "$F"; ( trap '' XFSZ; ulimit -f unlimited; head -c TRIED /dev/zero > "$F" ); echo "after-raise=$(size)"
: > "$F"
echo done
"#;

fn script() -> String {
    SCRIPT.replace("TRIED", &TRIED.to_string())
}

fn runtime() -> &'static str {
    match runtime_kind() {
        RuntimeKind::Runsc => "runsc",
        RuntimeKind::Runc => "runc",
    }
}

fn image() -> &'static str {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/fixture");
    let image = "ruum-r2a-fixture:test";
    docker(&["build", "-q", "--label", LABEL, "-t", image, dir]).expect("fixture image");
    image
}

/// A file of the host that anyone may write, as the kubelet makes the termination message file.
struct HostFile(PathBuf);

impl HostFile {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "ruum-termination-log-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::write(&p, b"").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o666)).unwrap();
        Self(p)
    }
    fn mount(&self) -> String {
        format!("type=bind,src={},dst={TERMINATION_LOG}", self.0.display())
    }
}

impl Drop for HostFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `docker run` of `args` with the restrictions of a sandbox, `stdin` given and closed; its
/// output (both streams).
fn run(file: &HostFile, extra: &[&str], command: &[&str], stdin: &[u8]) -> String {
    let name = format!("ruum-fsize-{}", uuid::Uuid::now_v7().simple());
    let mount = file.mount();
    let mut args = vec![
        "run",
        "--rm",
        "-i",
        "--name",
        &name,
        "--label",
        LABEL,
        "--runtime",
        runtime(),
        "--user",
        "10078:10078",
        "--read-only",
        "--tmpfs",
        "/tmp:rw,size=16m",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--network",
        "none",
        "--memory",
        "512m",
        "--mount",
        &mount,
    ];
    args.extend(extra);
    args.extend(command);
    let mut child = Command::new("docker")
        .env("DOCKER_HOST", common::docker_host())
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("docker run");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    // A run that hangs is ended, so the test fails on its output instead of waiting for ever.
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let killer = std::thread::spawn({
        let name = name.clone();
        move || {
            if rx.recv_timeout(Duration::from_secs(120)).is_err() {
                let _ = docker(&["rm", "-f", &name]);
            }
        }
    });
    let out = child.wait_with_output().expect("docker run");
    let _ = tx.send(());
    let _ = killer.join();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn check(what: &str, out: &str) {
    let ctx = format!("{what} under {}:\n{out}", runtime());
    let num = |key: &str| -> u64 {
        out.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|l| l.strip_prefix('=')))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("no {key}: {ctx}"))
    };
    // The positive control: the file is writable, and a write under the limit is whole.
    assert_eq!(num("control"), 3 << 20, "{ctx}");
    // The plain writes reach the limit (so it is the limit that stopped them) and stop there.
    for way in ["write", "append", "pwrite", "after-raise"] {
        assert_eq!(num(way), LIMIT, "{way}: {ctx}");
    }
    for way in ["truncate", "fallocate"] {
        assert!(num(way) <= LIMIT, "{way}: {ctx}");
    }
    assert!(out.contains("node-error=EFBIG"), "{ctx}");
    assert!(
        out.lines().any(|l| l == "not-raised") && !out.lines().any(|l| l == "raised"),
        "{ctx}"
    );
    assert!(out.lines().any(|l| l == "done"), "{ctx}");
    eprintln!("{what}: RLIMIT_FSIZE holds under {}", runtime());
}

#[test]
fn an_app_cannot_grow_a_file_of_the_host_past_its_limit() {
    if !engine_or_skip("an_app_cannot_grow_a_file_of_the_host_past_its_limit") {
        return;
    }
    let Some(bin) = supervisor_bin() else {
        eprintln!("not run: no musl supervisor");
        return;
    };
    let launch = serde_json::to_vec(&Launch {
        v: LAUNCH_VERSION,
        argv: vec!["/bin/sh".into(), "-c".into(), script()],
        env: vec![("F".into(), TERMINATION_LOG.into())],
        redact: Vec::new(),
        token: None,
        pids_limit: None,
        file_size_limit: Some(LIMIT),
        token_poll_secs: None,
        token_key: None,
        app_jwks: None,
        visitor_env: Vec::new(),
        db_ca: None,
    })
    .unwrap();
    let mount = format!(
        "type=bind,src={},dst=/ruum/bin/ruum-supervisor,ro",
        bin.display()
    );
    let file = HostFile::new();
    let out = run(
        &file,
        &[
            "--mount",
            &mount,
            "--entrypoint",
            "/ruum/bin/ruum-supervisor",
            image(),
        ],
        &["run", "--launch-stdin", "--token-file", "/tmp/token"],
        &launch,
    );
    check("an app", &out);
}

#[test]
fn a_build_cannot_grow_a_file_of_the_host_past_its_limit() {
    if !engine_or_skip("a_build_cannot_grow_a_file_of_the_host_past_its_limit") {
        return;
    }
    // The command of the driver's own build pod, with this test's program in the place of the
    // fixed one (its last argument).
    let cfg = KubeBuilderConfig::new(
        "https://k",
        "registry.test:5000",
        "http://registry.test:5000",
        "10.0.0.2",
        8092,
        ChannelTls {
            cert_der: vec![1],
            pin: "sha256:00".into(),
        },
    );
    let identity = WorkloadIdentity {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
        environment: Environment::Live,
    };
    let pod = pod_body(
        &cfg,
        &PodInput {
            identity: &identity,
            build: uuid::Uuid::now_v7(),
            image: "registry.test:5000/ruum-base/node22@sha256:00",
            token: "t",
            channel: "https://10.0.0.2:8092/v1/builds/b",
            proxy_ip: None,
            build_command: None,
            limits: Limits {
                cpu_millis: 500,
                memory_bytes: 256 << 20,
                disk_bytes: LIMIT,
            },
            timeout: Duration::from_secs(60),
        },
    );
    let mut command: Vec<String> = pod["spec"]["containers"][0]["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    // The program starts a shell as the fixed program starts npm and the build command.
    *command.last_mut().unwrap() = "require('child_process').spawnSync('sh', ['-c', process.env.SCRIPT], { stdio: 'inherit' })".into();
    let file = HostFile::new();
    let env = format!("SCRIPT={}", script());
    let f = format!("F={TERMINATION_LOG}");
    let (first, rest) = command.split_first().unwrap();
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    let out = run(
        &file,
        &["-e", &env, "-e", &f, "--entrypoint", first, image()],
        &rest,
        b"",
    );
    check("a build", &out);
}

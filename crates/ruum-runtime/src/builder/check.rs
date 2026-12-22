//! The check build of a release (card EGRESS-1, `ruum-server build-check`): a small app with a real
//! npm dependency, whose build command also tries what a build must not reach. So one build pod
//! proves the package registry, the allow list and the credential on the live cluster, with no
//! account and no image pushed. It has no tenant: a fresh identity that no row names.

use super::oci::TarWriter;
use bytes::Bytes;
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::{BuildInput, Environment, Limits, RuntimeError, WorkloadIdentity};
use std::time::Duration;

const APP_YAML: &str = "runtime: node22\nstart: node check.js\nbuild: node check.js\n";

const PACKAGE: &str = r#"{
  "name": "ruum-build-check",
  "version": "1.0.0",
  "private": true,
  "dependencies": { "ms": "2.1.3" }
}
"#;

const LOCK: &str = r#"{
  "name": "ruum-build-check",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": { "name": "ruum-build-check", "version": "1.0.0", "dependencies": { "ms": "2.1.3" } },
    "node_modules/ms": {
      "version": "2.1.3",
      "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
      "integrity": "sha512-6FlzubTLZG3J2a/NVCAleEhjzq5oxgHyaCU9yYXvcLsvoVaHJq/s5xXI6/XXP6tz7R9xAOtHnSO/tXtF3WRTlA==",
      "license": "MIT"
    }
  }
}
"#;

/// Writes `check.txt` with one line per answer of the proxy: `<label> <status> <deny reason>`.
const CHECK: &str = r#"const http = require('http');
const fs = require('fs');
// The proxy as every build script gets it, and the egress proxy itself (nothing here has the
// credential for it).
const own = new URL(process.env.HTTPS_PROXY);
const bare = new URL('http://' + process.env.RUUM_BUILD_EGRESS);
const connect = (to, proxy) => new Promise((resolve) => {
  const req = http.request({ host: proxy.hostname, port: proxy.port, method: 'CONNECT', path: to, agent: false, timeout: 15000 });
  const done = (res, socket) => { (socket || res.socket).destroy(); resolve(res.statusCode + ' ' + (res.headers['x-ruum-egress-deny'] || '-')); };
  req.on('connect', done);
  req.on('response', (res) => done(res));
  req.on('timeout', () => req.destroy(new Error('timeout')));
  req.on('error', (e) => resolve('error ' + (e.code || e.message)));
  req.end();
});
// Whether a connection opens without the proxy.
const direct = (host, port) => new Promise((resolve) => {
  const s = require('net').connect({ host, port, timeout: 4000 });
  const end = (open) => { s.destroy(); resolve(open); };
  s.on('connect', () => end(true));
  s.on('timeout', () => end(false));
  s.on('error', () => end(false));
});
(async () => {
  const lines = ['dependency ' + (require('ms')('2 days') === 172800000 ? 'works' : 'differs')];
  lines.push('registry ' + await connect('registry.npmjs.org:443', own));
  lines.push('undeclared ' + await connect('example.com:443', own));
  lines.push('metadata ' + await connect('169.254.169.254:443', own));
  lines.push('anonymous ' + await connect('registry.npmjs.org:443', bare));
  const open = await Promise.all([direct('1.1.1.1', 443), direct('169.254.169.254', 80)]);
  lines.push('direct ' + (open.includes(true) ? 'open' : 'closed'));
  // No value of the environment is or holds a credential (64 hex digits).
  lines.push('credential ' + (Object.values(process.env).some((v) => /[0-9a-f]{64}/i.test(v)) ? 'shown' : 'hidden'));
  fs.writeFileSync('check.txt', lines.join('\n') + '\n');
})();
"#;

/// What `check.txt` must say, and what each line proves.
const WANT: [(&str, &str); 7] = [
    ("dependency works", "a build installs an npm dependency"),
    ("registry 200 -", "a build reaches the package registry"),
    ("undeclared 403 allow", "a build reaches no other host"),
    (
        "metadata 403 allow",
        "a build does not reach the metadata address",
    ),
    (
        "anonymous 407 credential",
        "a build's address without its credential opens nothing",
    ),
    (
        "direct closed",
        "a build reaches nothing around the proxy (the network policy of the build pods)",
    ),
    (
        "credential hidden",
        "the scripts of a build do not get its credential",
    ),
];

pub(crate) fn input() -> BuildInput {
    let mut tar = TarWriter::new();
    for (name, text) in [
        ("app.yaml", APP_YAML),
        ("package.json", PACKAGE),
        ("package-lock.json", LOCK),
        ("check.js", CHECK),
    ] {
        tar.file(name.as_bytes(), 0o644, text.as_bytes());
    }
    BuildInput {
        identity: WorkloadIdentity {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
            environment: Environment::Preview,
        },
        runtime: "node22".into(),
        archive: Bytes::from(tar.finish()),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 384 * 1024 * 1024,
            disk_bytes: 64 * 1024 * 1024,
        },
        timeout: Duration::from_secs(240),
    }
}

/// What the output of the check build proves; an error names the first answer that is wrong.
pub(crate) fn proved(output: &[u8]) -> Result<Vec<String>, RuntimeError> {
    let text = file(output, "check.txt")
        .ok_or_else(|| super::failed("the check build has no check.txt in its output"))?;
    let got: Vec<&str> = text.lines().collect();
    WANT.iter()
        .enumerate()
        .map(|(i, (want, what))| match got.get(i) {
            Some(g) if g == want => Ok((*what).to_owned()),
            g => Err(super::failed(format!(
                "{what}: got {:?}, want {want:?}",
                g.unwrap_or(&"nothing")
            ))),
        })
        .collect()
}

/// The text of a regular file `name` (with or without `./`) in a tar.
fn file(tar: &[u8], name: &str) -> Option<String> {
    let mut at = 0;
    while let Some(h) = tar.get(at..at + 512) {
        let field = |from: usize, len: usize| {
            let f = &h[from..from + len];
            let end = f.iter().position(|b| *b == 0).unwrap_or(len);
            String::from_utf8_lossy(&f[..end]).trim().to_owned()
        };
        let path = field(0, 100);
        if path.is_empty() {
            return None;
        }
        let size = usize::from_str_radix(&field(124, 12), 8).ok()?;
        let body = at + 512;
        if path.trim_start_matches("./") == name {
            let data = tar.get(body..body.checked_add(size)?)?;
            return Some(String::from_utf8_lossy(data).into_owned());
        }
        at = body.checked_add(size.div_ceil(512) * 512)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(check: &str) -> Vec<u8> {
        let mut t = TarWriter::new();
        t.file(b"./node_modules/ms/index.js", 0o644, &[b'x'; 700]);
        t.file(b"./check.txt", 0o644, check.as_bytes());
        t.finish()
    }

    #[test]
    fn only_the_wanted_answers_prove_it() {
        let good: Vec<&str> = WANT.iter().map(|(w, _)| *w).collect();
        assert_eq!(proved(&output(&good.join("\n"))).unwrap().len(), WANT.len());
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] = "undeclared 200 -";
            assert!(proved(&output(&bad.join("\n"))).is_err(), "{i}");
        }
        assert!(proved(&output(&good[..WANT.len() - 1].join("\n"))).is_err());
        let mut none = TarWriter::new();
        none.file(b"other.txt", 0o644, b"x");
        assert!(proved(&none.finish()).is_err());
        assert!(proved(b"").is_err());
    }

    #[test]
    fn the_check_build_is_a_valid_input() {
        input().validate().unwrap();
    }
}

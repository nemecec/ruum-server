//! The gateway's public app-token keys inside the sandboxes (card APP-KEYS, backlog P-97).
//!
//! An app checks its visitor's `Ruum-User` token with the public keys of the platform's
//! user-token key set. A sandbox has no route to the platform, so the runtime driver puts the
//! set into the sandbox as the file [`APP_JWKS_FILE`], sets [`APP_JWKS_FILE_ENV`] to its path and
//! writes the file again when the set changes, also for a run that lives
//! (`contracts/apps/runtime.openapi.yaml`, "The keys that check a visitor").
//!
//! [`AppKeys`] holds the set of now. The server fills it from the published key set and reads
//! that file again while it runs (`ruum_core::apps::key_files`); a driver reads it at each run
//! start and at each look for a change. The key set is public: it is no secret value, nothing
//! redacts it, and it never holds a private key ([`public_key_set`] copies the public members
//! only and refuses a set with a private one).
//!
//! The check needs more than the keys: the token's `iss`, `aud` and `env` that this app must
//! accept. [`AppKeys::visitor_env`] gives them for one run as [`ISSUER_ENV`], [`AUDIENCE_ENV`] and
//! [`ENV_ENV`] (card APP-ENV), so a sandbox gets the keys and these three together or neither.

use super::{Environment, WorkloadIdentity};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};

/// Where the driver puts the key set inside the sandbox (next to [`super::TOKEN_FILE`]).
pub const APP_JWKS_FILE: &str = "/var/run/ruum/app-jwks.json";

/// The environment variable that holds [`APP_JWKS_FILE`]. The platform sets it inside the
/// sandbox; a spec that sets it is `invalid_spec`. Joined from two parts as
/// [`super::TOKEN_FILE_ENV`]: it is no setting of the server.
pub const APP_JWKS_FILE_ENV: &str = concat!("RUUM_", "APP_JWKS_FILE");

/// The variables that say which visitor token the app accepts (`contracts/apps/README.md`): the
/// token's `iss`, `aud` and `env`. The platform sets them for each run; a spec that sets one is
/// `invalid_spec`. Joined from two parts as [`super::TOKEN_FILE_ENV`].
pub const ISSUER_ENV: &str = concat!("RUUM_", "ISSUER");
pub const AUDIENCE_ENV: &str = concat!("RUUM_", "AUDIENCE");
pub const ENV_ENV: &str = concat!("RUUM_", "ENV");

/// The variables of a sandbox that only the platform sets
/// ([`super::WorkloadSpec::validate`]).
pub const PLATFORM_ENV: [&str; 5] = [
    super::TOKEN_FILE_ENV,
    APP_JWKS_FILE_ENV,
    ISSUER_ENV,
    AUDIENCE_ENV,
    ENV_ENV,
];

/// The most keys of a set: what the SDK keeps (`sdk/node/packages/app/src/keys.ts`). A rotation
/// publishes at most 4 (`deploy/staging/k8s/jwks-rotate.sh`).
pub const MAX_APP_KEYS: usize = 16;

fn word(v: Option<&Value>, max: usize) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| {
        !s.is_empty()
            && s.len() <= max
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// One key set text from `sets` (JSON Web Key Sets), in their order, each `kid` once: the public
/// members of the Ed25519 keys only. Keys of another kind are left out. `Err`, without a value,
/// for a key with a private member, for no usable key and for more than [`MAX_APP_KEYS`].
pub fn public_key_set(sets: &[Value]) -> Result<String, String> {
    let mut kids: Vec<&str> = Vec::new();
    let mut keys = Vec::new();
    for set in sets {
        let list = set
            .get("keys")
            .and_then(Value::as_array)
            .ok_or("not a JSON Web Key Set")?;
        for k in list {
            if k.get("d").is_some() {
                return Err("a key of the set has a private member".to_owned());
            }
            if k.get("kty").and_then(Value::as_str) != Some("OKP")
                || k.get("crv").and_then(Value::as_str) != Some("Ed25519")
            {
                continue;
            }
            let (Some(kid), Some(x)) = (word(k.get("kid"), 128), word(k.get("x"), 43)) else {
                continue;
            };
            if x.len() != 43 || kids.contains(&kid) {
                continue;
            }
            kids.push(kid);
            keys.push(json!({
                "alg": "EdDSA", "crv": "Ed25519", "kid": kid, "kty": "OKP", "use": "sig", "x": x,
            }));
        }
    }
    if keys.is_empty() {
        return Err("the key set has no usable key".to_owned());
    }
    if keys.len() > MAX_APP_KEYS {
        return Err(format!("the key set has more than {MAX_APP_KEYS} keys"));
    }
    Ok(json!({ "keys": keys }).to_string())
}

/// The key set of now, shared by the reader of the published file and the runtime driver, and the
/// issuer of the tokens that these keys sign.
#[derive(Debug)]
pub struct AppKeys {
    issuer: String,
    text: RwLock<Arc<str>>,
}

impl AppKeys {
    /// The keys of `sets` ([`public_key_set`]) of `issuer`, the instance's origin: the `iss` that
    /// the app gateway and the core sign, without a trailing `/` as they do.
    pub fn new(issuer: &str, sets: &[Value]) -> Result<Self, String> {
        let issuer = issuer.trim_end_matches('/');
        if issuer.is_empty() {
            return Err("the issuer of the app tokens is empty".to_owned());
        }
        Ok(Self {
            issuer: issuer.to_owned(),
            text: RwLock::new(public_key_set(sets)?.into()),
        })
    }

    /// Replaces the set with the keys of `sets`. On an error the set of before stays.
    pub fn set(&self, sets: &[Value]) -> Result<(), String> {
        let text = public_key_set(sets)?;
        *self.text.write().unwrap_or_else(|e| e.into_inner()) = text.into();
        Ok(())
    }

    /// What the run of `id` must find in a visitor's token, as its environment (name, value).
    /// On Kubernetes it is made at each run start and never stored, so an app that was deployed
    /// before this existed gets it at its next start. The Docker driver sets it when it makes the
    /// container, and a wake starts the same container: the values of an instance never change.
    /// Public values: nothing redacts them.
    pub fn visitor_env(&self, id: &WorkloadIdentity) -> [(&'static str, String); 3] {
        use crate::{apps::runtime_tokens::expected_audience, identity::app_sign_in::AppEnv};
        let env = match id.environment {
            Environment::Live => AppEnv::Live,
            Environment::Preview => AppEnv::Preview,
        };
        [
            (ISSUER_ENV, self.issuer.clone()),
            (AUDIENCE_ENV, expected_audience(id.app, env, id.deployment)),
            (ENV_ENV, id.environment.as_str().to_owned()),
        ]
    }

    /// The text of the file now.
    pub fn text(&self) -> Arc<str> {
        self.text.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The `kid`s of the set now (public values, for the log).
    pub fn kids(&self) -> Vec<String> {
        serde_json::from_str::<Value>(&self.text())
            .ok()
            .and_then(|v| v.get("keys").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|k| k.get("kid").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::workload_tokens::Ed25519Key;

    #[test]
    fn the_set_holds_public_members_only_and_each_key_once() {
        let (a, b) = (Ed25519Key::generate(), Ed25519Key::generate());
        let mut noted = a.jwks();
        noted["keys"][0]["note"] = json!("internal");
        let text = public_key_set(&[noted, b.jwks(), a.jwks()]).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        let keys = v["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0]["kid"], a.kid);
        assert_eq!(keys[1]["kid"], b.kid);
        for k in keys {
            let mut names: Vec<&str> = k.as_object().unwrap().keys().map(String::as_str).collect();
            names.sort_unstable();
            assert_eq!(names, ["alg", "crv", "kid", "kty", "use", "x"]);
        }
    }

    /// A private key never reaches a sandbox: the whole set is refused, and the set of before
    /// stays.
    #[test]
    fn a_set_with_a_private_member_is_refused() {
        let (a, b) = (Ed25519Key::generate(), Ed25519Key::generate());
        let keys = AppKeys::new("https://ruum.test", &[a.jwks()]).unwrap();
        let mut private = b.jwks();
        private["keys"][0]["d"] = json!("c2VjcmV0LXNlZWQ");
        let e = keys.set(&[a.jwks(), private]).unwrap_err();
        assert!(e.contains("private") && !e.contains("c2VjcmV0"), "{e}");
        for bad in [json!({}), json!({ "keys": [] }), json!("x")] {
            assert!(keys.set(&[bad]).is_err());
        }
        assert_eq!(keys.kids(), std::slice::from_ref(&a.kid));
        keys.set(&[b.jwks(), a.jwks()]).unwrap();
        assert_eq!(keys.kids(), [b.kid, a.kid]);
    }

    /// Card APP-ENV: a live run and a preview of the same app accept different tokens, and the
    /// issuer is the one the signers write (no trailing `/`).
    #[test]
    fn a_run_is_told_which_tokens_it_accepts() {
        let keys = AppKeys::new("https://ruum.test/", &[Ed25519Key::generate().jwks()]).unwrap();
        let mut id = WorkloadIdentity {
            tenant: crate::ids::TenantId::new(),
            app: crate::ids::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
            environment: Environment::Live,
        };
        let want = |aud: String, env: &str| {
            [
                (ISSUER_ENV, "https://ruum.test".to_owned()),
                (AUDIENCE_ENV, aud),
                (ENV_ENV, env.to_owned()),
            ]
        };
        let live = format!("app:{}", id.app.0);
        assert_eq!(keys.visitor_env(&id), want(live.clone(), "live"));
        id.environment = Environment::Preview;
        let preview = format!("{live}/preview/{}", id.deployment);
        assert_eq!(keys.visitor_env(&id), want(preview, "preview"));
        assert!(AppKeys::new("/", &[Ed25519Key::generate().jwks()]).is_err());
    }

    #[test]
    fn too_many_keys_and_other_kinds_are_not_taken() {
        let many: Vec<Value> = (0..=MAX_APP_KEYS)
            .map(|_| Ed25519Key::generate().jwks())
            .collect();
        assert!(public_key_set(&many).is_err());
        assert!(public_key_set(&many[1..]).is_ok());
        let rsa = json!({ "keys": [{ "kty": "RSA", "kid": "r", "n": "AQ", "e": "AQAB" }] });
        assert!(public_key_set(std::slice::from_ref(&rsa)).is_err());
    }
}

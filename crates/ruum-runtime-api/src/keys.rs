//! The public key sets of the runtime API, read again while it runs (card RT-SEC, backlog
//! T-276).
//!
//! The runtime API checks workload and delegated tokens with the key set of
//! `RUUM_RUNTIME_WORKLOAD_JWKS_FILE` and the gateway's user tokens with the key set of
//! `RUUM_RUNTIME_USER_JWKS_FILE`. On staging both files come from the ConfigMap
//! `ruum-runtime-api-jwks`, which Kubernetes updates in the pod when the ConfigMap changes. A
//! new key therefore reaches the runtime API without a restart: [`spawn_reload`] reads both
//! files again every [`RELOAD_EVERY`] and takes a set that changed.
//!
//! The order of a key rotation (`deploy/staging/k8s/apply.sh`): the platform step first
//! publishes the new key next to the one that signs now, waits until every runtime API process
//! and every `ruum-server` process logged the new key's `kid` (the line "the key sets are
//! loaded"), and only then gives the signers (ruum-server, ruum-gateway) the new key. The core
//! checks workload tokens a second time and accepts the same published set
//! (`ruum_core::apps::workload_tokens`). So a token signed with the new key is accepted from its
//! first use, and a token signed with the old key still is until it expires.
//!
//! A file that cannot be read, is not JSON or has no usable key changes nothing: the last good
//! set stays (fail safe: a broken ConfigMap never empties the sets). The log names the `kid`s
//! only, never a key.

use std::sync::Arc;
use std::time::Duration;

pub use ruum_core::apps::key_files::{KeyFile, LOG_EVERY, RELOAD_EVERY, Reload, SharedKeys};

/// Logs the `kid`s of both sets: the platform step waits for this line with a new key's `kid`
/// before the signers get the new key (see the module docs).
pub fn log_loaded(workload: &SharedKeys, user: &SharedKeys) {
    tracing::info!(
        target: "ruum::runtime_api",
        workload_kids = %workload.kids().join(","),
        user_kids = %user.kids().join(","),
        "the key sets are loaded"
    );
}

/// Reads both files again every `every` while the process runs (see the module docs).
pub fn spawn_reload(
    workload: Arc<SharedKeys>,
    workload_file: KeyFile,
    user: Arc<SharedKeys>,
    user_file: KeyFile,
    every: Duration,
) -> tokio::task::JoinHandle<()> {
    let files = vec![(workload.clone(), workload_file), (user.clone(), user_file)];
    ruum_core::apps::key_files::spawn_reload(files, every, move || log_loaded(&workload, &user))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruum_core::apps::workload_tokens::WorkloadTokenIssuer;
    use ruum_core::runtime::{Environment, WorkloadIdentity};
    use serde_json::{Value, json};

    fn union(sets: &[Value]) -> Value {
        let keys: Vec<Value> = sets
            .iter()
            .flat_map(|s| s["keys"].as_array().cloned().unwrap_or_default())
            .collect();
        json!({ "keys": keys })
    }

    fn token(issuer: &WorkloadTokenIssuer) -> String {
        let identity = WorkloadIdentity {
            tenant: ruum_core::TenantId(uuid::Uuid::now_v7()),
            app: ruum_core::NodeId(uuid::Uuid::now_v7()),
            deployment: uuid::Uuid::now_v7(),
            environment: Environment::Live,
        };
        issuer.issue(&identity).unwrap().expose().to_owned()
    }

    fn accepted(keys: &SharedKeys, token: &str) -> bool {
        crate::token::verify_credential(token, &keys.get(), "https://ruum.test", false).is_ok()
    }

    /// Backlog T-276, the rotation order: the new key is in the set the runtime API uses (read
    /// again from its file, no restart) before anything signs with it; then tokens of both keys
    /// pass; once the old key leaves the file, only the new one does. A broken file changes
    /// nothing.
    #[test]
    fn a_new_key_is_accepted_before_it_signs() {
        let dir = std::env::temp_dir().join(format!("ruum-keys-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workload.json");
        let old = WorkloadTokenIssuer::generate("https://ruum.test");
        let new = WorkloadTokenIssuer::generate("https://ruum.test");
        let write = |v: &Value| std::fs::write(&path, v.to_string()).unwrap();
        write(&old.jwks());
        let mut file = KeyFile::new(path.clone());
        let keys = SharedKeys::new(file.load().unwrap());
        assert!(accepted(&keys, &token(&old)));
        // Before the rotation the new key is unknown.
        assert!(!accepted(&keys, &token(&new)));
        assert_eq!(file.reload(&keys), Reload::Same);
        // Step 1: the new key is published next to the old one, and the file is read again.
        write(&union(&[old.jwks(), new.jwks()]));
        assert_eq!(file.reload(&keys), Reload::Changed);
        let kids = keys.kids();
        assert_eq!(kids.len(), 2, "{kids:?}");
        // Step 2: only now does the signer use the new key: its first token passes, and the
        // tokens of the old key still do.
        assert!(accepted(&keys, &token(&new)), "the new key's first token");
        assert!(accepted(&keys, &token(&old)), "a token of the old key");
        // A broken or empty file keeps the last good set.
        for bad in ["", "not json", "{\"keys\":[]}"] {
            std::fs::write(&path, bad).unwrap();
            assert!(matches!(file.reload(&keys), Reload::Kept(_)), "{bad:?}");
            assert!(accepted(&keys, &token(&new)), "{bad:?}");
            assert!(accepted(&keys, &token(&old)), "{bad:?}");
        }
        std::fs::remove_file(&path).unwrap();
        assert!(
            matches!(file.reload(&keys), Reload::Kept(_)),
            "a missing file"
        );
        assert!(accepted(&keys, &token(&new)));
        // Step 3 (the next rotation): the old key leaves the file.
        write(&new.jwks());
        assert_eq!(file.reload(&keys), Reload::Changed);
        assert!(accepted(&keys, &token(&new)));
        assert!(!accepted(&keys, &token(&old)), "the old key left the set");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The reload task reads the files again by itself (no restart).
    #[tokio::test]
    async fn the_reload_task_takes_a_changed_file() {
        let dir = std::env::temp_dir().join(format!("ruum-keys-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let (wp, up) = (dir.join("workload.json"), dir.join("user.json"));
        let old = WorkloadTokenIssuer::generate("https://ruum.test");
        let new = WorkloadTokenIssuer::generate("https://ruum.test");
        std::fs::write(&wp, old.jwks().to_string()).unwrap();
        std::fs::write(&up, old.jwks().to_string()).unwrap();
        let (mut wf, mut uf) = (KeyFile::new(wp.clone()), KeyFile::new(up.clone()));
        let workload = Arc::new(SharedKeys::new(wf.load().unwrap()));
        let user = Arc::new(SharedKeys::new(uf.load().unwrap()));
        let task = spawn_reload(
            workload.clone(),
            wf,
            user.clone(),
            uf,
            Duration::from_millis(20),
        );
        std::fs::write(&wp, union(&[old.jwks(), new.jwks()]).to_string()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !accepted(&workload, &token(&new)) {
            assert!(
                std::time::Instant::now() < deadline,
                "the new key never arrived"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(accepted(&workload, &token(&old)));
        assert_eq!(user.kids().len(), 1, "the user set did not change");
        task.abort();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

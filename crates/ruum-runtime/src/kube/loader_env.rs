//! Records of the release before card SBX-2 keep `PATH` and `LD_*` of a manifest's `env` as plain
//! values, so a pod made from them hands these values to its readiness probe
//! ([`pod::steers_programs`]). A wake moves them into the sealed launch data first (Kimi round 2 of
//! SBX-2): the new run's pod is then as the pod of a new instance. The pod of a run that goes on
//! stays as it was made: its record is not touched before the next wake. Servers of the release
//! before read a moved record as one whose values are secret, so a rolling update and a rollback
//! work. The same holds for the address of the Kubernetes API in a manifest's `env` (card SBX-3).

use super::{Inner, KubeDriver, SEAL_TRIES, check_record_size, object_name, pod, seal};
use pod::Record;
use ruum_core::runtime::{InstanceId, RuntimeError};

impl Inner {
    /// Moves the values of `rec` (read at `rv`) into its seal, in memory; the caller writes the
    /// record. The new generation for the ledger after that write, or `None` when nothing moved.
    /// `Err(None)`: the record or its seal changed meanwhile, read it again.
    pub(super) async fn move_loader_env(
        &self,
        rec: &mut Record,
        rv: &str,
    ) -> Result<Option<(String, u64)>, Option<RuntimeError>> {
        let plain = |e: &pod::EnvRec| e.value.is_some() && pod::steers_programs(&e.name);
        if !rec.env.iter().any(plain) {
            return Ok(None);
        }
        let (now, now_rv, uid) = self.record_with_uid(rec.instance).await.map_err(Some)?;
        if now_rv != rv {
            return Err(None);
        }
        let mut s = self.unsealed(&now, &uid).ok_or_else(|| {
            Some(RuntimeError::Internal {
                reason: "an instance record's seal does not open or does not match it".to_owned(),
            })
        })?;
        if !self
            .fresh_gen(&now, &uid, s.generation)
            .await
            .map_err(Some)?
        {
            return Err(None);
        }
        for e in rec.env.iter_mut().filter(|e| plain(e)) {
            if let Some(v) = e.value.take() {
                s.env.push((e.name.clone(), v));
            }
        }
        s.generation += 1;
        s.digest = pod::fixed_digest(rec);
        rec.sealed = Some(
            seal::seal(self.key(), &object_name(rec.instance), &uid, &s)
                .map_err(|reason| Some(RuntimeError::Internal { reason }))?,
        );
        check_record_size(rec).map_err(Some)?;
        Ok(Some((uid, s.generation)))
    }
}

impl KubeDriver {
    /// For tests: rewrites the record of `id` as the release before card SBX-2 made it, with the
    /// values of `PATH` and `LD_*` plain.
    #[doc(hidden)]
    pub async fn make_loader_env_plain(&self, id: InstanceId) -> Result<(), RuntimeError> {
        let inner = &self.inner;
        let internal = |reason: &str| RuntimeError::Internal {
            reason: reason.to_owned(),
        };
        for _ in 0..SEAL_TRIES {
            let (mut rec, rv, uid) = inner.record_with_uid(id).await?;
            let mut s = inner
                .unsealed(&rec, &uid)
                .ok_or_else(|| internal("the seal does not open"))?;
            if !inner.fresh_gen(&rec, &uid, s.generation).await? {
                continue;
            }
            for e in &mut rec.env {
                if pod::steers_programs(&e.name)
                    && let Some(i) = s.env.iter().position(|(n, _)| *n == e.name)
                {
                    e.value = Some(s.env.remove(i).1);
                }
            }
            s.generation += 1;
            s.digest = pod::fixed_digest(&rec);
            rec.sealed = Some(
                seal::seal(inner.key(), &object_name(id), &uid, &s)
                    .map_err(|reason| internal(&reason))?,
            );
            if !inner.put(&rec, &rv).await? {
                continue;
            }
            inner.fresh_gen(&rec, &uid, s.generation).await?;
            return Ok(());
        }
        Err(internal("the record changed"))
    }
}

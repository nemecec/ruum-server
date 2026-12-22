//! Which release may write the permission schema to SpiceDB (card OPS-9, RELIABILITY-5; design
//! 12.7).
//!
//! A schema write replaces the whole schema, and every server start writes the one compiled into
//! it. In a rollout or after a rollback, servers of two releases start next to each other. So the
//! schema has a number ([`CONTRACT_SCHEMA_VERSION`]), Postgres holds the highest one that a server
//! wrote (`authz_schema_version`, migration 0072), and [`write_unless_newer`] writes only when no
//! newer one was written before. A server of the older release runs on the newer schema: a schema
//! change adds first, and removes a release later.

use super::spicedb::SpiceDbAuthz;
use crate::error::Result;
use async_trait::async_trait;
use sqlx::{Connection as _, PgConnection, PgPool};

/// The number of the contract schema ([`super::schema::CONTRACT_SCHEMA`]). Every change of a
/// definition, relation or permission in `contracts/authz/schema.zed` raises it by one and adds
/// its digest to the test `every_schema_change_has_a_new_number`.
pub const CONTRACT_SCHEMA_VERSION: i64 = 2;

/// The key of the advisory lock around the comparison and the write ("ruum-zed" in ASCII).
const LOCK_KEY: i64 = 0x7275_756d_2d7a_6564;

/// Where the schema goes: SpiceDB, or a fake in the tests.
#[async_trait]
pub trait SchemaTarget: Send + Sync {
    /// Replaces the schema.
    async fn write_schema(&self, schema: &str) -> Result<()>;
    /// The schema of now, if there is one.
    async fn read_schema(&self) -> Result<Option<String>>;
}

#[async_trait]
impl SchemaTarget for SpiceDbAuthz {
    async fn write_schema(&self, schema: &str) -> Result<()> {
        SpiceDbAuthz::write_schema(self, schema).await
    }

    async fn read_schema(&self) -> Result<Option<String>> {
        SpiceDbAuthz::read_schema(self).await
    }
}

/// What [`write_unless_newer`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaWrite {
    /// The schema of this release is written.
    Written,
    /// A newer release wrote its schema (this number); it stays.
    KeptNewer(i64),
}

/// Writes `schema` with the number `version`, unless a newer one was written before.
///
/// The comparison and the write run under an advisory lock on a connection of its own, which ends
/// with that connection, also when the process dies. The number is recorded before the write: a
/// start that stops in between leaves a record that keeps older releases away, and the next start
/// with the same number writes again.
pub async fn write_unless_newer(
    pool: &PgPool,
    target: &dyn SchemaTarget,
    version: i64,
    schema: &str,
) -> Result<SchemaWrite> {
    let mut conn = pool.acquire().await?.detach();
    let result = locked(&mut conn, target, version, schema).await;
    // Closing the connection gives the lock back.
    let _ = conn.close().await;
    result
}

async fn locked(
    conn: &mut PgConnection,
    target: &dyn SchemaTarget,
    version: i64,
    schema: &str,
) -> Result<SchemaWrite> {
    // For the whole connection: nobody else gets it. A start waits a minute at most for others.
    sqlx::query(
        "select set_config('ruum.system', 'on', false), set_config('lock_timeout', '60s', false)",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query("select pg_advisory_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut *conn)
        .await?;
    let recorded: Option<i64> = sqlx::query_scalar("select version from authz_schema_version")
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(newer) = recorded.filter(|r| *r > version) {
        // An empty SpiceDB (its database was made again) answers nothing at all: then this
        // release's schema is better than none. The record stays, and the newer release writes
        // its own at its next start.
        if target.read_schema().await?.is_some() {
            return Ok(SchemaWrite::KeptNewer(newer));
        }
    } else {
        sqlx::query(
            "insert into authz_schema_version (version) values ($1) \
             on conflict (one_row) do update set version = excluded.version, written_at = now()",
        )
        .bind(version)
        .execute(&mut *conn)
        .await?;
    }
    target.write_schema(schema).await?;
    Ok(SchemaWrite::Written)
}

#[cfg(test)]
mod tests {
    use super::super::schema::CONTRACT_SCHEMA;
    use super::*;
    use crate::error::Error;
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::sync::Notify;

    /// A schema store like SpiceDB's: one text, replaced as a whole.
    #[derive(Default)]
    struct Fake {
        schema: Mutex<Option<String>>,
        refuse: bool,
        /// Each write tells that it began, and takes a while.
        slow: bool,
        began: Notify,
    }

    impl Fake {
        fn now(&self) -> Option<String> {
            self.schema.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl SchemaTarget for Fake {
        async fn write_schema(&self, schema: &str) -> Result<()> {
            if self.slow {
                self.began.notify_one();
                tokio::time::sleep(Duration::from_millis(if schema == "one" { 500 } else { 0 }))
                    .await;
            }
            if self.refuse {
                return Err(Error::Internal("cannot delete relation".into()));
            }
            *self.schema.lock().unwrap() = Some(schema.to_string());
            Ok(())
        }

        async fn read_schema(&self) -> Result<Option<String>> {
            Ok(self.now())
        }
    }

    async fn recorded(pool: &PgPool) -> Option<i64> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let version = sqlx::query_scalar("select version from authz_schema_version")
            .fetch_optional(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        version
    }

    /// The previous release starts again next to the new one, or after a rollback.
    #[sqlx::test(migrations = "../../migrations")]
    async fn an_older_release_never_replaces_a_newer_schema(pool: PgPool) {
        let zed = Fake::default();
        for (version, text, did, after) in [
            (1, "one", SchemaWrite::Written, "one"),
            (2, "two", SchemaWrite::Written, "two"),
            (1, "one", SchemaWrite::KeptNewer(2), "two"),
            (2, "two", SchemaWrite::Written, "two"),
            (3, "three", SchemaWrite::Written, "three"),
        ] {
            let got = write_unless_newer(&pool, &zed, version, text)
                .await
                .unwrap();
            assert_eq!(got, did, "start with {version}");
            assert_eq!(zed.now().as_deref(), Some(after), "start with {version}");
        }
        assert_eq!(recorded(&pool).await, Some(3));
    }

    /// The write of the newer release failed or was cut off: the record keeps the older one
    /// away, and the next start of the newer release writes.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_write_that_failed_is_repeated_and_not_undone(pool: PgPool) {
        let zed = Fake {
            schema: Mutex::new(Some("one".into())),
            refuse: true,
            ..Fake::default()
        };
        assert!(write_unless_newer(&pool, &zed, 2, "two").await.is_err());
        assert_eq!(recorded(&pool).await, Some(2));
        let zed = Fake {
            refuse: false,
            ..zed
        };
        assert_eq!(
            write_unless_newer(&pool, &zed, 1, "one").await.unwrap(),
            SchemaWrite::KeptNewer(2)
        );
        write_unless_newer(&pool, &zed, 2, "two").await.unwrap();
        assert_eq!(zed.now().as_deref(), Some("two"));
    }

    /// An empty SpiceDB next to a record of a newer schema gets a schema, and the record stays.
    #[sqlx::test(migrations = "../../migrations")]
    async fn an_empty_engine_gets_a_schema_from_any_release(pool: PgPool) {
        write_unless_newer(&pool, &Fake::default(), 2, "two")
            .await
            .unwrap();
        let empty = Fake::default();
        assert_eq!(
            write_unless_newer(&pool, &empty, 1, "one").await.unwrap(),
            SchemaWrite::Written
        );
        assert_eq!(empty.now().as_deref(), Some("one"));
        assert_eq!(recorded(&pool).await, Some(2));
    }

    /// The newer release starts while the older one writes: the newer schema is there after it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn starts_at_the_same_time_end_with_the_newer_schema(pool: PgPool) {
        let zed = Fake {
            slow: true,
            ..Fake::default()
        };
        let (old, new) = tokio::join!(write_unless_newer(&pool, &zed, 1, "one"), async {
            zed.began.notified().await;
            write_unless_newer(&pool, &zed, 2, "two").await
        });
        old.unwrap();
        assert_eq!(new.unwrap(), SchemaWrite::Written);
        assert_eq!(zed.now().as_deref(), Some("two"));
        assert_eq!(recorded(&pool).await, Some(2));
    }

    /// A schema change without a new number would be written by both releases in turn. The digest
    /// leaves comments and white space out. Never change a line of the list: add one.
    #[test]
    fn every_schema_change_has_a_new_number() {
        let digests = [
            (
                1,
                "3b6f98f91bd14f0041e08169d7fc475c063bd29004eb0d25d9f11091ae8e2520",
            ),
            // PRIV-1 (run 42): the relation `public_user`.
            (
                2,
                "a72c9adab23374f2f8c234021f2c95da4c5d2575ab7349a3ab035cfc4063537c",
            ),
        ];
        let text = CONTRACT_SCHEMA
            .lines()
            .flat_map(|l| l.split("//").next().unwrap_or("").split_whitespace())
            .collect::<Vec<_>>()
            .join(" ");
        let now = hex::encode(Sha256::digest(text.as_bytes()));
        let (version, digest) = digests[digests.len() - 1];
        assert_eq!(
            (CONTRACT_SCHEMA_VERSION, now.as_str()),
            (version, digest),
            "contracts/authz/schema.zed changed: raise CONTRACT_SCHEMA_VERSION and add its digest here"
        );
        for (i, (v, _)) in digests.iter().enumerate() {
            assert_eq!(*v, i as i64 + 1, "the numbers have no gap");
        }
    }
}

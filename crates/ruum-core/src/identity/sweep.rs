//! The sweeper: deletes rows that have ended and that nothing reads again, so tables that
//! callers without sign-in can fill do not grow without bound.
//!
//! | Table | Deleted |
//! |---|---|
//! | `oauth_clients` | registrations older than [`UNUSED_CLIENT_DAYS`] days that never got a grant (migration: "Unused registrations are deleted after 30 days") |
//! | `oauth_codes` | expired codes (used or not) |
//! | `agent_oauth_spent_tokens` | spent refresh tokens of ended grants, and those spent more than `REFRESH_DAYS` days ago (card IDEMP-1) |
//! | `idempotency_keys` | expired keys |
//! | `sessions` | sessions that ended or expired more than [`OLD_SESSION_DAYS`] days ago |
//! | `session_tenants` | markers of sessions that ended or expired, or are gone (decision 0003-4) |
//! | `identity_link_flows` | expired identity-link flows (card A-34) |
//! | `public_query_limits` | expired 1-minute public query rate-limit windows older than 10 minutes (card PUBQ-2) |
//!
//! `ruum-server` runs [`run`] when it has a database.

use crate::error::Result;
use sqlx::PgPool;
use std::time::Duration;

/// Registrations without a grant are deleted after this many days.
pub const UNUSED_CLIENT_DAYS: i32 = 30;
/// Ended or expired sessions are kept this many days (for the session list), then deleted.
pub const OLD_SESSION_DAYS: i32 = 7;

/// What one sweep deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub oauth_clients: u64,
    pub oauth_codes: u64,
    pub oauth_spent_tokens: u64,
    pub idempotency_keys: u64,
    pub sessions: u64,
    pub session_tenants: u64,
    pub identity_link_flows: u64,
    pub public_query_limits: u64,
}

/// One sweep, in one system transaction.
pub async fn sweep(pool: &PgPool) -> Result<Swept> {
    crate::db_pool::with_maintenance_timeouts(sweep_here(pool)).await
}

async fn sweep_here(pool: &PgPool) -> Result<Swept> {
    let mut tx = pool.begin().await?;
    crate::db_pool::apply_maintenance_timeout(&mut tx).await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    let oauth_codes = sqlx::query("delete from oauth_codes where expires_at < now()")
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let oauth_clients = sqlx::query(
        "delete from oauth_clients c where c.created_at < now() - make_interval(days => $1) \
         and not exists (select 1 from agent_oauth_grants g where g.client_id = c.client_id)",
    )
    .bind(UNUSED_CLIENT_DAYS)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // A spent token is needed while its grant lives and the token itself could still be valid. The
    // triggers of migration 0077 delete the same rows, one grant at a time, in their own order:
    // this statement skips a row that one of them holds, so the two never wait for each other.
    let oauth_spent_tokens = sqlx::query(
        "delete from agent_oauth_spent_tokens where token_hash in (\
         select s.token_hash from agent_oauth_spent_tokens s join agent_oauth_grants g \
         on g.tenant_id = s.tenant_id and g.id = s.grant_id \
         where g.ended_at is not null or s.spent_at < now() - make_interval(days => $1) \
         for update of s skip locked)",
    )
    .bind(crate::agents::oauth::REFRESH_DAYS as i32)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let idempotency_keys = sqlx::query("delete from idempotency_keys where expires_at < now()")
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let sessions = sqlx::query(
        "delete from sessions where least(ended_at, expires_at) < now() - make_interval(days => $1)",
    )
    .bind(OLD_SESSION_DAYS)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // The first-use markers (decision 0003-4) are needed only while their session lives.
    let session_tenants = sqlx::query(
        "delete from session_tenants st where not exists (select 1 from sessions s \
         where s.id = st.session_id and s.ended_at is null and s.expires_at > now())",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let identity_link_flows =
        sqlx::query("delete from identity_link_flows where expires_at < now()")
            .execute(&mut *tx)
            .await?
            .rows_affected();
    // Expired 1-minute windows of shared public query limits (card PUBQ-2, migration 0041).
    let public_query_limits = sqlx::query(
        "delete from public_query_limits where window_start < now() - interval '10 minutes'",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(Swept {
        oauth_clients,
        oauth_codes,
        oauth_spent_tokens,
        idempotency_keys,
        sessions,
        session_tenants,
        identity_link_flows,
        public_query_limits,
    })
}

/// Sweeps every `every`, for ever. Errors are logged; the next round tries again.
pub async fn run(pool: PgPool, every: Duration) {
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        match sweep(&pool).await {
            Ok(s) if s != Swept::default() => tracing::info!(?s, "swept ended rows"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "the sweep failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[sqlx::test(migrations = "../../migrations")]
    async fn the_sweep_deletes_only_what_has_ended(pool: PgPool) {
        let (t, u) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, created_kind, created_by) \
             values ($1, 'test', 'personal', 'user', $2)",
        )
        .bind(t)
        .bind(u)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into users (id, tenant_id, email, email_verified, display_name) \
             values ($1, $2, 'sweep@example.test', true, 'x')",
        )
        .bind(u)
        .bind(t)
        .execute(&mut *tx)
        .await
        .unwrap();
        for (id, age_days) in [("ruum_client_old", 31), ("ruum_client_new", 1)] {
            sqlx::query(
                "insert into oauth_clients (client_id, client_name, redirect_uris, created_at) \
                 values ($1, 'c', array['http://127.0.0.1/cb'], now() - make_interval(days => $2))",
            )
            .bind(id)
            .bind(age_days)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        // Spent refresh tokens (card IDEMP-1): of a live grant a new and an old one, of an ended
        // grant a new one. Only the new one of the live grant stays.
        let agent = Uuid::now_v7();
        sqlx::query(
            "insert into agents (id, tenant_id, owner_id, name, scope_max_role, created_kind, \
             created_by) values ($1, $2, $3, 'bot', 'view', 'user', $3)",
        )
        .bind(agent)
        .bind(t)
        .bind(u)
        .execute(&mut *tx)
        .await
        .unwrap();
        for (ended, spent) in [
            (false, vec![(11u8, 1), (12u8, 31)]),
            (true, vec![(13u8, 1)]),
        ] {
            let grant = Uuid::now_v7();
            sqlx::query(
                "insert into agent_oauth_grants (id, tenant_id, agent_id, client_id, audience, \
                 created_kind, created_by, ended_at) values ($1, $2, $3, 'ruum_client_new', \
                 'https://x', 'user', $4, case when $5 then now() end)",
            )
            .bind(grant)
            .bind(t)
            .bind(agent)
            .bind(u)
            .bind(ended)
            .execute(&mut *tx)
            .await
            .unwrap();
            for (hash, age_days) in spent {
                sqlx::query(
                    "insert into agent_oauth_spent_tokens (token_hash, tenant_id, grant_id, \
                     spent_at) values ($1, $2, $3, now() - make_interval(days => $4))",
                )
                .bind(vec![hash; 32])
                .bind(t)
                .bind(grant)
                .bind(age_days)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
        }
        for (key, expires) in [("expired-key-1", "-1 hour"), ("live-key-0001", "1 hour")] {
            sqlx::query(
                "insert into idempotency_keys (tenant_id, actor, key, method, path, \
                 request_hash, expires_at) values ($1, $2, $3, 'POST', '/v1/x', '\\x00', \
                 now() + $4::interval)",
            )
            .bind(t)
            .bind(u)
            .bind(key)
            .bind(expires)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        for (hash, expires, ended) in [
            (1u8, "-10 days", None),
            (2u8, "10 days", Some("-8 days")),
            (3u8, "10 days", Some("-1 day")),
            (4u8, "10 days", None),
        ] {
            let session = Uuid::now_v7();
            sqlx::query(
                "insert into sessions (id, tenant_id, user_id, secret_hash, expires_at, ended_at) \
                 values ($1, $2, $3, $4, now() + $5::interval, now() + $6::interval)",
            )
            .bind(session)
            .bind(t)
            .bind(u)
            .bind(vec![hash; 32])
            .bind(expires)
            .bind(ended)
            .execute(&mut *tx)
            .await
            .unwrap();
            // A first-use marker of each session: only the one of the live session stays.
            sqlx::query("insert into session_tenants (tenant_id, session_id) values ($1, $2)")
                .bind(t)
                .bind(session)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        // A marker whose session row is gone.
        sqlx::query("insert into session_tenants (tenant_id, session_id) values ($1, $2)")
            .bind(t)
            .bind(Uuid::now_v7())
            .execute(&mut *tx)
            .await
            .unwrap();
        // Identity link flows (card A-34): one expired, one still valid.
        let live_session: Uuid = sqlx::query_scalar(
            "select id from sessions where user_id = $1 and ended_at is null \
             and expires_at > now() limit 1",
        )
        .bind(u)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        for (hash, offset) in [(21u8, "-5 minutes"), (22u8, "5 minutes")] {
            sqlx::query(
                "insert into identity_link_flows (state_hash, tenant_id, user_id, session_id, \
                 expires_at) values ($1, $2, $3, $4, now() + $5::interval)",
            )
            .bind(vec![hash; 32])
            .bind(t)
            .bind(u)
            .bind(live_session)
            .bind(offset)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        // Public query limit windows: one expired (>10 min old), one current.
        for (bucket, offset) in [("ip:old", "-15 minutes"), ("ip:new", "-1 minute")] {
            sqlx::query(
                "insert into public_query_limits (tenant_id, scope, bucket_key, window_start, count) \
                 values ($1, 'visitor', $2, now() + $3::interval, 1)",
            )
            .bind(t)
            .bind(bucket)
            .bind(offset)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();

        let swept = sweep(&pool).await.unwrap();
        assert_eq!(
            swept,
            Swept {
                oauth_clients: 1,
                oauth_codes: 0,
                oauth_spent_tokens: 2,
                idempotency_keys: 1,
                sessions: 2,
                session_tenants: 4,
                identity_link_flows: 1,
                public_query_limits: 1,
            }
        );
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let clients: Vec<String> = sqlx::query_scalar("select client_id from oauth_clients")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(clients, vec!["ruum_client_new".to_string()]);
        let keys: Vec<String> = sqlx::query_scalar("select key from idempotency_keys")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(keys, vec!["live-key-0001".to_string()]);
        let spent: Vec<Vec<u8>> =
            sqlx::query_scalar("select token_hash from agent_oauth_spent_tokens")
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        assert_eq!(spent, vec![vec![11u8; 32]]);
        let sessions: i64 = sqlx::query_scalar("select count(*) from sessions")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(sessions, 2);
        let markers: i64 = sqlx::query_scalar("select count(*) from session_tenants")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(markers, 1);
        drop(tx);
        assert_eq!(sweep(&pool).await.unwrap(), Swept::default());
    }
}

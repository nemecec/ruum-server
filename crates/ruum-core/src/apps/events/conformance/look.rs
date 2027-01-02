//! Card R-6d2: what the alarms and the meters read on both stores, and the mails to spaces that fill up.

use super::super::upkeep;
use super::super::watch::{Alarm, Counters, Gauges, MAX_DUE, MAX_RAN_OUT, Watch};
use super::*;
use crate::mailing::outbox;
use crate::tenants::mail::MemoryMailer;

const MINUTE: Duration = Duration::from_secs(60);
const DEAD: Outcome = Outcome::SubscriptionEnded;

/// The alarms of a first look.
async fn alarms(h: &Pair) -> Vec<Alarm> {
    let raised = upkeep::look(&*h.b, &mut Watch::default()).await;
    raised.iter().map(|r| r.alarm).collect()
}

/// Each number of the store follows what happens, and a system where all goes well raises no alarm.
pub(super) async fn gauges(h: &Pair) {
    let see = async || h.a.gauges().await.unwrap();
    assert_eq!(see().await, Gauges::default());
    let (t, u) = h.tenant().await;
    let [shop, app, other] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    h.a.publish(&event(t, shop), &limits()).await.unwrap();
    h.a.publish(&event(t, shop), &limits()).await.unwrap();
    assert_eq!(see().await.stored_bytes, h.seen(t).await.stored);
    assert!(see().await.oldest_due < MINUTE);
    assert_eq!(alarms(h).await, []);

    // Nobody claims. While one is delivered, nothing is late.
    h.age(MAX_DUE).await;
    let late = see().await.oldest_due;
    assert!(late >= MAX_DUE && late < MAX_DUE + MINUTE, "{late:?}");
    assert_eq!(alarms(h).await, [Alarm::OldestDue]);
    let c = h.claim(4).await.remove(0);
    assert_eq!(see().await.oldest_due, Duration::ZERO);
    h.a.start(&c.lease, LONG).await.unwrap().unwrap();
    h.a.done(&c.lease, Outcome::Delivered).await.unwrap();
    // The next one had its turn only now, however old it is.
    assert!(see().await.oldest_due < MINUTE);
    // An app that is not ready is not late either, until its wait is over.
    h.once(Outcome::OnHold).await;
    h.age(FIRST_HOLD / 2).await;
    assert_eq!(see().await.oldest_due, Duration::ZERO);
    h.age(FIRST_HOLD / 2 + MAX_DUE).await;
    assert_eq!(alarms(h).await, [Alarm::OldestDue]);

    // Two dead letters of one subscription are one, and an old one is none.
    h.once(DEAD).await;
    h.a.publish(&event(t, shop), &limits()).await.unwrap();
    h.once(DEAD).await;
    assert_eq!((see().await.dead, see().await.paused), (1, 0));
    h.subscribe(t, shop, &[other], TOPIC).await;
    for _ in 0..PAUSE_AFTER {
        h.a.publish(&event(t, shop), &limits()).await.unwrap();
        for c in h.claim(4).await {
            let bad = c.app == other;
            let outcome = if bad {
                failed("status")
            } else {
                Outcome::Delivered
            };
            h.a.done(&c.lease, outcome).await.unwrap();
        }
    }
    assert_eq!((see().await.dead, see().await.paused), (1, 1));
    h.age(DAY).await;
    assert_eq!(see().await.dead, 0);
    // A subscription that ended is not paused and not late.
    h.a.set_subscriptions(t, other, &[]).await.unwrap();
    let want = Gauges {
        stored_bytes: h.seen(t).await.stored,
        ..Gauges::default()
    };
    assert_eq!(see().await, want);
    assert_eq!(alarms(h).await, []);
}

/// A try whose server said nothing counts for the app; a claim that never started is none.
pub(super) async fn lost_tries(h: &Pair) {
    let (t, u) = h.tenant().await;
    let apps: [NodeId; 2] = h.apps(t, u).await;
    h.subscribe(t, apps[0], &apps[1..], TOPIC).await;
    h.a.publish(&event(t, apps[0]), &limits()).await.unwrap();
    let ran_out = || h.b.counters().counted()[0];
    let c = h.claim(4).await.remove(0);
    h.age(LONG).await;
    h.claim(4).await;
    assert_eq!((ran_out(), h.b.take_lost_tries()), (1, vec![]));
    assert!(h.a.start(&c.lease, LONG).await.unwrap().is_none());
    h.age(LONG).await;
    for n in 0..MAX_RAN_OUT - 2 {
        let c = h.claim(4).await.remove(0);
        h.a.start(&c.lease, LONG).await.unwrap().unwrap();
        assert_eq!(alarms(h).await, [], "{n}");
        h.age(LONG).await;
        h.claim(4).await;
        h.age(DAY / 2 + DAY / 8).await;
        let lost = LostTry {
            tenant: t,
            app: apps[1],
        };
        assert_eq!(h.b.take_lost_tries(), [lost], "{n}");
        assert!(h.b.take_lost_tries().is_empty(), "once");
    }
    assert_eq!(h.claim(4).await.len(), 1);
    assert_eq!(alarms(h).await, [Alarm::RanOut]);
}

/// The store cannot be read: that is an alarm of its own.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_store_that_does_not_answer(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let mut watch = Watch::default();
    pool.close().await;
    for _ in 0..2 {
        assert_eq!(upkeep::look(&*h.a, &mut watch).await, []);
    }
    let raised = upkeep::look(&*h.a, &mut watch).await;
    assert_eq!(raised[0].alarm, Alarm::NoState);
    assert!(h.a.claim(&round(4)).await.is_err());
}

/// A round whose leases cannot be ended stops in time and is counted; the next round ends them all.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_ending_leases_has_a_bound(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let store = PgEventStore::new(pool.clone()).with_timeouts(Duration::from_millis(500));
    const SPACES: usize = 12;
    for _ in 0..SPACES {
        let (t, u) = h.tenant().await;
        let [shop, app] = h.apps(t, u).await;
        h.subscribe(t, shop, &[app], TOPIC).await;
        h.a.publish(&event(t, shop), &limits()).await.unwrap();
    }
    assert_eq!(h.claim(4).await.len(), SPACES);
    h.age(LONG).await;
    let mut held = system(&pool).await;
    for sql in [
        "select 1 from app_event_usage for update",
        "select 1 from app_event_subscriptions for update",
    ] {
        sqlx::query(sql).execute(&mut *held).await.unwrap();
    }
    let began = std::time::Instant::now();
    let claimed = store.claim(&round(4)).await.unwrap().0;
    // Without the bound: six seconds.
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(claimed, []);
    let counted = |c: &Counters| (c.counted()[0], c.counted()[1]);
    let (ran_out, failed) = counted(store.counters());
    assert!(
        ran_out == 0 && (5..SPACES as u64).contains(&failed),
        "{failed}"
    );
    held.rollback().await.unwrap();
    assert_eq!(store.claim(&round(4)).await.unwrap().0.len(), SPACES);
    assert_eq!(counted(store.counters()), (SPACES as u64, failed));
}

/// A person of the space with a role and an address, which their provider confirms or not.
async fn person(pool: &sqlx::PgPool, t: TenantId, role: &str, confirmed: bool) -> String {
    let (id, mut tx) = (Uuid::now_v7(), system(pool).await);
    let email = format!("{role}-{id}@example.test");
    for sql in [
        "insert into users (id, tenant_id, email, email_verified, display_name) \
         values ($1, $2, $3, true, 'x') returning $4::text, $5::bool",
        "insert into identities (id, tenant_id, user_id, issuer, subject, email, email_verified) \
         values ($1, $2, $1, 'https://idp.ruum.test', $1::text, $3, $5) returning $4::text",
        "insert into memberships (tenant_id, user_id, role, content_role, created_kind, created_by) \
         values ($2, $1, $4::member_role, case when $4 = 'member' then 'manage'::grant_role end, \
         'user', $1) returning $3::text, $5::bool",
    ] {
        sqlx::query(sql)
            .bind(id)
            .bind(t)
            .bind(&email)
            .bind(role)
            .bind(confirmed)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    email
}

/// Gives the tenant events of its first app with one delivery each in `state`, which take `bytes`.
async fn fill(pool: &sqlx::PgPool, t: TenantId, bytes: i64, state: &str) {
    const EACH: i64 = 100_000;
    let mut tx = system(pool).await;
    let n = bytes / EACH;
    // The first event has what is left over.
    let sql = "with s as (select id, target_app_id from app_event_subscriptions where tenant_id = $1), \
         e as (insert into app_events (tenant_id, id, source_app_id, topic, scope, content, bytes, \
                 content_hash, subscribers, open, published_at) \
             select $1, gen_random_uuid(), s.target_app_id, $2, $3, \
                 convert_to(repeat('x', x.size), 'UTF8'), x.size, decode(repeat('01', 32), 'hex'), 1, \
                 case when $4 = 'delivered' then 0 else 1 end, clock_timestamp() \
             from s, (select ($6::bigint - 1024 + case when i = 1 then $7::bigint else 0 end)::int as size \
                      from generate_series(1, $5) i) x returning id), \
         d as (insert into app_event_deliveries (tenant_id, id, subscription_id, event_id, state, \
                 next_try, queued_at, finished_at) \
             select $1, gen_random_uuid(), s.id, e.id, $4, now(), now(), \
                 case when $4 <> 'waiting' then now() end from s, e), \
         w as (update app_event_subscriptions set waiting = waiting + $5 \
             where tenant_id = $1 and $4 = 'waiting') \
         insert into app_event_usage as u (tenant_id, stored_bytes) values ($1, $5 * $6 + $7) \
         on conflict (tenant_id) do update set stored_bytes = u.stored_bytes + excluded.stored_bytes";
    sqlx::query(sql)
        .bind(t)
        .bind(TOPIC)
        .bind(SCOPE)
        .bind(state)
        .bind(n as i32)
        .bind(EACH)
        .bind(bytes % EACH)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// A space on the free plan, where one app listens to another.
async fn free_space(h: &Pair, pool: &sqlx::PgPool) -> TenantId {
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let mut tx = system(pool).await;
    sqlx::query("update tenants set plan = 'free' where id = $1")
        .bind(t)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    t
}

/// Only what no publish can free counts: a space full of delivered events is well, and hears nothing.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_space_full_of_delivered_events_hears_nothing(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let cap = EventLimits::of(Plan::Free).bytes(0);
    let t = free_space(&h, &pool).await;
    person(&pool, t, "owner", true).await;
    fill(&pool, t, cap / 2, "delivered").await;
    fill(&pool, t, cap / 2, "waiting").await;
    assert_eq!(h.seen(t).await.stored, cap);
    assert_eq!(h.a.warn_filling().await.unwrap(), 0);
    // Waiting events and dead letters count together.
    fill(&pool, t, nearly(cap) - cap / 2 - 1, "dead").await;
    h.seen(t).await;
    assert_eq!(h.a.warn_filling().await.unwrap(), 0);
    let mut tx = system(&pool).await;
    sqlx::query(
        "with s as (select id from app_event_subscriptions where tenant_id = $1), \
              u as (update app_event_usage set stored_bytes = stored_bytes + 512 where tenant_id = $1) \
         insert into app_event_deliveries (tenant_id, id, subscription_id, seq, state, next_try, \
                 queued_at, finished_at) \
         select $1, gen_random_uuid(), s.id, 7, 'dead', now(), now(), now() from s",
    )
    .bind(t)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    h.seen(t).await;
    assert_eq!(h.a.warn_filling().await.unwrap(), 1);
}

/// When nobody of the space has an address, it is asked again the next day, not the next week.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_space_without_an_address_is_asked_again_the_next_day(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let t = free_space(&h, &pool).await;
    fill(&pool, t, EventLimits::of(Plan::Free).bytes(0), "dead").await;
    person(&pool, t, "owner", false).await;
    assert_eq!(h.a.warn_filling().await.unwrap(), 0);
    person(&pool, t, "owner", true).await;
    for (wait, told) in [(DAY - MINUTE, 0), (MINUTE, 1)] {
        told_ago(&pool, wait).await;
        assert_eq!(h.a.warn_filling().await.unwrap(), told, "{wait:?}");
    }
}

/// Lets `wait` go by since the last mails.
async fn told_ago(pool: &sqlx::PgPool, wait: Duration) {
    let mut tx = system(pool).await;
    sqlx::query("update app_event_usage set warned_at = warned_at - make_interval(secs => $1)")
        .bind(wait.as_secs_f64())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// The owners and admins of a space hear that events which nobody took fill its storage: once a week, nobody
/// else, and only with an address that is theirs.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_full_space_tells_the_people_who_run_it(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let cap = EventLimits::of(Plan::Free).bytes(0);
    let mut people = Vec::new();
    for share in [nearly(cap) - 1, nearly(cap)] {
        let t = free_space(&h, &pool).await;
        people.push((t, person(&pool, t, "owner", true).await));
        person(&pool, t, "member", true).await;
        person(&pool, t, "admin", false).await;
        fill(&pool, t, share, "dead").await;
        assert_eq!(h.seen(t).await.stored, share);
    }
    let (full, owner) = people.remove(1);
    let admin = person(&pool, full, "admin", true).await;
    let (a, b) = tokio::join!(h.a.warn_filling(), h.b.warn_filling());
    assert_eq!(a.unwrap() + b.unwrap(), 1, "one server tells them");
    assert_eq!(h.a.warn_filling().await.unwrap(), 0);

    // The admin loses the role before the mail goes out.
    let mut tx = system(&pool).await;
    sqlx::query(
        "update memberships set role = 'member', content_role = 'manage' where tenant_id = $1 \
         and user_id = (select id from users where email = $2)",
    )
    .bind(full)
    .bind(&admin)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mailer = MemoryMailer::default();
    let round = outbox::run_once(&pool, &mailer, "https://ruum.example").await;
    let round = round.unwrap();
    assert_eq!((round.sent, round.dropped), (1, 1));
    let mail = mailer.sent().remove(0);
    assert_eq!(mail.to, owner);
    assert!(mail.body.contains("80 %"), "{}", mail.body);

    for (wait, told) in [(WARN_EVERY - MINUTE, 0), (MINUTE, 1)] {
        told_ago(&pool, wait).await;
        assert_eq!(h.a.warn_filling().await.unwrap(), told, "{wait:?}");
    }
}

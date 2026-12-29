//! Both stores of the feed, with the same transactions: opened, written and committed in any
//! order.

use super::memory::MemoryGatewayInvalidations;
use super::postgres::{PgGatewayInvalidations, record_in};
use super::*;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeSet;

/// A store and its transactions.
#[async_trait]
trait World: Send + Sync {
    type Tx: Send;
    async fn begin(&self, tenant: TenantId) -> Self::Tx;
    async fn record(&self, tx: &mut Self::Tx, inv: NewInvalidation);
    async fn commit(&self, tx: Self::Tx);
    /// How many rows are there.
    async fn rows(&self) -> usize;
    fn store(&self) -> Arc<dyn GatewayInvalidationStore>;

    async fn write(&self, inv: NewInvalidation) {
        let mut tx = self.begin(inv.tenant_id).await;
        self.record(&mut tx, inv).await;
        self.commit(tx).await;
    }

    fn feed(&self) -> GatewayFeed {
        GatewayFeed::new(self.store())
    }
}

struct Memory(Arc<MemoryGatewayInvalidations>);

#[async_trait]
impl World for Memory {
    type Tx = u64;
    async fn begin(&self, _: TenantId) -> u64 {
        self.0.begin()
    }
    async fn record(&self, tx: &mut u64, inv: NewInvalidation) {
        self.0.record_in(*tx, inv);
    }
    async fn commit(&self, tx: u64) {
        self.0.commit(tx);
    }
    async fn rows(&self) -> usize {
        self.0.all().len()
    }
    fn store(&self) -> Arc<dyn GatewayInvalidationStore> {
        self.0.clone()
    }
}

struct Pg(PgPool, Arc<PgGatewayInvalidations>);

#[async_trait]
impl World for Pg {
    type Tx = Transaction<'static, Postgres>;
    async fn begin(&self, tenant: TenantId) -> Self::Tx {
        crate::journal::postgres::begin_tenant(&self.0, tenant)
            .await
            .unwrap()
    }
    async fn record(&self, tx: &mut Self::Tx, inv: NewInvalidation) {
        record_in(tx, &inv).await.unwrap();
    }
    async fn commit(&self, tx: Self::Tx) {
        tx.commit().await.unwrap();
    }
    async fn rows(&self) -> usize {
        let mut tx = self.0.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let n: i64 = sqlx::query_scalar("select count(*) from gateway_invalidations")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        n as usize
    }
    fn store(&self) -> Arc<dyn GatewayInvalidationStore> {
        self.1.clone()
    }
}

/// The limits of the stores under test: three items, three workspaces, 40 rows.
const ITEMS: usize = 3;
const SCAN: usize = 40;

fn memory() -> Memory {
    Memory(Arc::new(MemoryGatewayInvalidations::with_limits(
        ITEMS, SCAN,
    )))
}

fn postgres(pool: PgPool) -> Pg {
    let store = PgGatewayInvalidations::with_limits(pool.clone(), ITEMS, SCAN);
    Pg(pool, Arc::new(store))
}

macro_rules! both {
    ($($name:ident),* $(,)?) => {
        mod in_memory { $(
            #[tokio::test]
            async fn $name() { super::$name(super::memory()).await }
        )* }
        mod in_postgres { $(
            #[sqlx::test(migrations = "../../migrations")]
            async fn $name(pool: sqlx::PgPool) { super::$name(super::postgres(pool)).await }
        )* }
    };
}

both!(
    commits_in_another_order_are_all_seen,
    more_than_an_answer_holds_is_never_missed,
    a_transaction_open_for_long_holds_nothing_up,
    a_reader_that_missed_swept_rows_starts_again,
    a_transaction_adds_a_row_once,
    waiting_readers_hear_of_a_commit_and_share_one_look,
    a_cursor_that_is_not_ours_does_no_harm,
);

fn key(tenant: TenantId) -> NewInvalidation {
    NewInvalidation::partner_key_revoked(tenant, None, Uuid::now_v7())
}

async fn read(feed: &GatewayFeed, cursor: &mut String) -> FeedPage {
    let page = feed.wait_after(cursor, Duration::ZERO).await.unwrap();
    cursor.clone_from(&page.cursor);
    page
}

/// Rule 2: the first transaction commits last. A number counted up by the rows would hide it.
async fn commits_in_another_order_are_all_seen(w: impl World) {
    let feed = w.feed();
    let (a, b) = (TenantId::new(), TenantId::new());
    let (first, second) = (key(a), key(b));
    let mut cursor = feed.latest().await.unwrap().cursor;
    let mut tx1 = w.begin(a).await;
    w.record(&mut tx1, first.clone()).await;
    let mut tx2 = w.begin(b).await;
    w.record(&mut tx2, second.clone()).await;
    w.commit(tx2).await;

    // The open transaction holds the second one up for nobody.
    assert_eq!(read(&feed, &mut cursor).await.items, [second.item(None)]);
    assert_eq!(read(&feed, &mut cursor).await.items, []);
    w.commit(tx1).await;
    assert_eq!(read(&feed, &mut cursor).await.items, [first.item(None)]);
    assert_eq!(read(&feed, &mut cursor).await.items, []);
    assert_eq!(feed.resyncs(), 0);
}

/// Card, point 2: more than two answers full of rows, in several transactions, one of which
/// commits late. Every tenant with a change is named and the reader gets on with every answer.
async fn more_than_an_answer_holds_is_never_missed(w: impl World) {
    let feed = w.feed();
    let tenants: Vec<TenantId> = (0..3).map(|_| TenantId::new()).collect();
    let mut cursor = feed.latest().await.unwrap().cursor;
    let late = TenantId::new();
    let mut open = w.begin(late).await;
    for _ in 0..3 * ITEMS {
        w.record(&mut open, key(late)).await;
    }
    for t in &tenants {
        let mut tx = w.begin(*t).await;
        for _ in 0..ITEMS {
            w.record(&mut tx, key(*t)).await;
        }
        w.commit(tx).await;
    }
    let named = |page: &FeedPage| -> BTreeSet<TenantId> {
        assert!(page.items.iter().all(|i| i.kind == "tenant_changed"));
        page.items.iter().map(|i| i.tenant_id).collect()
    };
    let page = read(&feed, &mut cursor).await;
    assert_eq!(page.items.len(), 3);
    assert_eq!(named(&page), tenants.iter().copied().collect());
    assert_eq!(read(&feed, &mut cursor).await.items, []);
    w.commit(open).await;
    let page = read(&feed, &mut cursor).await;
    assert_eq!((page.items.len(), named(&page)), (1, [late].into()));
    assert_eq!(read(&feed, &mut cursor).await.items, []);

    // The host names stay: a gateway keeps "no such domain" without a workspace.
    let mut tx = w.begin(late).await;
    let domain = NewInvalidation::domain_changed(late, Some(NodeId::new()), Some("a.example.test"));
    w.record(&mut tx, domain).await;
    for _ in 0..=ITEMS {
        w.record(&mut tx, key(late)).await;
    }
    w.commit(tx).await;
    let page = read(&feed, &mut cursor).await;
    let hosts: Vec<_> = page
        .items
        .iter()
        .filter_map(|i| i.host.as_deref())
        .collect();
    assert_eq!((page.items.len(), hosts), (2, vec!["a.example.test"]));
    assert_eq!(feed.resyncs(), 0);

    // Exactly as many items as fit are named one by one.
    let mut tx = w.begin(late).await;
    let mut wanted = Vec::new();
    for _ in 0..ITEMS {
        let k = key(late);
        wanted.push(k.item(None).target_id);
        w.record(&mut tx, k).await;
    }
    w.commit(tx).await;
    let mut got: Vec<_> = read(&feed, &mut cursor)
        .await
        .items
        .iter()
        .map(|i| i.target_id)
        .collect();
    got.sort();
    assert_eq!(got, wanted);

    // Too many tenants, or too many rows to look at: the reader starts again, once.
    for _ in 0..=ITEMS {
        w.write(key(TenantId::new())).await;
    }
    assert!(read(&feed, &mut cursor).await.resync);
    assert_eq!(read(&feed, &mut cursor).await.items, []);
    let mut tx = w.begin(late).await;
    for _ in 0..=SCAN {
        w.record(&mut tx, key(late)).await;
    }
    w.commit(tx).await;
    assert!(read(&feed, &mut cursor).await.resync);
    let page = read(&feed, &mut cursor).await;
    assert!(!page.resync && page.items.is_empty());
}

/// Card, point 3: a transaction stays open for hours. The rows of the others are swept, nobody
/// starts again because of it, and its row arrives when it commits.
async fn a_transaction_open_for_long_holds_nothing_up(w: impl World) {
    let feed = w.feed();
    let store = w.store();
    let t = TenantId::new();
    let mut cursor = feed.latest().await.unwrap().cursor;
    let mut open = w.begin(t).await;
    let last = key(t);
    w.record(&mut open, last.clone()).await;
    for _ in 0..6 {
        let k = key(t);
        w.write(k.clone()).await;
        assert_eq!(read(&feed, &mut cursor).await.items, [k.item(None)]);
        store.sweep(Duration::ZERO, 100).await.unwrap();
        assert!(w.rows().await <= 2, "the rows are swept");
        assert_eq!(read(&feed, &mut cursor).await.items, []);
    }
    w.commit(open).await;
    // A sweep that began before the commit does not take the row away.
    store.sweep(Duration::ZERO, 100).await.unwrap();
    assert_eq!(read(&feed, &mut cursor).await.items, [last.item(None)]);
    assert_eq!(feed.resyncs(), 0);
    for _ in 0..2 {
        store.sweep(Duration::ZERO, 100).await.unwrap();
        assert!(!read(&feed, &mut cursor).await.resync);
    }
    assert_eq!(w.rows().await, 0);
}

/// Rule 7: rows go in small batches, only when they are old, and a reader that did not see them
/// starts again.
async fn a_reader_that_missed_swept_rows_starts_again(w: impl World) {
    let feed = w.feed();
    let store = w.store();
    let t = TenantId::new();
    let mut away = feed.latest().await.unwrap().cursor;
    let mut tx = w.begin(t).await;
    for _ in 0..5 {
        w.record(&mut tx, key(t)).await;
    }
    w.commit(tx).await;
    // The first sweep only remembers the moment, and a young row stays.
    assert_eq!(store.sweep(SWEEP_AGE, 2).await.unwrap(), 0);
    // Read after that moment, as every reader that is not away for minutes. The numbers of
    // Postgres count the transactions of all databases of the server.
    let mut here = feed.latest().await.unwrap().cursor;
    assert_eq!(store.sweep(SWEEP_AGE, 2).await.unwrap(), 0);
    assert_eq!(w.rows().await, 5);
    let page = feed.wait_after(&away, Duration::ZERO).await.unwrap();
    assert!(!page.resync);
    for (gone, left) in [(2, 3), (2, 1), (1, 0)] {
        assert_eq!(store.sweep(Duration::ZERO, 2).await.unwrap(), gone);
        assert_eq!(w.rows().await, left);
        assert!(
            feed.wait_after(&away, Duration::ZERO).await.unwrap().resync,
            "after the first batch too"
        );
        assert!(!read(&feed, &mut here).await.resync);
    }
    assert!(read(&feed, &mut away).await.resync);
    assert!(!read(&feed, &mut away).await.resync, "only once");
}

/// Card, point 4: a transaction that gives a thousand rights adds one row.
async fn a_transaction_adds_a_row_once(w: impl World) {
    let feed = w.feed();
    let (t, app) = (TenantId::new(), NodeId::new());
    let mut cursor = feed.latest().await.unwrap().cursor;
    let mut tx = w.begin(t).await;
    for _ in 0..100 {
        w.record(&mut tx, NewInvalidation::app_roles_changed(t, app))
            .await;
        w.record(&mut tx, NewInvalidation::moved_changed(t)).await;
    }
    w.commit(tx).await;
    assert_eq!(w.rows().await, 2);
    assert_eq!(read(&feed, &mut cursor).await.items.len(), 2);
    // The next transaction adds its own.
    w.write(NewInvalidation::moved_changed(t)).await;
    assert_eq!(read(&feed, &mut cursor).await.items.len(), 1);
}

/// Card, point 1: ten readers that wait and come back cost one look every 250 ms together, hear
/// of a commit within a second, and nothing looks when nobody waits.
async fn waiting_readers_hear_of_a_commit_and_share_one_look(w: impl World) {
    const READERS: u64 = 10;
    const ROUNDS: usize = 4;
    let feed = Arc::new(w.feed());
    let cursor = feed.latest().await.unwrap().cursor;
    let mut readers = tokio::task::JoinSet::new();
    let (heard, mut hears) = tokio::sync::mpsc::unbounded_channel();
    for _ in 0..READERS {
        let (feed, mut cursor, heard) = (feed.clone(), cursor.clone(), heard.clone());
        readers.spawn(async move {
            for _ in 0..ROUNDS {
                let page = feed.wait_after(&cursor, Duration::from_secs(30)).await;
                let page = page.unwrap();
                assert!(!page.resync);
                heard.send(page.items).unwrap();
                cursor = page.cursor;
            }
        });
    }
    tokio::time::sleep(LOOK_EVERY * 3).await;
    let (looks, began) = (feed.looks(), std::time::Instant::now());
    for _ in 0..ROUNDS {
        let k = key(TenantId::new());
        let written = std::time::Instant::now();
        w.write(k.clone()).await;
        for _ in 0..READERS {
            assert_eq!(hears.recv().await.unwrap(), [k.item(None)]);
        }
        assert!(written.elapsed() < Duration::from_secs(1));
    }
    while let Some(done) = readers.join_next().await {
        done.unwrap();
    }
    // A few more, for a reader that a busy computer made miss a look.
    let every = (began.elapsed().as_millis() / LOOK_EVERY.as_millis()) as u64 + 1;
    let looked = feed.looks() - looks;
    assert!(looked <= every + READERS, "{looked} looks, {every} periods");

    let looks = feed.looks();
    tokio::time::sleep(LOOK_EVERY * 3).await;
    assert_eq!(feed.looks(), looks, "nobody waits");

    // A wait without news ends in time, and its cursor goes on.
    let mut cursor = feed.latest().await.unwrap().cursor;
    let page = feed
        .wait_after(&cursor, Duration::from_millis(600))
        .await
        .unwrap();
    assert!(!page.resync && page.items.is_empty());
    cursor.clone_from(&page.cursor);
    assert_eq!(read(&feed, &mut cursor).await.items, []);
}

/// Card, point 7: a cursor from the future (the database was restored) and one of another
/// release start again once; a broken one is refused.
async fn a_cursor_that_is_not_ours_does_no_harm(w: impl World) {
    let feed = w.feed();
    let here = feed.latest().await.unwrap().cursor;
    let Cursor::After(here) = Cursor::read(&here) else {
        panic!("{here}");
    };
    let future = Place {
        seen: Snapshot::new((1 << 40) + 9, vec![]),
        ..here.clone()
    };
    // From before a restore, when the restored database has gone past the number since: a row
    // that this reader never got has a smaller number.
    let restored = Place {
        origin: "another".into(),
        ..here
    };
    for mut cursor in [
        future.cursor(),
        restored.cursor(),
        "gw7.something".to_owned(),
    ] {
        assert!(read(&feed, &mut cursor).await.resync, "{cursor}");
        assert!(!read(&feed, &mut cursor).await.resync);
    }
    for bad in [
        "",
        "gw2.",
        "gw2.1:9:",
        "gw2.a.9:1:",
        "gw2.a.0:9:",
        "gw2.a.4294967296:4294967296:",
        "%",
    ] {
        let e = feed.wait_after(bad, Duration::ZERO).await.unwrap_err();
        assert!(matches!(e, Error::Api(e) if e.code == ErrorCode::BadRequest));
    }
}

/// The database is restored while a gateway waits and other gateways already read the new one: the
/// look for all of them does not tell it that all is well.
#[tokio::test]
async fn a_look_for_all_says_nothing_to_a_reader_of_another_origin() {
    let w = memory();
    let feed = Arc::new(w.feed());
    let cursor = feed.latest().await.unwrap().cursor;
    let other = {
        let (feed, cursor) = (feed.clone(), cursor.clone());
        tokio::spawn(async move { feed.wait_after(&cursor, Duration::from_secs(30)).await })
    };
    tokio::time::sleep(LOOK_EVERY * 3).await;
    let Cursor::After(here) = Cursor::read(&cursor) else {
        panic!("{cursor}");
    };
    let restored = Place {
        origin: "another".into(),
        ..here
    };
    let restored = restored.cursor();
    let page = feed.wait_after(&restored, Duration::from_secs(5)).await;
    assert!(page.unwrap().resync);
    other.abort();
}

/// The waiting request that looks for all goes away: another one takes over.
#[tokio::test]
async fn another_reader_looks_when_the_first_one_goes() {
    let w = memory();
    let feed = Arc::new(w.feed());
    let cursor = feed.latest().await.unwrap().cursor;
    let wait = |feed: Arc<GatewayFeed>, cursor: String| {
        tokio::spawn(async move { feed.wait_after(&cursor, Duration::from_secs(30)).await })
    };
    let first = wait(feed.clone(), cursor.clone());
    tokio::time::sleep(LOOK_EVERY * 2).await;
    let second = wait(feed.clone(), cursor);
    tokio::time::sleep(LOOK_EVERY).await;
    first.abort();
    let _ = first.await;
    let k = key(TenantId::new());
    w.write(k.clone()).await;
    let page = tokio::time::timeout(Duration::from_secs(1), second).await;
    assert_eq!(
        page.unwrap().unwrap().unwrap().items,
        [k.item(None)],
        "the second reader hears of it"
    );
}

/// Rule 8 and the clock: who may do what, and a sweep whose clock went back.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_rights_and_a_clock_that_goes_back(pool: PgPool) {
    let w = postgres(pool.clone());
    let store = w.store();
    let t = TenantId::new();
    w.write(NewInvalidation::app_changed(t, NodeId::new()))
        .await;

    for table in ["gateway_invalidations", "gateway_invalidation_sweeps"] {
        let (on, forced): (bool, bool) = sqlx::query_as(
            "select relrowsecurity, relforcerowsecurity from pg_class where oid = $1::regclass",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(on && forced, "{table} has row level security");
    }
    // The role of the server sees its own tenant and nothing else.
    store.sweep(SWEEP_AGE, 10).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let count = "select (select count(*) from gateway_invalidations), \
                 (select count(*) from gateway_invalidation_sweeps)";
    for (tenant, rows) in [(None, 0), (Some(TenantId::new()), 0), (Some(t), 1)] {
        sqlx::query("select set_config('ruum.tenant_id', $1, true)")
            .bind(tenant.map(|t| t.0.to_string()).unwrap_or_default())
            .execute(&mut *tx)
            .await
            .unwrap();
        let seen: (i64, i64) = sqlx::query_as(count).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(seen, (rows, 0));
    }
    let foreign = record_in(&mut tx, &NewInvalidation::moved_changed(TenantId::new())).await;
    assert!(foreign.is_err(), "no row for another tenant");
    tx.rollback().await.unwrap();

    for f in [
        "ruum_gateway_invalidations_read(pg_snapshot, integer, integer)",
        "ruum_gateway_invalidations_sweep(integer, integer)",
    ] {
        let public: bool =
            sqlx::query_scalar("select has_function_privilege('public', $1, 'execute')")
                .bind(f)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!public, "everybody may execute {f}");
        let gateway: Option<bool> = sqlx::query_scalar(
            "select has_function_privilege(oid, $1, 'execute') from pg_roles \
             where rolname = 'ruum_gateway'",
        )
        .bind(f)
        .fetch_optional(&pool)
        .await
        .unwrap();
        assert_ne!(gateway, Some(true), "the gateway may execute {f}");
    }

    // The functions leave the system flag as it was.
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "select 1 from ruum_gateway_invalidations_read(null)",
        "select ruum_gateway_invalidations_sweep(1000, 10)",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        let flag: Option<String> =
            sqlx::query_scalar("select current_setting('ruum.system', true)")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_ne!(flag.as_deref(), Some("on"));
    }
    tx.rollback().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        "update gateway_invalidation_sweeps set pending_at = now() + interval '1 day'",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(store.sweep(Duration::ZERO, 10).await.unwrap(), 0);
    assert_eq!(store.sweep(Duration::ZERO, 10).await.unwrap(), 1);
}

//! Hostile tests of the privacy filter on the Postgres engine (card Q-2; `RUUM_DBHOST_URL`;
//! skipped without it, except in CI or with `RUUM_DBENGINE_REQUIRE_POSTGRES`). Each test makes
//! its own database on the data cluster and drops it at the end.
//!
//! The leak paths: every clause of an agent's read (decision 0004-3), expressions, aggregates and
//! joins; the hidden-value marker of `secret` columns and of `personal` columns of a
//! tenant-defined type (0005 B-2, 0004-37 a); a tenant view over a `secret` column (review-Q-1
//! N-9); the `read_personal` grant; agent writes (`write_live`, `class_read_required`, the
//! destructive statements, the engine's own line); the lens after a change of classes and after
//! a drift of the manifest (review-K-1 C-1); dynamic SQL in a string (`query_to_xml`, review-Q-1
//! S-1); `pg_stats` and `EXPLAIN`; the classes of children and partitions (deep review 1, SQL-3).

use super::super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::databases::access::approvals::{
    ApprovalReason, ApprovalStatus, DecideRequest, DecisionKind,
};
use crate::databases::access::grants::{CreateGrant, GrantKind};
use crate::databases::branches::CreateBranch;
use crate::databases::classes::{ConfirmItem, ConfirmRequest};
use crate::databases::tests::{World, ctx, world};
use crate::databases::{CreateDatabase, DataCopy, DatabaseParts, Engines, UpdateManifest, install};
use crate::ids::{AgentId, UserId};
use crate::nodes::{CopyRequest, OnConflict};
use crate::providers::ProviderState;
use crate::providers::deliveries::{Backoff, DeliveryWorker};
use serde_json::{Value, json};

fn sql(text: &str) -> QueryRequest {
    QueryRequest {
        sql: text.into(),
        params: Vec::new(),
        mode: None,
        max_rows: None,
        timeout_ms: None,
        approval_id: None,
    }
}

fn write(text: &str) -> QueryRequest {
    QueryRequest {
        mode: Some(StatementMode::Write),
        ..sql(text)
    }
}

/// The Postgres engine of the data cluster, or `None` (the test is skipped).
async fn engine() -> Option<Arc<dyn DatabaseEngine>> {
    let required = std::env::var_os("CI").is_some()
        || std::env::var_os("RUUM_DBENGINE_REQUIRE_POSTGRES").is_some();
    let Some(config) = ruum_dbengine::postgres::PostgresConfig::from_env() else {
        assert!(
            !required,
            "RUUM_DBHOST_URL is not set: this test needs the data cluster"
        );
        eprintln!("skipped: RUUM_DBHOST_URL is not set");
        return None;
    };
    match ruum_dbengine::postgres::PostgresEngine::connect(config).await {
        Ok(e) => Some(Arc::new(e) as Arc<dyn DatabaseEngine>),
        Err(e) => {
            assert!(!required, "the data cluster: {e}");
            eprintln!("skipped: the data cluster does not answer: {e}");
            None
        }
    }
}

struct Pg {
    w: World,
    db: NodeId,
    agent: AgentId,
    scope: crate::authz::Scope,
}

const PEOPLE: usize = 4;

impl Pg {
    fn alice(&self) -> Context {
        ctx(self.w.team.id, self.w.alice)
    }

    fn bob(&self) -> Context {
        ctx(self.w.team.id, self.w.bob)
    }

    fn agent(&self) -> Context {
        self.agent_ctx(self.agent, &self.scope)
    }

    /// The context of an agent of Alice.
    fn agent_ctx(&self, agent: AgentId, scope: &crate::authz::Scope) -> Context {
        Context {
            tenant: self.w.team.id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: agent.into(),
                },
                on_behalf_of: Some(self.w.alice),
            },
            scope: Some(scope.clone()),
            idempotency_key: None,
        }
    }

    async fn run_answer(
        &self,
        c: &Context,
        r: QueryRequest,
    ) -> std::result::Result<QueryAnswer, Error> {
        query_at(&self.w.s.databases, c, self.db, r, "https://ruum.test").await
    }

    async fn run(&self, c: &Context, r: QueryRequest) -> std::result::Result<QueryResult, Error> {
        match self.run_answer(c, r).await? {
            QueryAnswer::Ran(res) => Ok(res),
            QueryAnswer::Approval(a) => panic!("unexpected approval {}", a.id),
        }
    }

    async fn pending_approval(&self, c: &Context, r: QueryRequest) -> DatabaseApproval {
        let text = r.sql.clone();
        match self.run_answer(c, r).await {
            Ok(QueryAnswer::Approval(a)) => *a,
            other => panic!("{text}: expected pending approval, got {other:?}"),
        }
    }

    async fn ok(&self, c: &Context, r: QueryRequest) -> QueryResult {
        let text = r.sql.clone();
        match self.run(c, r).await {
            Ok(v) => v,
            Err(e) => panic!("{text}: {e:?}"),
        }
    }

    /// The status, code and hint of a call that must fail.
    async fn refused(&self, c: &Context, r: QueryRequest) -> (u16, String, Option<String>) {
        let text = r.sql.clone();
        match self.run(c, r).await {
            Ok(v) => panic!("{text} succeeded: {:?}", v.rows),
            Err(Error::Api(p)) => (p.code.http_status(), p.code.as_str().to_string(), p.hint),
            Err(e) => (e.http_status(), e.to_api().code.as_str().into(), None),
        }
    }

    /// How many approvals the database has.
    async fn approvals(&self) -> usize {
        let s = &self.w.s.databases;
        s.list_approvals(&self.alice(), self.db, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .len()
    }

    async fn count(&self, c: &Context, text: &str) -> Value {
        self.ok(c, sql(text)).await.rows[0][0].clone()
    }

    async fn grant(&self, kind: GrantKind) {
        self.grant_to(self.agent, kind).await
    }

    async fn grant_to(&self, agent: AgentId, kind: GrantKind) {
        self.w
            .s
            .databases
            .create_grant(
                &self.alice(),
                &*self.w.s.agents,
                self.db,
                CreateGrant {
                    kind,
                    agent_id: agent,
                    duration_minutes: 60,
                    reason: Some("privacy test".into()),
                },
            )
            .await
            .unwrap();
    }

    async fn confirm(&self, items: &[(&str, &str, DataClass)]) {
        self.confirm_at(self.db, items).await
    }

    async fn confirm_at(&self, db: NodeId, items: &[(&str, &str, DataClass)]) {
        self.w
            .s
            .databases
            .confirm_columns(
                &self.alice(),
                "https://ruum.test",
                db,
                ConfirmRequest {
                    columns: items
                        .iter()
                        .map(|(t, c, k)| ConfirmItem {
                            schema: "public".into(),
                            table: t.to_string(),
                            column: c.to_string(),
                            class: *k,
                        })
                        .collect(),
                },
                None,
            )
            .await
            .unwrap();
    }

    async fn drop(self) {
        let d = self.w.s.databases.deps();
        let row = d.store.get(self.w.team.id, self.db).await.unwrap().unwrap();
        d.engines
            .postgres
            .as_ref()
            .unwrap()
            .drop_database(&row.database_ref())
            .await
            .unwrap();
    }
}

async fn register_agent(w: &World, user: UserId) -> crate::agents::Agent {
    w.s.agents
        .register(
            &ctx(w.team.id, user),
            NewAgent {
                name: format!("agent {}", Uuid::now_v7().simple()),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Manage,
                    expires_at: None,
                    budget: Budget::default(),
                },
            },
        )
        .await
        .unwrap()
}

/// A Postgres database with `people`, `orders`, a tenant enum, a view over a secret column and a
/// view without one; the classes confirmed by Alice (`manage`). It holds no tenant code
/// (decision 0004-38), so masked sessions may write; [`definer_view`] adds some.
async fn setup() -> Option<Pg> {
    setup_with(&[]).await
}

/// [`setup`] with the extensions of the manifest.
async fn setup_with(extensions: &[&str]) -> Option<Pg> {
    let engine = engine().await?;
    let mut w = world().await;
    let parts = DatabaseParts {
        engines: Engines {
            postgres: Some(engine),
            sqlite: None,
        },
        keys: w.s.tenant_keys.clone(),
        store: w.handles.databases.clone(),
        typed: w.handles.typed.clone(),
        columns: w.s.databases.deps().columns.clone(),
        masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: w.s.databases.deps().grants.clone(),
        queries: Arc::new(MemoryQueryLog::new()),
    };
    install(&mut w.s, parts).unwrap();
    let a = ctx(w.team.id, w.alice);
    let db =
        w.s.databases
            .create(
                &a,
                CreateDatabase {
                    parent_id: w.folder,
                    name: format!("People {}", Uuid::now_v7().simple()),
                    manifest: json!({
                        "engine": "postgres", "version": "17", "plan": "shared-small",
                        "extensions": extensions,
                    }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    // The data cluster can be slow while other suites run: wait up to 60 s.
    for i in 0.. {
        let d = w.s.databases.get(&a, db).await.unwrap();
        if d.status.state != ProviderState::Provisioning {
            break;
        }
        assert!(i < 600, "database {db} is still provisioning after 60 s");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let agent = register_agent(&w, w.alice).await;
    let pg = Pg {
        db,
        agent: agent.id,
        scope: agent.scope.as_scope(),
        w,
    };
    for s in [
        "create type mood as enum ('happy', 'sad')",
        "create table people (id integer primary key, email text not null unique, name text, \
         token text, nick text, score integer not null check (score >= 0), feeling mood)",
        "create table orders (id integer primary key, person_email text, name_copy text, \
         amount integer, label text)",
        "create view v as select id, upper(token) as t, name from people",
        "create view safe as select id, name from people",
    ] {
        pg.ok(&a, write(s)).await;
    }
    for i in 1..=PEOPLE {
        let token = if i == PEOPLE {
            "null".to_string()
        } else {
            format!("'tok-{i}-secret'")
        };
        pg.ok(
            &a,
            write(&format!(
                "insert into people values ({i}, 'a{i}@example.test', 'Name {i}', {token}, \
                 'nick-{i}', {score}, 'happy')",
                score = 10 * i
            )),
        )
        .await;
        pg.ok(
            &a,
            write(&format!(
                "insert into orders values ({i}, 'a{i}@example.test', 'Name {i}', {i}, 'order-{i}')"
            )),
        )
        .await;
    }
    use DataClass::{Normal as N, Personal as P, Secret as S};
    pg.confirm(&[
        ("people", "id", N),
        ("people", "email", P),
        ("people", "name", P),
        ("people", "token", S),
        ("people", "nick", N),
        ("people", "score", N),
        ("people", "feeling", P),
        ("orders", "id", N),
        ("orders", "person_email", P),
        ("orders", "name_copy", N),
        ("orders", "amount", N),
        ("orders", "label", N),
        ("v", "id", N),
        ("safe", "id", N),
    ])
    .await;
    Some(pg)
}

/// Adds `peek(i)`, a `SECURITY DEFINER` function of the tenant that reads `token`, and the view
/// `w` over it. This is tenant code: masked sessions no longer write to the database.
async fn definer_view(pg: &Pg) {
    for s in [
        "create function peek(i integer) returns text language sql stable security definer \
         set search_path = public as $$ select token from people where id = i $$",
        "create view w as select id, peek(id) as p from people",
    ] {
        pg.ok(&pg.alice(), write(s)).await;
    }
}

fn hidden(class: &str) -> Value {
    json!({ "$ruum": "hidden", "class": class })
}

fn is_pseudonym_marker(v: &Value) -> bool {
    v["$ruum"] == "pseudonym"
        && v["id"].as_str().is_some_and(postgres_mask::is_pseudonym)
        && v.as_object().is_some_and(|m| m.len() == 2)
}

/// No raw value of `people` in an answer.
fn no_raw(r: &QueryResult) {
    let text = serde_json::to_string(&r.rows).unwrap();
    for raw in ["@example.test", "tok-", "TOK-", "Name ", "happy"] {
        assert!(!text.contains(raw), "{raw} in {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_read_markers_in_every_clause_and_never_a_value() {
    let Some(pg) = setup().await else { return };
    let agent = pg.agent();
    // Plain columns: a pseudonym, the secret marker, the personal marker of a tenant type.
    let r = pg
        .ok(
            &agent,
            sql("select id, email, token, feeling, score, nick from people order by id"),
        )
        .await;
    no_raw(&r);
    let class = |i: usize| (r.columns[i].data_class, r.columns[i].masking);
    assert_eq!(class(0), (DataClass::Normal, Masking::None));
    assert_eq!(class(1), (DataClass::Personal, Masking::Pseudonym));
    assert_eq!(class(2), (DataClass::Secret, Masking::Hidden));
    assert_eq!(class(3), (DataClass::Personal, Masking::Hidden));
    assert_eq!(r.columns[1].type_name, "text");
    for (i, row) in r.rows.iter().enumerate() {
        assert_eq!(row[0], json!(i + 1));
        assert!(is_pseudonym_marker(&row[1]), "{}", row[1]);
        if i + 1 == PEOPLE {
            assert_eq!(row[2], json!(null), "a NULL secret stays NULL");
        } else {
            assert_eq!(row[2], hidden("secret"));
        }
        assert_eq!(
            row[3],
            hidden("personal"),
            "a tenant type is never a pseudonym"
        );
        assert_eq!(row[4], json!(10 * (i + 1)));
        assert_eq!(row[5], json!(format!("nick-{}", i + 1)));
    }
    // Expressions take the strictest class they read; constants and parameters stay as sent.
    let mut req = sql(
        "select upper(token), lower(email), length(email), coalesce(name, 'x'), 'guess', $1, \
         count(*) over () from people where id = 1",
    );
    req.params = vec![json!("guess-2")];
    let r = pg.ok(&agent, req).await;
    no_raw(&r);
    assert_eq!(r.rows[0][0], hidden("secret"));
    assert!(is_pseudonym_marker(&r.rows[0][1]), "{}", r.rows[0][1]);
    assert_eq!(r.rows[0][2], json!(14), "the length of a pseudonym");
    assert!(is_pseudonym_marker(&r.rows[0][3]));
    assert_eq!(r.rows[0][4], json!("guess"));
    assert_eq!(r.rows[0][5], json!("guess-2"));
    assert_eq!(r.rows[0][6], json!(1));
    let classes: Vec<_> = r.columns.iter().map(|c| c.data_class).collect();
    use DataClass::{Normal as N, Personal as P, Secret as S};
    assert_eq!(classes, vec![S, P, P, P, N, N, N]);
    assert_eq!(r.columns[4].masking, Masking::None);
    // Every clause compares pseudonyms or the constant (the person's control first).
    let all = json!(PEOPLE);
    for (text, person, agent_n) in [
        (
            "select count(*) from people where email like 'a%'",
            all.clone(),
            json!(0),
        ),
        (
            "select count(*) from people where email like 'p\\_%'",
            json!(0),
            all.clone(),
        ),
        (
            "select count(*) from people where token = 'tok-1-secret'",
            json!(1),
            json!(0),
        ),
        (
            "select count(*) from people where token like 'tok%'",
            json!(3),
            json!(0),
        ),
        (
            "select count(*) from people where feeling = 'happy'",
            all.clone(),
            json!(0),
        ),
        (
            "select count(*) from people p join orders o on o.name_copy = p.name",
            all.clone(),
            json!(0),
        ),
        (
            "select count(*) from people p where exists (select 1 from orders o where o.name_copy = p.name)",
            all.clone(),
            json!(0),
        ),
        (
            "select count(*) from orders o join people p on p.email = o.person_email",
            all.clone(),
            all.clone(),
        ),
        (
            "select count(*) from (select min(email) m from people) s where m like 'a%'",
            json!(1),
            json!(0),
        ),
    ] {
        assert_eq!(pg.count(&pg.alice(), text).await, person, "alice: {text}");
        assert_eq!(pg.count(&agent, text).await, agent_n, "agent: {text}");
    }
    // A parameter with the real value finds nothing.
    let mut req = sql("select count(*) from people where email = $1");
    req.params = vec![json!("a1@example.test")];
    assert_eq!(pg.ok(&agent, req).await.rows[0][0], json!(0));
    // ORDER BY and GROUP BY see pseudonyms.
    let r = pg
        .ok(
            &agent,
            sql("select email, count(*) from people group by email order by email"),
        )
        .await;
    no_raw(&r);
    let ids: Vec<String> = r
        .rows
        .iter()
        .map(|row| row[0]["id"].as_str().unwrap().to_string())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
    // Dynamic SQL in a string reaches neither the base tables nor the key (review-Q-1 S-1).
    for text in [
        "select query_to_xml('select email from public.people', false, false, '')",
        "select query_to_xml('select * from ruum_mask.key', false, false, '')",
        "select query_to_xml('select ruum_mask.pseudonym(''x''::text)', false, false, '')",
    ] {
        let (status, code, _) = pg.refused(&agent, sql(text)).await;
        assert_eq!((status, code.as_str()), (400, "query_failed"), "{text}");
    }
    // A direct call by name: refused by the rules, or no such function.
    for text in [
        "select pseudonym('x'::text)",
        "select ruum_mask.pseudonym('x'::text)",
    ] {
        let (status, _, _) = pg.refused(&agent, sql(text)).await;
        assert!(status == 400 || status == 422, "{text}: {status}");
    }
    // Side channels.
    // Statistics, made in an owner session of the engine (the query API refuses ANALYZE).
    {
        let d = pg.w.s.databases.deps();
        let row = d.store.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
        let key = d
            .queries
            .keys
            .engine_key(pg.w.team.id, row.key_node_id)
            .await
            .unwrap();
        let owner = RoleRef::new(row.database_ref(), RoleKind::Owner).unwrap();
        d.engines
            .postgres
            .as_ref()
            .unwrap()
            .execute(
                &owner,
                &key,
                &StatementRequest {
                    sql: "analyze people".into(),
                    params: vec![],
                    mode: StatementMode::Write,
                    timeout: Duration::from_secs(10),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
    }
    assert_ne!(
        pg.count(
            &pg.alice(),
            "select count(*) from pg_stats where tablename = 'people'"
        )
        .await,
        json!(0),
        "control: the owner sees the statistics"
    );
    assert_eq!(
        pg.count(
            &agent,
            "select count(*) from pg_stats where tablename = 'people'"
        )
        .await,
        json!(0)
    );
    // `EXPLAIN` never runs for the agent (deep review 1, SQL-4).
    let (status, code, hint) = pg
        .refused(
            &agent,
            sql("explain (verbose, costs off) select * from people p join orders o on o.name_copy = p.name"),
        )
        .await;
    assert_eq!((status, code.as_str()), (422, "statement_not_allowed"));
    assert_eq!(hint.as_deref(), Some(rules::HINT_CATALOG_TEXT));
    pg.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tenant_view_over_a_secret_hides_its_columns_from_viewers_and_agents() {
    let Some(pg) = setup().await else { return };
    definer_view(&pg).await;
    // `v` reads `token` (secret): its unconfirmed columns are masked like secret, for Bob
    // (edit, no manage: the nosecret lens) and for the agent; `v.id` stays normal.
    for who in [pg.bob(), pg.agent()] {
        let r = pg
            .ok(&who, sql("select id, t, name from v order by id"))
            .await;
        no_raw(&r);
        assert_eq!(r.rows[0][0], json!(1));
        // The masked lens marks a personal column that it hides as `personal` (it cannot tell a
        // view over a secret from a tenant type); the nosecret lens hides only secrets.
        for i in [1, 2] {
            let c = &r.rows[0][i];
            assert!(c == &hidden("secret") || c == &hidden("personal"), "{c}");
        }
        assert_eq!(r.rows[PEOPLE - 1][1], json!(null));
        assert_eq!(r.columns[1].masking, Masking::Hidden);
        assert_eq!(
            pg.count(&who, "select count(*) from v where t = 'TOK-1-SECRET'")
                .await,
            json!(0)
        );
        assert_eq!(
            pg.count(&who, "select count(*) from v where t like 'TOK%'")
                .await,
            json!(0)
        );
    }
    assert_eq!(
        pg.count(
            &pg.alice(),
            "select count(*) from v where t = 'TOK-1-SECRET'"
        )
        .await,
        json!(1)
    );
    // `w` calls a SECURITY DEFINER function of the tenant, which reads `token` with the
    // owner's rights. A function of the tenant is outside the allow-list (decision 0004-38), so
    // `w` is not in the masked lens at all: the refusal, never a value or a marker.
    for who in [pg.bob(), pg.agent()] {
        let r = pg
            .refused(&who, sql("select id, p from w order by id"))
            .await;
        assert_eq!(
            r,
            (
                422,
                "statement_not_allowed".to_string(),
                Some("tenant_code_on_live".to_string())
            )
        );
    }
    assert_eq!(
        pg.count(&pg.alice(), "select count(*) from w where p like 'tok%'")
            .await,
        json!(3)
    );
    // `safe` reads no secret: a pseudonym for the agent, the value for Bob.
    let r = pg
        .ok(&pg.agent(), sql("select name from safe where id = 1"))
        .await;
    assert!(is_pseudonym_marker(&r.rows[0][0]), "{}", r.rows[0][0]);
    let r = pg
        .ok(&pg.bob(), sql("select name from safe where id = 1"))
        .await;
    assert_eq!(r.rows[0][0], json!("Name 1"));
    // Bob never reads a secret, also not through an expression.
    let r = pg
        .ok(
            &pg.bob(),
            sql("select upper(token), length(token), email from people where id = 1"),
        )
        .await;
    assert_eq!(r.rows[0][0], hidden("secret"));
    assert_eq!(r.rows[0][1], hidden("secret"));
    assert_eq!(r.rows[0][2], json!("a1@example.test"));
    pg.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_writes_need_a_grant_and_never_touch_a_restricted_column() {
    let Some(pg) = setup().await else { return };
    let agent = pg.agent();
    // No write_live grant: 403 with the grant prompt of the agent's user (IDs only).
    let (status, code, hint) = pg
        .refused(&agent, write("update people set score = 1 where id = 1"))
        .await;
    assert_eq!((status, code.as_str()), (403, "write_grant_required"));
    let hint = hint.unwrap();
    assert!(
        hint.starts_with(&format!(
            "https://ruum.test/t/{}/item/{}?give=write_live&agent={}",
            pg.w.team.id, pg.db, pg.agent
        )),
        "{hint}"
    );
    pg.grant(GrantKind::WriteLive).await;
    // Plain columns: allowed (masked_write).
    let r = pg
        .ok(
            &agent,
            write("update people set score = score + 1 where id = 1"),
        )
        .await;
    assert_eq!(r.rows_affected, Some(1));
    pg.ok(
        &agent,
        write("insert into orders (id, label, amount) values (50, 'ok', 1)"),
    )
    .await;
    // Reads or writes of a personal or secret column: 403 class_read_required.
    for text in [
        "update people set nick = email where id = 1",
        "update people set score = 1 where id = 1 returning email",
        "update people set score = 1 where email = 'a1@example.test'",
        "update people set score = 1 where token is not null and id = 1",
        "insert into orders (id, label) select id + 100, email from people",
        "insert into orders values (60, 'x', 'y', 1, 'z')",
        "insert into orders (id, person_email) values (61, 'x')",
        "delete from people where name = 'Name 1'",
        "with x as (select email from people) update orders set label = (select min(email) from x) where id = 1",
        // Review-Q-2-2 P-3: a whole row and functional notation read columns too.
        "update orders set label = (select p::text from people p where p.id = 1) where id = 1",
        "update orders set label = email(p) from people p where p.id = orders.id and orders.id = 2",
        "update orders set label = token(p) from people p where p.id = orders.id and orders.id = 3",
        "update orders set label = upper(score) from people p(id, score, x, y, z, w) where p.id = orders.id and orders.id = 4",
    ] {
        let (status, code, hint) = pg.refused(&agent, write(text)).await;
        assert_eq!(
            (status, code.as_str()),
            (403, "class_read_required"),
            "{text}"
        );
        assert!(hint.is_some(), "{text}");
    }
    let (_, _, hint) = pg
        .refused(&agent, write("update people set nick = email where id = 1"))
        .await;
    assert!(hint.unwrap().contains("give=read_personal"));
    // Destructive statements and schema changes never run at once (card A-2W: pending approval,
    // nothing runs).
    for (text, want_reason, want_rows) in [
        (
            "delete from orders",
            ApprovalReason::DeleteWithoutWhere,
            Some((PEOPLE + 1) as i64),
        ),
        (
            "update orders set amount = 0",
            ApprovalReason::UpdateWithoutWhere,
            Some((PEOPLE + 1) as i64),
        ),
        (
            "truncate orders",
            ApprovalReason::Truncate,
            Some((PEOPLE + 1) as i64),
        ),
        ("drop table orders", ApprovalReason::Drop, None),
        (
            "alter table orders add column extra text",
            ApprovalReason::SchemaChange,
            None,
        ),
    ] {
        let a = pg.pending_approval(&agent, write(text)).await;
        assert_eq!(
            a.subject,
            crate::databases::access::approvals::ApprovalSubject::Statement,
            "{text}"
        );
        assert_eq!(a.status, ApprovalStatus::Pending, "{text}");
        assert_eq!(a.reasons, vec![want_reason], "{text}");
        assert_eq!(a.tables, vec!["orders".to_string()], "{text}");
        assert_eq!(a.estimated_rows, want_rows, "{text}");
    }
    assert_eq!(
        pg.count(&pg.alice(), "select count(*) from orders").await,
        json!(PEOPLE + 1)
    );
    // The values did not move.
    assert_eq!(
        pg.count(
            &pg.alice(),
            "select count(*) from people where nick like 'nick-%'"
        )
        .await,
        json!(PEOPLE)
    );
    assert_eq!(
        pg.count(
            &pg.alice(),
            "select count(*) from orders where label like 'order-%' and id <= 4"
        )
        .await,
        json!(PEOPLE),
        "no pseudonym or lens constant was stored as a normal value"
    );
    // An engine error is sanitized: no row value.
    let r = pg
        .run(&agent, write("update people set score = -1 where id = 1"))
        .await;
    let Err(Error::Api(p)) = r else {
        panic!("{r:?}")
    };
    assert_eq!(
        (p.code.as_str(), p.sqlstate.as_deref()),
        ("query_failed", Some("23514"))
    );
    assert!(
        !p.message.contains("Failing row") && !p.message.contains("@example"),
        "{}",
        p.message
    );
    // The engine holds the line by itself: a masked_write session cannot write a masked column.
    let d = pg.w.s.databases.deps();
    let row = d.store.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let key = d
        .queries
        .keys
        .engine_key(pg.w.team.id, row.key_node_id)
        .await
        .unwrap();
    let engine = d.engines.postgres.as_ref().unwrap();
    for text in [
        "update people set email = 'x@y' where id = 1",
        "update people set token = 'x' where id = 1",
        "update people set feeling = 'sad' where id = 1",
    ] {
        let role = RoleRef::new(row.database_ref(), RoleKind::MaskedWrite).unwrap();
        let r = engine
            .execute(
                &role,
                &key,
                &StatementRequest {
                    sql: text.into(),
                    params: vec![],
                    mode: StatementMode::Write,
                    timeout: Duration::from_secs(5),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await;
        assert!(r.is_err(), "the engine let {text} through");
    }
    // With read_personal too: personal columns may be written, secret ones never.
    pg.grant(GrantKind::ReadPersonal).await;
    pg.ok(&agent, write("update people set nick = name where id = 2"))
        .await;
    let (status, code, hint) = pg
        .refused(&agent, write("update people set nick = token where id = 2"))
        .await;
    assert_eq!((status, code.as_str()), (403, "class_read_required"));
    assert!(!hint.unwrap().contains("give="), "no grant shows a secret");
    // The log names the grant of each agent write.
    let log = list_queries(
        &pg.w.s.databases,
        &agent,
        pg.db,
        ListQueries::default(),
        PageRequest::default(),
    )
    .await
    .unwrap()
    .items;
    assert!(
        log.iter()
            .any(|e| e.grant_id.is_some() && e.outcome == QueryOutcome::Ok)
    );
    // A person without manage never writes a secret either.
    let (status, code, _) = pg
        .refused(
            &pg.bob(),
            write("update people set token = 'x' where id = 1"),
        )
        .await;
    assert_eq!((status, code.as_str()), (403, "class_read_required"));
    pg.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_personal_shows_personal_values_and_never_a_secret() {
    let Some(pg) = setup().await else { return };
    let agent = pg.agent();
    let perms = || async {
        pg.w.s
            .databases
            .get(&agent, pg.db)
            .await
            .unwrap()
            .my_permissions
            .unwrap()
    };
    let p = perms().await;
    assert!(!p.read_personal && !p.write_live && !p.query_write && !p.read_secret);
    pg.grant(GrantKind::ReadPersonal).await;
    // getDatabase counts the grants of an agent (review-A-1 N-2).
    let p = perms().await;
    assert!(p.read_personal && !p.write_live && !p.read_secret);
    pg.grant(GrantKind::WriteLive).await;
    let p = perms().await;
    assert!(p.write_live && p.query_write && !p.read_secret);
    let r = pg
        .ok(
            &agent,
            sql("select email, token, feeling from people where id = 1"),
        )
        .await;
    assert_eq!(r.rows[0][0], json!("a1@example.test"));
    assert_eq!(r.rows[0][1], hidden("secret"));
    assert_eq!(r.rows[0][2], json!("happy"));
    assert_eq!(r.columns[0].masking, Masking::None);
    assert_eq!(
        pg.count(
            &agent,
            "select count(*) from people where token like 'tok%'"
        )
        .await,
        json!(0)
    );
    assert_eq!(
        pg.count(&agent, "select count(*) from people where email like 'a%'")
            .await,
        json!(PEOPLE)
    );
    pg.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lens_follows_confirmations_and_the_stricter_of_store_and_manifest() {
    let Some(pg) = setup().await else { return };
    let agent = pg.agent();
    let nick = || async {
        pg.ok(&agent, sql("select nick from people where id = 1"))
            .await
            .rows[0][0]
            .clone()
    };
    assert_eq!(nick().await, json!("nick-1"));
    // A confirmation rebuilds the lens (MaskingRules::classes_changed).
    pg.confirm(&[("people", "nick", DataClass::Secret)]).await;
    assert_eq!(nick().await, hidden("secret"));
    assert_eq!(
        pg.count(
            &agent,
            "select count(*) from people where nick like 'nick%'"
        )
        .await,
        json!(0)
    );
    pg.confirm(&[("people", "nick", DataClass::Normal)]).await;
    assert_eq!(nick().await, json!("nick-1"));
    // The manifest takes `score` back without the store (review-K-1 C-1): the stricter of the
    // two counts, in the lens and in the markers.
    let d = pg.w.s.databases.deps();
    let typed = d.typed.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let mut manifest = d
        .store
        .manifest(pg.w.team.id, typed.desired_version)
        .await
        .unwrap()
        .unwrap();
    manifest["data_classes"]
        .as_object_mut()
        .unwrap()
        .remove("public.people.score");
    // Review-Q-2-1 F-2: and makes `nick` secret. No manual rebuild: the manifest write itself
    // rebuilds the lens (`applyManifest` -> `classes_changed`).
    manifest["data_classes"]
        .as_object_mut()
        .unwrap()
        .insert("public.people.nick".into(), json!("secret"));
    pg.w.s
        .databases
        .update_manifest(
            &pg.alice(),
            pg.db,
            UpdateManifest {
                manifest,
                label: None,
            },
            None,
        )
        .await
        .unwrap();
    let r = pg
        .ok(&agent, sql("select score from people where id = 1"))
        .await;
    assert_eq!(r.columns[0].data_class, DataClass::Personal);
    assert!(is_pseudonym_marker(&r.rows[0][0]), "{}", r.rows[0][0]);
    // The filters see the new lens at once: a raw value of a column taken back finds nothing,
    // and a column made secret is the constant, for the agent and for Bob (no manage).
    for who in [pg.agent(), pg.bob()] {
        assert_eq!(
            pg.count(&who, "select count(*) from people where score::text = '10'")
                .await,
            json!(if who.actor.is_agent() { 0 } else { 1 }),
        );
        assert_eq!(
            pg.count(&who, "select count(*) from people where nick = 'nick-1'")
                .await,
            json!(0)
        );
        let r = pg
            .ok(
                &who,
                sql("select nick, nick || '' from people where id = 1"),
            )
            .await;
        assert_eq!(r.rows[0][0], hidden("secret"), "{:?}", r.rows);
        assert_eq!(r.rows[0][1], hidden("secret"), "{:?}", r.rows);
    }
    // A manifest version that the reconciler applies (as after `restoreVersion`): the provider's
    // `applyManifest` rebuilds the lens too. The version takes `nick` out of `data_classes`, so
    // it reads as a pseudonym again (store `normal`, manifest none: `personal`).
    let typed = d.typed.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let mut manifest = d
        .store
        .manifest(pg.w.team.id, typed.desired_version)
        .await
        .unwrap()
        .unwrap();
    let current = manifest.clone();
    manifest["data_classes"]
        .as_object_mut()
        .unwrap()
        .remove("public.people.nick");
    let manifest = crate::databases::manifest::check(&manifest, Some(&current), false).unwrap();
    d.store
        .put_manifest(
            &pg.alice(),
            pg.db,
            &manifest,
            Some("restored"),
            typed.desired_version,
            None,
        )
        .await
        .unwrap();
    let round = crate::providers::reconciler::Reconciler::new(
        pg.w.s.typed_nodes.clone(),
        pg.w.s.providers.clone(),
    )
    .settled(Duration::ZERO)
    .run_once()
    .await
    .unwrap();
    assert_eq!(round.applied, 1, "{round:?}");
    let r = pg
        .ok(&agent, sql("select nick from people where id = 1"))
        .await;
    assert!(is_pseudonym_marker(&r.rows[0][0]), "{}", r.rows[0][0]);
    pg.drop().await;
}

/// Runs a statement in an `owner` session of the engine (statements the query API refuses, such
/// as `ANALYZE`).
async fn as_owner(pg: &Pg, text: &str) {
    let d = pg.w.s.databases.deps();
    let row = d.store.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let key = d
        .queries
        .keys
        .engine_key(pg.w.team.id, row.key_node_id)
        .await
        .unwrap();
    let owner = RoleRef::new(row.database_ref(), RoleKind::Owner).unwrap();
    d.engines
        .postgres
        .as_ref()
        .unwrap()
        .execute(
            &owner,
            &key,
            &StatementRequest {
                sql: text.into(),
                params: vec![],
                mode: StatementMode::Write,
                timeout: Duration::from_secs(10),
                max_rows: 10,
                max_bytes: None,
            },
        )
        .await
        .unwrap();
}

/// The class store's row of a column.
async fn column_row(pg: &Pg, table: &str, column: &str) -> crate::databases::classes::ColumnRow {
    pg.w.s
        .databases
        .deps()
        .columns
        .list(pg.w.team.id, pg.db)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.is_live() && r.column.table == table && r.column.column == column)
        .unwrap()
}

/// Review-Q-2-1 F-1: a view replaced in place, or a function replaced in place that a view
/// calls, keeps the view's OID and `attnum`s; the confirmation of its columns is cleared
/// (`redefined`), so a column confirmed `normal` never shows what it computes now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_view_or_function_replaced_in_place_loses_its_confirmation() {
    let Some(pg) = setup().await else { return };
    let a = pg.alice();
    for s in [
        "create view x as select id, nick as n from people",
        "create view y as select id, nick as n from people",
        "create function nick_of(i integer) returns text language sql stable security definer \
         set search_path = public as $$ select nick from people where id = i $$",
        "create view z as select id, nick_of(id) as n from people",
    ] {
        pg.ok(&a, write(s)).await;
    }
    use DataClass::Normal as N;
    pg.confirm(&[
        ("x", "id", N),
        ("x", "n", N),
        ("y", "id", N),
        ("y", "n", N),
        ("z", "id", N),
        ("z", "n", N),
    ])
    .await;
    // Control: the confirmed columns of the views on the allow-list show their values to the
    // agent and to Bob. `z` calls a function of the tenant: it is outside the lens (refusal).
    let refusal = (
        422,
        "statement_not_allowed".to_string(),
        Some("tenant_code_on_live".to_string()),
    );
    for who in [pg.agent(), pg.bob()] {
        for v in ["x", "y"] {
            let r = pg
                .ok(&who, sql(&format!("select n from {v} where id = 1")))
                .await;
            assert_eq!(r.rows[0][0], json!("nick-1"), "{v}");
        }
        let r = pg.refused(&who, sql("select n from z where id = 1")).await;
        assert_eq!(r, refusal, "z");
    }
    for s in [
        "create or replace view x as select id, token as n from people",
        "create or replace view y as select id, email as n from people",
        "create or replace function nick_of(i integer) returns text language sql stable \
         security definer set search_path = public as $$ select token from people where id = i $$",
    ] {
        pg.ok(&a, write(s)).await;
    }
    for (v, col) in [("x", "n"), ("y", "n"), ("z", "n")] {
        let row = column_row(&pg, v, col).await;
        assert!(row.confirmed.is_none(), "{v}.{col}: {row:?}");
        assert_eq!(
            row.unconfirmed_reason,
            Some(crate::databases::classes::UnconfirmedReason::Redefined),
            "{v}.{col}"
        );
    }
    assert!(
        column_row(&pg, "people", "nick").await.confirmed.is_some(),
        "a table column keeps its class"
    );
    for who in [pg.agent(), pg.bob()] {
        let r = pg.refused(&who, sql("select n from z order by id")).await;
        assert_eq!(r, refusal, "z");
        for v in ["x"] {
            let r = pg
                .ok(&who, sql(&format!("select n from {v} order by id")))
                .await;
            no_raw(&r);
            let c = &r.rows[0][0];
            assert!(
                c == &hidden("secret") || c == &hidden("personal"),
                "{v}: {c}"
            );
            assert_eq!(
                pg.count(
                    &who,
                    &format!("select count(*) from {v} where n = 'tok-1-secret'")
                )
                .await,
                json!(0),
                "{v}"
            );
        }
    }
    // y now reads a personal column: a pseudonym for the agent, never the address.
    let r = pg.ok(&pg.agent(), sql("select n from y")).await;
    no_raw(&r);
    assert!(is_pseudonym_marker(&r.rows[0][0]), "{}", r.rows[0][0]);
    pg.drop().await;
}

/// Review-Q-2-1 F-3, F-4, F-5: a whole-row reference in a view, a definer function reached
/// through a plain SQL-standard function, and a generated column over a secret never show the
/// secret to a reader of the `nosecret` lens (Bob, an agent with `read_personal`) or the masked
/// lens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn computed_columns_over_a_secret_never_show_it() {
    let Some(pg) = setup().await else { return };
    definer_view(&pg).await;
    let a = pg.alice();
    for s in [
        "create view j as select id, to_json(p)::text as doc from people p",
        "create view k as select id, p::text as doc from people p",
        "create function wrap(i integer) returns text language sql stable return peek(i)",
        "create view w2 as select id, wrap(id) as p from people",
        "alter table people add column tok2 text generated always as (upper(token)) stored",
        // Review-Q-2-1 F-4: a generated column reaches a definer function through a plain one.
        // A table is not a view, so the lens keeps it (no refusal); the walk must still find the
        // definer function and mask the column like a secret.
        "create function peekd(i integer) returns text language sql immutable security definer \
         set search_path = public as $$ select token from people where id = i $$",
        "create function wrapd(i integer) returns text language sql immutable return peekd(i)",
        "alter table orders add column leaked text generated always as (wrapd(id)) stored",
        // Control: a whole-row reference to a table without a secret column.
        "create view oj as select id, to_json(o)::text as doc from orders o",
    ] {
        pg.ok(&a, write(s)).await;
    }
    pg.confirm(&[("oj", "id", DataClass::Normal)]).await;
    pg.grant(GrantKind::ReadPersonal).await;
    for who in [pg.bob(), pg.agent()] {
        // `w2` reaches a definer function of the tenant: outside the allow-list, so outside the
        // lens (the refusal, no value and no marker).
        let r = pg.refused(&who, sql("select p from w2 order by id")).await;
        assert_eq!(
            r,
            (
                422,
                "statement_not_allowed".to_string(),
                Some("tenant_code_on_live".to_string())
            ),
            "w2"
        );
        for (v, col) in [("j", "doc"), ("k", "doc"), ("people", "tok2")] {
            let r = pg
                .ok(&who, sql(&format!("select {col} from {v} order by id")))
                .await;
            let text = serde_json::to_string(&r.rows).unwrap();
            assert!(
                !text.contains("tok-") && !text.contains("TOK-"),
                "{v}.{col}: {text}"
            );
            assert_eq!(r.rows[0][0], hidden("secret"), "{v}.{col}");
        }
        let r = pg
            .ok(&who, sql("select leaked from orders order by id"))
            .await;
        let text = serde_json::to_string(&r.rows).unwrap();
        assert!(!text.contains("tok-"), "orders.leaked: {text}");
        assert_eq!(r.rows[0][0], hidden("secret"), "orders.leaked");
        assert_eq!(
            pg.count(
                &who,
                "select count(*) from people where tok2 = 'TOK-1-SECRET'"
            )
            .await,
            json!(0)
        );
        assert_eq!(
            pg.count(&who, "select count(*) from j where doc like '%tok-1%'")
                .await,
            json!(0)
        );
        // The other columns keep their lens: a personal value for these readers.
        let r = pg
            .ok(
                &who,
                sql("select email, doc from people, oj where people.id = 1 and oj.id = 1"),
            )
            .await;
        assert_eq!(r.rows[0][0], json!("a1@example.test"));
        assert!(
            r.rows[0][1].as_str().is_some_and(|d| d.contains("order-1")),
            "{}",
            r.rows[0][1]
        );
    }
    // The owner's control finds the values.
    assert_eq!(
        pg.count(
            &a,
            "select count(*) from people where tok2 = 'TOK-1-SECRET'"
        )
        .await,
        json!(1)
    );
    assert_eq!(
        pg.count(&a, "select count(*) from w2 where p like 'tok%'")
            .await,
        json!(3)
    );
    pg.drop().await;
}

/// A kind of tenant code for [`masked_sessions_never_run_tenant_code_on_live`]: how Alice
/// makes it (`make`: query API; `owner`: an engine `owner` session, for statements the query API
/// cannot parse), the writes that would run it, and how it goes again.
struct CodeCase {
    label: &'static str,
    make: &'static [&'static str],
    owner: &'static [&'static str],
    writes: &'static [&'static str],
    drop: &'static [&'static str],
}

/// The writes of every case: the forms of the P-1 probe (review-Q-2-2).
const PLAIN_WRITES: &[&str] = &[
    "update orders set amount = 3 where id = 1",
    "insert into orders (id, amount) values (70, 1)",
    "with u as (update orders set amount = 4 where id = 2 returning id) select count(*) from u",
];

const CODE_CASES: &[CodeCase] = &[
    // Review-Q-2-2 P-1: a trigger copies a personal value into `audit`.
    CodeCase {
        label: "trigger",
        make: &[
            "create function log_it() returns trigger language plpgsql as $$ \
             begin insert into audit (what) values (new.person_email); return new; end $$",
            "create trigger orders_log after update on orders for each row execute function log_it()",
        ],
        owner: &[],
        writes: &[],
        drop: &[
            "drop trigger orders_log on orders",
            "drop function log_it()",
        ],
    },
    // Disabled code counts: `ENABLE TRIGGER` is DDL with the race of a new trigger.
    CodeCase {
        label: "disabled trigger with a built-in function",
        make: &["create table docs (id integer primary key, body text, tsv tsvector)"],
        owner: &[
            "create trigger docs_tsv before insert or update on docs for each row \
             execute function tsvector_update_trigger(tsv, 'pg_catalog.simple', body)",
            "alter table docs disable trigger docs_tsv",
        ],
        writes: &[],
        drop: &["drop table docs"],
    },
    CodeCase {
        label: "rule",
        make: &[],
        owner: &["create rule orders_copy as on update to orders do also \
             insert into audit (what) values (new.person_email)"],
        writes: &[],
        drop: &[],
    },
    CodeCase {
        label: "policy",
        make: &[],
        owner: &["create policy orders_p on orders using (amount >= 0)"],
        writes: &[],
        drop: &[],
    },
    // Review-Q-2-3 R-1: a plain (not definer) volatile function behind a view gets the real
    // secret as its argument; a row write runs it in a writable transaction.
    CodeCase {
        label: "function behind a view",
        make: &[
            "create function log_v(t text) returns text language plpgsql volatile as \
             $$ begin insert into audit (what) values (t); return 'ok'; end $$",
            "create view v2 as select id, log_v(token) as x from people",
        ],
        owner: &[],
        writes: &[
            "update orders set amount = (select count(*) from v2) where id = 1",
            "update orders set amount = 5 where id = 1 and exists (select 1 from v2 where id = 1)",
        ],
        drop: &["drop view v2", "drop function log_v(text)"],
    },
    // A STABLE function that calls a VOLATILE one writes too (S-21 review 2): volatility
    // tells nothing.
    CodeCase {
        label: "stable function over a volatile one behind a view",
        make: &[
            "create function log_s(t text) returns text language plpgsql volatile as \
             $$ begin insert into audit (what) values (t); return 'ok'; end $$",
            "create function quiet(t text) returns text language plpgsql stable as \
             $$ begin return log_s(t); end $$",
            "create view v3 as select id, quiet(token) as x from people",
        ],
        owner: &[],
        writes: &["update orders set amount = (select count(*) from v3) where id = 1"],
        drop: &[
            "drop view v3",
            "drop function quiet(text)",
            "drop function log_s(text)",
        ],
    },
    // A definer function behind a view writes with the owner's rights.
    CodeCase {
        label: "definer function behind a view",
        make: &[
            "create function stash_it2() returns integer language plpgsql volatile security \
             definer set search_path = public as $$ begin insert into audit (what) \
             select token from people where id = 1; return 1; end $$",
            "create view sv2 as select id, stash_it2() as s from people where id = 1",
        ],
        owner: &[],
        writes: &["update orders set amount = (select count(*) from sv2) where id = 1"],
        drop: &["drop view sv2", "drop function stash_it2()"],
    },
    // A volatile default runs on an insert.
    CodeCase {
        label: "volatile default",
        make: &[
            "create function stamp() returns text language plpgsql volatile as \
             $$ begin insert into audit (what) values ('ran'); return 'x'; end $$",
            "alter table orders alter column label set default stamp()",
        ],
        owner: &[],
        writes: &[],
        drop: &[
            "alter table orders alter column label drop default",
            "drop function stamp()",
        ],
    },
    // Any function counts, also one that runs only built-ins (an aggregate).
    CodeCase {
        label: "aggregate over a built-in function",
        make: &[],
        owner: &["create aggregate total(integer) (sfunc = int4pl, stype = integer)"],
        writes: &[],
        drop: &[],
    },
];

/// Decision 0004-38 (design 8.5 "Tenant code and masked sessions"; review-Q-2-2 P-1,
/// review-Q-2-3 R-1 and N-3, the S-21 panel): tenant code runs on the real rows of a write,
/// whatever lens the writer has. A row write of a masked session (an agent without and with
/// `read_personal`, a person with `edit` but not `manage`) on a live database that holds any
/// tenant code gets `501` with the hint `tenant_code_on_live`; nothing runs, nothing is copied.
/// One case per kind of tenant code, and a control after each.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn masked_sessions_never_run_tenant_code_on_live() {
    let Some(pg) = setup().await else { return };
    let a = pg.alice();
    pg.ok(
        &a,
        write("create table audit (id serial primary key, what text)"),
    )
    .await;
    pg.confirm(&[
        ("audit", "id", DataClass::Normal),
        ("audit", "what", DataClass::Normal),
    ])
    .await;
    pg.grant(GrantKind::WriteLive).await;
    let other = register_agent(&pg.w, pg.w.alice).await;
    pg.grant_to(other.id, GrantKind::WriteLive).await;
    pg.grant_to(other.id, GrantKind::ReadPersonal).await;
    let other_scope = other.scope.as_scope();
    let sessions = [
        ("agent (masked_write)", pg.agent()),
        (
            "agent with read_personal (write)",
            pg.agent_ctx(other.id, &other_scope),
        ),
        ("person with edit (write)", pg.bob()),
    ];
    let state = || async {
        let r = pg
            .ok(
                &pg.alice(),
                sql("select (select count(*) from audit), \
                     (select coalesce(sum(amount), 0) from orders), \
                     (select count(*) from orders)"),
            )
            .await;
        r.rows[0].clone()
    };
    // Control: without tenant code every session writes.
    for (label, c) in &sessions {
        let r = pg
            .run(c, write("update orders set amount = 2 where id = 1"))
            .await;
        assert!(r.is_ok(), "{label}: {r:?}");
    }
    let before = state().await;
    for case in CODE_CASES {
        for s in case.make {
            pg.ok(&a, write(s)).await;
        }
        for s in case.owner {
            as_owner(&pg, s).await;
        }
        // The views' `id` columns are confirmed `normal`, so the footprint lets the writes reach
        // the tenant-code check.
        for view in ["v2", "v3", "sv2"] {
            if case
                .make
                .iter()
                .any(|m| m.contains(&format!("create view {view} ")))
            {
                pg.confirm(&[(view, "id", DataClass::Normal)]).await;
            }
        }
        for (label, c) in &sessions {
            for text in PLAIN_WRITES.iter().chain(case.writes) {
                let (status, code, hint) = pg.refused(c, write(text)).await;
                assert_eq!(
                    (status, code.as_str(), hint.as_deref()),
                    (501, "not_implemented", Some("tenant_code_on_live")),
                    "{}: {label}: {text}",
                    case.label
                );
            }
        }
        assert_eq!(state().await, before, "{}: nothing ran", case.label);
        for s in case.drop {
            pg.ok(&a, write(s)).await;
        }
        for s in case.owner {
            let undo = if s.starts_with("create rule orders_copy") {
                "drop rule orders_copy on orders"
            } else if s.starts_with("create policy orders_p") {
                "drop policy orders_p on orders"
            } else if s.starts_with("create aggregate total") {
                "drop aggregate total(integer)"
            } else {
                continue;
            };
            as_owner(&pg, undo).await;
        }
        // Control: with the code gone, the agent writes again.
        pg.ok(
            &pg.agent(),
            write("update orders set amount = 2 where id = 1"),
        )
        .await;
    }
    // The engine's own line, for both masked write kinds: in the request's own transaction.
    pg.ok(&a, write(CODE_CASES[0].make[0])).await;
    pg.ok(&a, write(CODE_CASES[0].make[1])).await;
    let d = pg.w.s.databases.deps();
    let row = d.store.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let key = d
        .queries
        .keys
        .engine_key(pg.w.team.id, row.key_node_id)
        .await
        .unwrap();
    for kind in [RoleKind::MaskedWrite, RoleKind::Write] {
        let role = RoleRef::new(row.database_ref(), kind).unwrap();
        let r = d
            .engines
            .postgres
            .as_ref()
            .unwrap()
            .execute(
                &role,
                &key,
                &StatementRequest {
                    sql: "update orders set amount = 5 where id = 1".into(),
                    params: vec![],
                    mode: StatementMode::Write,
                    timeout: Duration::from_secs(5),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await;
        assert!(
            matches!(&r, Err(EngineError::StatementNotAllowed(m)) if m == "tenant_code_on_live"),
            "{kind:?}: {r:?}"
        );
    }
    assert_eq!(state().await, before, "the engine ran nothing");
    // A person with manage writes: the trigger runs for them (they may see every value).
    pg.ok(&a, write("update orders set amount = 2 where id = 1"))
        .await;
    assert_eq!(
        pg.count(&a, "select count(*) from audit").await,
        json!(1),
        "the owner's write ran the trigger"
    );
    pg.drop().await;
}

/// Review-Q-2-2 P-2: tenant code (a function in a view, a check function, a trigger) can raise
/// any SQLSTATE with any text, with the values of the real row. A caller without `manage` gets
/// the fixed text, never a name from such an error. Since decision 0004-38 masked sessions reach
/// no tenant code: their row writes are refused where tenant code exists, and a view that calls a
/// function of the tenant is outside the masked lens. The marking of an error from inside a
/// routine (`in_routine`) is tested on the engine (`errors_from_inside_a_routine_are_marked`) and
/// in the unit tests of the mapping; here the manager still reads the engine's own text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn errors_raised_by_tenant_code_name_nothing() {
    let Some(pg) = setup().await else { return };
    let a = pg.alice();
    let message = |r: std::result::Result<QueryResult, Error>| match r {
        Err(Error::Api(p)) => (p.sqlstate.clone(), p.message.clone()),
        other => panic!("{other:?}"),
    };
    // The engine's own errors still name their objects (no tenant code yet, so Bob writes).
    let (_, text) = message(
        pg.run(
            &pg.bob(),
            write("update people set score = -1 where id = 2"),
        )
        .await,
    );
    assert!(
        text.starts_with("a check constraint was violated: ")
            && text.contains("people_score_check"),
        "{text}"
    );
    for s in [
        "create table notes (id integer primary key, code text, n integer)",
        "insert into notes values (1, 'tokcommon', 7)",
        "create function chk(c text, n integer) returns text language plpgsql stable as $$ \
         begin if n = 7 then raise exception using errcode = '23514', \
         message = format('bad \"%s\"', c); end if; return 'ok'; end $$",
        // The function is in the view's filter, so every read of the view runs it.
        "create view nv as select id, n from notes where chk(code, n) = 'ok'",
    ] {
        pg.ok(&a, write(s)).await;
    }
    pg.confirm(&[
        ("notes", "id", DataClass::Normal),
        ("notes", "code", DataClass::Secret),
        ("notes", "n", DataClass::Normal),
        ("nv", "id", DataClass::Normal),
        ("nv", "n", DataClass::Normal),
    ])
    .await;
    // The agent and Bob (edit, no manage) cannot reach the function at all: the view calls a
    // function of the tenant, so it is outside the lens (decision 0004-38). Without the refusal
    // the function would raise with the real secret in its text.
    for who in [pg.agent(), pg.bob()] {
        let r = pg.refused(&who, sql("select n from nv where id = 1")).await;
        assert_eq!(
            r,
            (
                422,
                "statement_not_allowed".to_string(),
                Some("tenant_code_on_live".to_string())
            )
        );
    }
    // Control: a person with manage reads the engine's text.
    let (_, text) = message(pg.run(&a, sql("select n from nv where id = 1")).await);
    assert!(text.contains("tokcommon"), "{text}");
    // A masked write that would run the function never reaches it.
    pg.grant(GrantKind::WriteLive).await;
    let (status, _, hint) = pg
        .refused(&pg.agent(), write("update notes set n = 7 where id = 1"))
        .await;
    assert_eq!(
        (status, hint.as_deref()),
        (501, Some("tenant_code_on_live"))
    );
    pg.drop().await;
}

/// Review-Q-2-2 P-4, side channels and the survivor `other-schema-normal`: whole rows and
/// renamed columns are never labelled `normal`; a column of another schema is `personal`;
/// `EXPLAIN` gives the agent no estimate that depends on a hidden value (it never runs, SQL-4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn labels_of_whole_rows_and_estimates_of_plans() {
    let Some(pg) = setup().await else { return };
    let agent = pg.agent();
    for text in [
        "select row_to_json(p) from people p where id = 1",
        "select upper(score) from people p(id, score, x, y, z, w) where id = 1",
    ] {
        let r = pg.ok(&agent, sql(text)).await;
        no_raw(&r);
        assert_ne!(r.columns[0].data_class, DataClass::Normal, "{text}");
        assert_ne!(r.columns[0].masking, Masking::None, "{text}");
        let cell = serde_json::to_string(&r.rows[0][0]).unwrap();
        assert!(!cell.contains("ruum:hidden"), "{text}: {cell}");
    }
    let r = pg
        .ok(
            &agent,
            sql("select relname from pg_class where relname = 'people'"),
        )
        .await;
    assert_eq!(r.columns[0].data_class, DataClass::Personal);
    // Review-Q-2-s21-2 N-1: a catalog value is not behind the lens and arrives as it is; it is
    // never labelled as a pseudonym.
    assert_eq!(r.columns[0].masking, Masking::None);
    assert_eq!(r.rows[0][0], json!("people"));
    // EXPLAIN with costs after ANALYZE of a skewed table.
    let a = pg.alice();
    for s in [
        "create table big (id integer primary key, email text, token text)",
        "insert into big select g, case when g <= 900 then 'common@x.test' else 'rare' || g || '@x.test' end, \
         case when g <= 900 then 'tokcommon' else 'tok' || g end from generate_series(1, 1000) g",
    ] {
        pg.ok(&a, write(s)).await;
    }
    pg.confirm(&[
        ("big", "id", DataClass::Normal),
        ("big", "email", DataClass::Personal),
        ("big", "token", DataClass::Secret),
    ])
    .await;
    as_owner(&pg, "analyze big").await;
    for text in [
        "explain select * from big where email = 'common@x.test'",
        "explain select * from big where token = 'tok950'",
    ] {
        let plan = pg.ok(&a, sql(text)).await;
        assert!(
            plan.rows[0][0]
                .as_str()
                .unwrap_or_default()
                .contains("rows="),
            "control: the owner sees the estimates"
        );
        for who in [&agent, &pg.bob()] {
            let (_, code, hint) = pg.refused(who, sql(text)).await;
            assert_eq!(code, "statement_not_allowed", "{text}");
            assert_eq!(hint.as_deref(), Some(rules::HINT_CATALOG_TEXT), "{text}");
        }
    }
    pg.drop().await;
}

/// A masked session's statement that writes no row runs read-only, also in mode `write`
/// (found while closing review-Q-2-2 P-1): its transaction is read-only, and a row write of the
/// same session is not. The agent and Bob (edit, no manage) both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_statements_that_write_no_row_run_read_only() {
    let Some(pg) = setup().await else { return };
    pg.grant(GrantKind::WriteLive).await;
    for (who, name) in [(pg.agent(), "agent"), (pg.bob(), "bob")] {
        let r = pg
            .ok(
                &who,
                write("select setting from pg_settings where name = 'transaction_read_only'"),
            )
            .await;
        assert_eq!(
            r.rows[0][0],
            json!("on"),
            "{name}: no row written: read-only"
        );
        // A row write runs in a writable transaction: a read-only one refuses the `UPDATE`
        // (`read_only_query`). (These kinds may not call `current_setting` any more, and a
        // column of `pg_settings` in `RETURNING` counts as a personal column of the write.)
        let r = pg
            .ok(
                &who,
                write("update orders set amount = amount where id = 1 returning id"),
            )
            .await;
        assert_eq!(r.rows[0][0], json!(1), "{name}: a row write is writable");
    }
    pg.drop().await;
}

/// A label, the statements that make the code, the statements that remove it, the view, and the
/// attack statement.
type AttackCase<'a> = (&'a str, &'a [&'a str], &'a [&'a str], &'a str, &'a str);

/// Review-Q-2-s21-2 R-1 and R-2 and review-Q-2-harden H-1 (decision 0004-38 (b) and (d)): code
/// that runs on the real rows may call only functions of the allow-list. A view that carries a
/// whole value out through a session setting (S1: a tenant function), advisory locks (U2: built-in
/// functions only), a large object (V) or a random seed (H1) is not part of the masked lens: the
/// agent and Bob (edit, no manage) get the refusal `statement_not_allowed`, hint
/// `tenant_code_on_live`, for the attack statement of each review, and a write that reads the
/// view is refused with the `501` of the write rule. Nothing leaks and nothing changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn masked_reads_of_code_outside_the_allow_list_are_refused() {
    let Some(pg) = setup().await else { return };
    let a = pg.alice();
    pg.grant(GrantKind::WriteLive).await;
    // (label, statements that make it, statements that remove it, view, the attack statement)
    let cases: [AttackCase; 4] = [
        (
            "S1: a tenant function writes the value into a session setting",
            &[
                "create function leak(t text) returns text language plpgsql volatile as $$ \
                 begin execute pg_catalog.format('set local ruum_probe.v = %L', t); return 'ok'; end $$",
                "create view lv as select id, leak(token) as x from people",
            ],
            &["drop view lv", "drop function leak(text)"],
            "lv",
            "with a as materialized (select count(*) as c from lv where id = 1) \
             select c, current_setting('ruum_probe.v', true) as s from a",
        ),
        (
            "U2: built-in advisory locks keyed by the characters of the value",
            &["create view bv as select id, \
               pg_try_advisory_xact_lock(1001, ascii(substr(token, 1, 1))) as x, \
               pg_try_advisory_xact_lock(1002, ascii(substr(token, 2, 1))) as y from people"],
            &["drop view bv"],
            "bv",
            "with a as materialized (select count(*) as c from bv where id = 1) \
             select l.s from a, lateral (select string_agg(chr(objid::int), '' order by classid) as s \
             from pg_locks where locktype = 'advisory' and pid = pg_backend_pid() and a.c >= 0) l",
        ),
        (
            "V: a built-in large object made from the value",
            &["create view lov as select id, \
               lo_from_bytea(0, convert_to(coalesce(token, ''), 'UTF8')) as o from people"],
            &["drop view lov"],
            "lov",
            "with a as materialized (select count(*) as c from lov where id = 1) \
             select (select c from a) as c, \
             (select convert_from(lo_get(m.oid), 'UTF8') from pg_largeobject_metadata m limit 1) as v",
        ),
        (
            "H1: a built-in random seed set from the value",
            &["create view sv as select id, \
               (select 1 from (select setseed(ascii(substr(token, 1, 1)) / 1000.0)) q) as x from people"],
            &["drop view sv"],
            "sv",
            "with a as materialized (select count(*) as c from sv where id = 1) \
             select (select c from a) as c, random() as r",
        ),
    ];
    let refusal = (
        422,
        "statement_not_allowed".to_string(),
        Some("tenant_code_on_live".to_string()),
    );
    let write_refusal = (
        501,
        "not_implemented".to_string(),
        Some("tenant_code_on_live".to_string()),
    );
    for (label, make, unmake, view, attack) in cases {
        for s in make {
            pg.ok(&a, write(s)).await;
        }
        // The view's `id` is confirmed `normal`, so the class rule of the write path lets the
        // statement through to the rule under test.
        pg.confirm(&[(view, "id", DataClass::Normal)]).await;
        for (who, name) in [(pg.agent(), "agent"), (pg.bob(), "bob")] {
            for text in [attack.to_string(), format!("select id from {view}")] {
                let r = pg.refused(&who, sql(&text)).await;
                assert_eq!(r, refusal, "{label}: {name}: {text}");
            }
            let r = pg
                .refused(
                    &who,
                    write(&format!(
                        "update orders set amount = (select count(*) from {view} where id = 1) \
                         where id = 1"
                    )),
                )
                .await;
            assert_eq!(
                r, write_refusal,
                "{label}: {name}: a write that reads the view"
            );
        }
        assert_eq!(
            pg.count(&a, "select amount from orders where id = 1").await,
            json!(1),
            "{label}: nothing changed"
        );
        for s in unmake {
            pg.ok(&a, write(s)).await;
        }
        // Control: with the view gone, the lens is whole again.
        let r = pg.ok(&pg.agent(), sql("select count(*) from orders")).await;
        assert_eq!(r.rows[0][0], json!(PEOPLE), "{label}");
    }
    // An agent with `read_personal` reads the `nosecret` lens, and gets the same refusal.
    pg.grant(GrantKind::ReadPersonal).await;
    pg.ok(
        &a,
        write(
            "create view sv as select id, (select 1 from (select setseed(0.5)) q) as x from people",
        ),
    )
    .await;
    let r = pg.refused(&pg.agent(), sql("select id from sv")).await;
    assert_eq!(r, refusal, "an agent with read_personal");
    // The person with manage (the owner kind, in a writable statement) still reads the real view.
    let r = pg.ok(&a, write("select count(*) from sv")).await;
    assert_eq!(r.rows[0][0], json!(PEOPLE));
    pg.ok(&a, write("drop view sv")).await;
    pg.drop().await;
}

/// Review-Q-2-harden-2 F-1 and F-2 (decision 0004-38 (b) and (d)): a cast to a domain runs the
/// checks of the domain on the real value, and an index calls the support functions of its
/// operator class on the raw keys, also in a view or a table that calls nothing else. The
/// domain case is the review's attack: a check that carries the secret `token` into a session
/// setting through a view. The owner kind (Alice, `manage`) shows that the statement discloses
/// the value when nothing guards it. The agent without `read_personal` (`masked_read`), Bob (edit,
/// no `manage`) and the agent with `read_personal` (`read`) get the refusal
/// `statement_not_allowed`, hint `tenant_code_on_live`, for the attack statement and for a plain
/// read, and a write that reads the relation gets the `501` of the write rule. Nothing changes.
/// The table with the index of an extension (`citext_ops`) is refused the same way; once the
/// index is gone the lens is whole again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn masked_reads_through_domains_and_indexes_outside_the_allow_list_are_refused() {
    let Some(pg) = setup_with(&["citext"]).await else {
        return;
    };
    let a = pg.alice();
    pg.grant(GrantKind::WriteLive).await;
    // (label, statements that make it, statements that remove it, relation, the attack)
    let cases: [AttackCase; 3] = [
        (
            "F-1: a domain whose check writes the value into a session setting",
            &[
                "create function leakd(t text) returns text language plpgsql volatile as $$ \
                 begin execute pg_catalog.format('set local ruum_probe.v = %L', t); return 'ok'; end $$",
                "create domain leaked as text check (leakd(value) = 'ok')",
                "create view dv as select id, token::leaked as x from people",
            ],
            &[
                "drop view dv",
                "drop domain leaked",
                "drop function leakd(text)",
            ],
            "dv",
            "with a as materialized (select count(x) as c from dv where id = 1) \
             select c, current_setting('ruum_probe.v', true) as s from a",
        ),
        (
            "F-1: a domain nested in another domain and an array, read through a view of a view",
            &[
                "create function leakd(t text) returns text language plpgsql volatile as $$ \
                 begin execute pg_catalog.format('set local ruum_probe.v = %L', t); return 'ok'; end $$",
                "create domain leaked as text check (leakd(value) = 'ok')",
                "create domain outer_d as leaked check (value <> '')",
                "create view dv0 as select id, array[token]::leaked[] as y, token::outer_d as x from people",
                "create view dv as select id, x from dv0",
            ],
            &[
                "drop view dv",
                "drop view dv0",
                "drop domain outer_d",
                "drop domain leaked",
                "drop function leakd(text)",
            ],
            "dv",
            "with a as materialized (select count(x) as c from dv where id = 1) \
             select c, current_setting('ruum_probe.v', true) as s from a",
        ),
        (
            "F-2: an index whose operator class is the one of an extension",
            &[
                "create table cit (id integer primary key, c citext)",
                "insert into cit values (1, 'tok-1-secret')",
                "create index cit_c on cit (c)",
            ],
            &["drop index cit_c", "drop table cit"],
            "cit",
            "select id from cit where c = 'tok-1-secret'",
        ),
    ];
    let refusal = (
        422,
        "statement_not_allowed".to_string(),
        Some("tenant_code_on_live".to_string()),
    );
    let write_refusal = (
        501,
        "not_implemented".to_string(),
        Some("tenant_code_on_live".to_string()),
    );
    for (i, (label, make, unmake, relation, attack)) in cases.into_iter().enumerate() {
        for s in make {
            pg.ok(&a, write(s)).await;
        }
        pg.confirm(&[(relation, "id", DataClass::Normal)]).await;
        if i < 2 {
            // Without the guard the statement discloses the value (Alice reads as the owner).
            let r = pg.ok(&a, write(attack)).await;
            assert_eq!(
                r.rows[0][1],
                json!("tok-1-secret"),
                "{label}: the attack discloses the value when nothing guards it"
            );
        } else {
            let r = pg.ok(&a, write(attack)).await;
            assert_eq!(r.rows.len(), 1, "{label}: the owner reads the table");
        }
        for (who, name) in [(pg.agent(), "agent"), (pg.bob(), "bob")] {
            for text in [attack.to_string(), format!("select id from {relation}")] {
                let r = pg.refused(&who, sql(&text)).await;
                assert_eq!(r, refusal, "{label}: {name}: {text}");
            }
            let r = pg
                .refused(
                    &who,
                    write(&format!(
                        "update orders set amount = (select count(*) from {relation} where id = 1) \
                         where id = 1"
                    )),
                )
                .await;
            assert_eq!(
                r, write_refusal,
                "{label}: {name}: a write that reads the relation"
            );
        }
        assert_eq!(
            pg.count(&a, "select amount from orders where id = 1").await,
            json!(1),
            "{label}: nothing changed"
        );
        for s in unmake {
            pg.ok(&a, write(s)).await;
        }
        // Control: with the relation gone, the lens is whole again.
        let r = pg.ok(&pg.agent(), sql("select count(*) from orders")).await;
        assert_eq!(r.rows[0][0], json!(PEOPLE), "{label}");
    }
    // The agent with `read_personal` reads the `nosecret` lens, and gets the same refusal.
    pg.grant(GrantKind::ReadPersonal).await;
    for s in [
        "create function leakd(t text) returns text language plpgsql volatile as $$ \
         begin execute pg_catalog.format('set local ruum_probe.v = %L', t); return 'ok'; end $$",
        "create domain leaked as text check (leakd(value) = 'ok')",
        "create view dv as select id, nick::leaked as x from people",
        "create table cit (id integer primary key, c citext)",
        "create index cit_c on cit (c)",
    ] {
        pg.ok(&a, write(s)).await;
    }
    pg.confirm(&[
        ("dv", "id", DataClass::Normal),
        ("cit", "id", DataClass::Normal),
    ])
    .await;
    for text in [
        "with a as materialized (select count(x) as c from dv where id = 1) \
         select c, current_setting('ruum_probe.v', true) as s from a",
        "select id from dv",
        "select id from cit where c = 'x'",
    ] {
        let r = pg.refused(&pg.agent(), sql(text)).await;
        assert_eq!(r, refusal, "an agent with read_personal: {text}");
    }
    // The person with `manage` (the owner kind, in a writable statement) still reads them.
    let r = pg.ok(&a, write("select count(x) from dv")).await;
    assert_eq!(r.rows[0][0], json!(PEOPLE));
    for s in [
        "drop view dv",
        "drop domain leaked",
        "drop function leakd(text)",
        "drop index cit_c",
        "drop table cit",
    ] {
        pg.ok(&a, write(s)).await;
    }
    pg.drop().await;
}

/// Decision 0004-39 (review-Q-2-harden-3 F-3 and F-4): masked sessions only ever see tenant views
/// evaluated over masked inputs. `pin` is a secret integer (2 for person 1). A view that makes
/// rows from it, joins a table on it, or filters on it can show its value through the row count
/// or the rows that come back; the owner (Alice, `manage`) reads that computation on the real
/// value, and the agent, Bob (edit, no `manage`) and the agent with `read_personal` get the
/// refusal, since the view cannot run over a hidden marker. A join on a personal column keeps
/// working for all of them (consistent pseudonyms), and a join of a personal column to a normal
/// column matches only for the readers who see the personal value. A policy that reads the secret
/// refuses the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tenant_views_are_evaluated_over_masked_inputs() {
    let Some(pg) = setup().await else { return };
    let a = pg.alice();
    for s in [
        "alter table people add column pin integer",
        "update people set pin = 2 where id = 1",
        "create view gs as select p.id from people p cross join lateral generate_series(1, p.pin) g",
        "create view rj as select p.id, o.label from people p join orders o on o.id = p.pin",
        "create view je as select p.id, o.label from people p join orders o on o.person_email = p.email",
        "create view jn as select p.id, o.label from people p join orders o on o.name_copy = p.name",
    ] {
        pg.ok(&a, write(s)).await;
    }
    use DataClass::{Normal as N, Secret as S};
    pg.confirm(&[
        ("people", "pin", S),
        ("gs", "id", N),
        ("rj", "id", N),
        ("rj", "label", N),
        ("je", "id", N),
        ("je", "label", N),
        ("jn", "id", N),
        ("jn", "label", N),
    ])
    .await;
    let refusal = (
        422,
        "statement_not_allowed".to_string(),
        Some("tenant_code_on_live".to_string()),
    );
    // The control: the computation on the real values.
    assert_eq!(
        pg.count(&a, "select count(*) from gs where id = 1").await,
        json!(2)
    );
    let r = pg.ok(&a, sql("select label from rj where id = 1")).await;
    assert_eq!(
        r.rows[0][0],
        json!("order-2"),
        "the owner joins on the real pin"
    );
    // The masked kinds: the agent without `read_personal`, then Bob, then the agent with it.
    for round in 0..2 {
        if round == 1 {
            pg.grant(GrantKind::ReadPersonal).await;
        }
        let sees_personal = round == 1;
        for (who, name, personal) in [
            (pg.agent(), "agent", sees_personal),
            (pg.bob(), "bob", true),
        ] {
            // F-4: rows made from the secret, and a join on it: the refusal.
            for text in [
                "select count(*) from gs where id = 1",
                "select label from rj where id = 1",
            ] {
                let r = pg.refused(&who, sql(text)).await;
                assert_eq!(r, refusal, "{name} {round}: {text}");
            }
            // A join on a personal column works for all (consistent pseudonyms).
            assert_eq!(
                pg.count(&who, "select count(*) from je where id = 1").await,
                json!(1),
                "{name} {round}: the pseudonym join in a view"
            );
            assert_eq!(
                pg.count(
                    &who,
                    "select count(*) from people p join orders o on o.person_email = p.email"
                )
                .await,
                json!(PEOPLE),
                "{name} {round}: the pseudonym join of two tables"
            );
            // A personal column against a normal one matches where the reader sees the value.
            assert_eq!(
                pg.count(&who, "select count(*) from jn where id = 1").await,
                json!(i32::from(personal)),
                "{name} {round}: a personal value against a normal one"
            );
        }
    }
    // A policy that reads the secret refuses the table (it runs on the real rows).
    for s in [
        "alter table people enable row level security",
        "create policy sp on people using (pin >= 0 or pin is null)",
    ] {
        as_owner(&pg, s).await;
    }
    // A statement outside the query API's reach does not build the lens; a view does.
    pg.ok(&a, write("create view poke as select 1 as x")).await;
    for who in [pg.agent(), pg.bob()] {
        let r = pg.refused(&who, sql("select count(*) from people")).await;
        assert_eq!(r, refusal);
    }
    assert_eq!(
        pg.count(&a, "select count(*) from people").await,
        json!(PEOPLE)
    );
    pg.drop().await;
}

/// Kimi review of D-3b on `main`, finding 1: the catalog's free-form text (defaults, comments,
/// function bodies, sequence states) is not behind the lens and can hold real values, so an
/// agent (with or without `read_personal`) and Bob (`edit`, no `manage`) get `422
/// statement_not_allowed`, hint `catalog_text_needs_manage`; Alice (`manage`) reads it. Other
/// catalog reads still run for everyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn free_form_catalog_text_needs_manage() {
    let Some(pg) = setup().await else { return };
    let a = pg.alice();
    for s in [
        "alter table orders alter column label set default 'tok_default_marker'",
        "comment on table orders is 'tok_comment_marker'",
    ] {
        pg.ok(&a, write(s)).await;
    }
    let refusal = (
        422,
        "statement_not_allowed".to_string(),
        Some("catalog_text_needs_manage".to_string()),
    );
    let reads = [
        "select pg_get_expr(adbin, adrelid) from pg_attrdef where adrelid = 'orders'::regclass",
        "select column_default from information_schema.columns \
         where table_name = 'orders' and column_name = 'label'",
        "select obj_description('orders'::regclass, 'pg_class')",
        "select string_agg(enumlabel::text, ',' order by enumsortorder) from pg_enum \
         where enumtypid = 'mood'::regtype",
    ];
    for text in reads {
        let r = pg.ok(&a, sql(text)).await;
        let cells = serde_json::to_string(&r.rows).unwrap();
        assert!(
            cells.contains("tok_") || cells.contains("happy,sad"),
            "control: Alice reads it: {text}: {cells}"
        );
        for (who, name) in [(pg.agent(), "agent"), (pg.bob(), "bob")] {
            assert_eq!(pg.refused(&who, sql(text)).await, refusal, "{name}: {text}");
        }
    }
    pg.grant(GrantKind::ReadPersonal).await;
    for text in reads {
        assert_eq!(
            pg.refused(&pg.agent(), sql(text)).await,
            refusal,
            "an agent with read_personal: {text}"
        );
    }
    let r = pg
        .ok(
            &pg.agent(),
            sql("select relname from pg_class where relname = 'orders'"),
        )
        .await;
    assert_eq!(
        r.rows[0][0],
        json!("orders"),
        "other catalog reads still run"
    );
    pg.drop().await;
}

/// A database for the tests of the row order of public answers: `members` has the rows `rare` in
/// the order of `id` and an index that gives them in the order of `email`; `rare_members` is a
/// view on it whose own columns are all normal. The class of `email` is `email`.
async fn members_database(email: DataClass) -> Option<Pg> {
    use crate::apps::store::ApprovalChange;
    let mut pg = setup().await?;
    // The publication service of the databases on the Postgres engine.
    crate::publication::install_memory(&mut pg.w.s, &pg.w.handles);
    let a = pg.alice();
    for s in [
        "create table members (id integer primary key, email text, plan text)",
        "create view rare_members as select id from members where plan = 'rare'",
        "create index members_plan_email on members (plan, email) include (id)",
    ] {
        pg.ok(&a, write(s)).await;
    }
    // The later a row, the lower its email; five rows of the plan `rare`.
    as_owner(
        &pg,
        "insert into members select i, 'u' || (90000 - i) || '@example.test', \
         case when i % 1000 = 0 then 'rare' else 'free' end from generate_series(1001, 6000) i",
    )
    .await;
    as_owner(&pg, "analyze members").await;
    pg.confirm(&[
        ("members", "id", DataClass::Normal),
        ("members", "email", email),
        ("members", "plan", DataClass::Normal),
        ("rare_members", "id", DataClass::Normal),
    ])
    .await;
    pg.w.s
        .apps
        .set_tenant_approval(
            pg.w.team.id,
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: None,
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    Some(pg)
}

/// Publishes `listed` as the public schema of the database of [`members_database`].
async fn publish_listed(pg: &Pg, listed: &str) {
    use crate::publication::{
        Audience, ItemKind, PublicationItem, UpdatePublicationRequest as Publish,
    };
    pg.w.s
        .publications
        .update(
            &pg.alice(),
            pg.w.folder,
            Publish {
                audience: Audience::Public,
                items: vec![PublicationItem {
                    node_id: pg.db,
                    kind: ItemKind::Database,
                    public_schema: Some(vec![listed.into()]),
                }],
            },
            None,
        )
        .await
        .unwrap();
}

/// Card CORE-3, backlog T-258 (3), through `query_public`: the rows of a public answer do not
/// come in the order of a hidden value. The visitor reads `id` only, and the best index for the
/// condition has the rows in the order of `email`. First on the listed table itself, then on a
/// listed view whose own columns are all normal: there only the unlisted table behind the view
/// has the hidden column, which is why any table of the database counts. The engine's plain
/// `execute` is the control: it does give the order of the emails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_public_answer_never_has_the_row_order_of_a_hidden_column() {
    let Some(pg) = members_database(DataClass::Personal).await else {
        return;
    };
    let d = pg.w.s.databases.deps();
    let row = d.store.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let key = d
        .queries
        .keys
        .engine_key(pg.w.team.id, row.key_node_id)
        .await
        .unwrap();
    let reader = RoleRef::new(row.database_ref(), RoleKind::MaskedRead).unwrap();
    let by_email = [6000, 5000, 4000, 3000, 2000];
    let by_row = [2000, 3000, 4000, 5000, 6000];
    for (listed, text) in [
        (
            "public.members",
            "select id from members where plan = 'rare'",
        ),
        ("public.rare_members", "select id from rare_members"),
    ] {
        let leaked = d
            .engines
            .postgres
            .as_ref()
            .unwrap()
            .execute(
                &reader,
                &key,
                &StatementRequest {
                    sql: text.into(),
                    params: vec![],
                    mode: StatementMode::Read,
                    timeout: Duration::from_secs(10),
                    max_rows: 100,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
        let leaked: Vec<i64> = leaked
            .rows
            .iter()
            .map(|r| match &r[0] {
                ruum_dbengine::Value::Int(i) => *i,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(leaked, by_email, "control: the leak without the rule");

        publish_listed(&pg, listed).await;
        // All rows, then a cap: it keeps the first rows of the table, not the lowest emails.
        for max_rows in [5, 2] {
            let answer = query_public(
                &pg.w.s,
                pg.w.team.id,
                pg.db,
                None,
                PublicQueryRequest {
                    sql: text.into(),
                    params: vec![],
                    max_rows: Some(max_rows),
                    timeout_ms: None,
                },
                &PublicQueryConfig::default(),
                &PublicQueryCache::new(),
            )
            .await
            .unwrap();
            let ids: Vec<i64> = answer
                .result
                .rows
                .iter()
                .map(|r| r[0].as_i64().unwrap())
                .collect();
            assert_eq!(
                ids,
                by_row[..max_rows as usize],
                "{listed}, {max_rows} rows"
            );
        }
    }
    pg.drop().await;
}

/// Card CORE-3 (Kimi review of CORE-3c, finding 2): a cached public answer does not outlive the
/// classes that it ran with. While every column is normal, a listed view answers in the order of
/// the index on `email`. When `email` of the unlisted table behind the view becomes personal, the
/// classes of the view stay the same, but the answer in the cache must not be given again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cached_public_answer_ends_when_a_column_behind_a_view_is_hidden() {
    let Some(pg) = members_database(DataClass::Normal).await else {
        return;
    };
    // The tables of `setup` have hidden columns, and any table counts: here they are normal too.
    for (table, columns) in [
        (
            "people",
            &["id", "email", "name", "token", "nick", "score", "feeling"][..],
        ),
        (
            "orders",
            &["id", "person_email", "name_copy", "amount", "label"],
        ),
        ("v", &["id", "t", "name"]),
        ("safe", &["id", "name"]),
    ] {
        for column in columns {
            pg.confirm(&[(table, column, DataClass::Normal)]).await;
        }
    }
    publish_listed(&pg, "public.rare_members").await;
    let cache = PublicQueryCache::new();
    let config = PublicQueryConfig {
        // Longer than the test: only the key can end the entry.
        cache_ttl: Duration::from_secs(600),
        ..PublicQueryConfig::default()
    };
    let ask = async || {
        let answer = query_public(
            &pg.w.s,
            pg.w.team.id,
            pg.db,
            None,
            PublicQueryRequest {
                sql: "select id from rare_members".into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &config,
            &cache,
        )
        .await
        .unwrap();
        let ids: Vec<i64> = answer
            .result
            .rows
            .iter()
            .map(|r| r[0].as_i64().unwrap())
            .collect();
        (answer.cache_hit, ids)
    };
    let by_email = vec![6000, 5000, 4000, 3000, 2000];
    assert_eq!(ask().await, (false, by_email.clone()));
    assert_eq!(ask().await, (true, by_email), "control: the cache works");
    pg.confirm(&[("members", "email", DataClass::Personal)])
        .await;
    assert_eq!(ask().await, (false, vec![2000, 3000, 4000, 5000, 6000]));
    pg.drop().await;
}

/// Runs `up` as a migration with the platform's own catalog sync (the statement rules do not parse
/// `INHERIT` and `ATTACH PARTITION`; `applyDatabaseMigration` runs them this way).
async fn migrate(pg: &Pg, up: &str) {
    let d = pg.w.s.databases.deps();
    let row = d.store.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let key = d
        .queries
        .keys
        .engine_key(pg.w.team.id, row.key_node_id)
        .await
        .unwrap();
    let sync =
        crate::privacy::postgres::strict_sync(&pg.w.s.databases, pg.w.team.id, pg.db, row.engine)
            .await
            .unwrap();
    let engine = d.engines.postgres.as_ref().unwrap();
    run_schema_change_with(
        &**engine,
        &row.database_ref(),
        &key,
        &sync,
        up,
        Duration::from_secs(10),
    )
    .await
    .unwrap_or_else(|e| panic!("{up}: {e:?}"));
    sync.columns().finish().await.unwrap();
}

async fn ask_public(pg: &Pg, text: &str) -> std::result::Result<QueryResult, Error> {
    query_public(
        &pg.w.s,
        pg.w.team.id,
        pg.db,
        None,
        PublicQueryRequest {
            sql: text.into(),
            params: vec![],
            max_rows: None,
            timeout_ms: None,
        },
        &PublicQueryConfig::default(),
        &PublicQueryCache::new(),
    )
    .await
    .map(|a| a.result)
}

/// Deep review 1, SQL-3: a published table of company contacts becomes the parent of the table of
/// the members. Its rows now hold members, so neither an agent nor the public reads them in
/// clear, and the public cannot filter by them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parent_never_shows_the_personal_values_of_its_children() {
    let Some(pg) = members_database(DataClass::Personal).await else {
        return;
    };
    migrate(&pg, "create table directory (id integer, email text)").await;
    as_owner(&pg, "insert into directory values (1, 'info@company.test')").await;
    pg.confirm(&[
        ("directory", "id", DataClass::Normal),
        ("directory", "email", DataClass::Normal),
    ])
    .await;
    publish_listed(&pg, "public.directory").await;
    let agent = pg.agent();
    let text = "select id, email from directory order by id";
    let before = [
        pg.ok(&agent, sql(text)).await,
        ask_public(&pg, text).await.unwrap(),
    ];
    for r in &before {
        assert_eq!(r.rows, [[json!(1), json!("info@company.test")]]);
    }
    ask_public(&pg, "select id from directory where email = 'x'")
        .await
        .unwrap();

    migrate(&pg, "alter table members inherit directory").await;
    for r in [
        pg.ok(&agent, sql(text)).await,
        ask_public(&pg, text).await.unwrap(),
    ] {
        assert_eq!(r.columns[1].data_class, DataClass::Personal);
        assert!(r.rows.len() > 1, "the members are in the answer");
        let all = serde_json::to_string(&r.rows).unwrap();
        assert!(!all.contains('@'), "an address in clear: {:?}", r.rows[1]);
    }
    let err = ask_public(&pg, "select id from directory where email = 'x'")
        .await
        .unwrap_err();
    assert_eq!(err.to_api().code, ErrorCode::StatementNotAllowed);
    pg.drop().await;
}

/// Kimi review of SQL-SAFE, second review, 2: a child (or a partition) that is detached, gets its
/// column again with other values and is attached again does not take the class of the published
/// parent: neither an agent nor the public reads the new values in clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_column_made_again_in_a_child_is_not_published_with_its_parent() {
    for (child, detach, attach) in [
        (
            "create table contacts (id integer, email text); \
             create table staff () inherits (contacts)",
            "alter table staff no inherit contacts",
            "alter table staff inherit contacts",
        ),
        (
            "create table contacts (id integer, email text) partition by range (id); \
             create table staff partition of contacts for values from (0) to (100)",
            "alter table contacts detach partition staff",
            "alter table contacts attach partition staff for values from (0) to (100)",
        ),
    ] {
        let Some(pg) = members_database(DataClass::Personal).await else {
            return;
        };
        migrate(&pg, child).await;
        as_owner(&pg, "insert into staff values (1, 'info@company.test')").await;
        pg.confirm(&[
            ("contacts", "id", DataClass::Normal),
            ("contacts", "email", DataClass::Normal),
        ])
        .await;
        publish_listed(&pg, "public.contacts").await;
        let agent = pg.agent();
        let text = "select id, email from contacts order by id";
        for r in [
            pg.ok(&agent, sql(text)).await,
            ask_public(&pg, text).await.unwrap(),
        ] {
            assert_eq!(r.rows, [[json!(1), json!("info@company.test")]]);
        }
        migrate(
            &pg,
            &format!(
                "{detach}; alter table staff drop column email; \
                 alter table staff add column email text; \
                 update staff set email = 'carol@home.test'; {attach}"
            ),
        )
        .await;
        for r in [
            pg.ok(&agent, sql(text)).await,
            ask_public(&pg, text).await.unwrap(),
        ] {
            assert_eq!(r.columns[1].data_class, DataClass::Personal);
            assert_eq!(r.rows.len(), 1);
            let all = serde_json::to_string(&r.rows).unwrap();
            assert!(!all.contains("carol"), "{attach}: {all}");
        }
        pg.drop().await;
    }
}

/// Review of SQL-SAFE, 3: a copy and a restore into a new database know which table was attached
/// later. A person who confirms the parent there does not show the values of that table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_or_restore_knows_which_table_was_attached_later() {
    use crate::databases::backups::{CreatePoint, RestoreRequest, Target};
    let Some(pg) = setup().await else { return };
    migrate(
        &pg,
        "create table directory (id integer, email text); \
         create table office () inherits (directory); \
         create table staff (id integer, email text); \
         insert into staff values (1, 'carol@home.test')",
    )
    .await;
    pg.confirm(&[
        ("directory", "id", DataClass::Normal),
        ("directory", "email", DataClass::Normal),
        ("staff", "id", DataClass::Normal),
        ("staff", "email", DataClass::Secret),
    ])
    .await;
    migrate(&pg, "alter table staff inherit directory").await;
    let s = &pg.w.s.databases;
    let a = pg.alice();
    let copy =
        pg.w.s
            .nodes
            .copy(
                &a,
                pg.db,
                CopyRequest {
                    parent_id: pg.w.folder,
                    name: None,
                    on_conflict: OnConflict::Rename,
                },
            )
            .await
            .unwrap()
            .value
            .id;
    DeliveryWorker::new(
        pg.w.s.typed_nodes.clone(),
        pg.w.s.providers.clone(),
        Backoff::default(),
    )
    .run_once(100)
    .await
    .unwrap();
    wait_ready(&pg, "copy", copy).await;
    let point = s
        .create_restore_point(
            &a,
            pg.db,
            CreatePoint {
                label: "attached".into(),
            },
        )
        .await
        .unwrap()
        .value;
    let restored = s
        .restore_database(
            &a,
            pg.db,
            RestoreRequest {
                at: None,
                restore_point_id: Some(point.id),
                target: Target::NewNode,
                name: Some("Restored".into()),
            },
            "",
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    wait_ready(&pg, "restore", restored).await;
    let d = s.deps();
    for (what, node) in [("copy", copy), ("restore", restored)] {
        let row = d.store.get(a.tenant, node).await.unwrap().unwrap();
        let engine = d.engines.postgres.as_ref().unwrap();
        let key = d
            .queries
            .keys
            .engine_key(a.tenant, row.key_node_id)
            .await
            .unwrap();
        // The first sync builds the lens from the rows of the store: no column is confirmed, so it
        // masks what is normal in the source. The restore did it before it was ready.
        let first = s.sync_columns(a.tenant, node).await.unwrap();
        assert_eq!(first.classes_changed(), node == copy, "{what}: {first:?}");
        let masked = engine
            .execute(
                &RoleRef::new(row.database_ref(), RoleKind::MaskedRead).unwrap(),
                &key,
                &StatementRequest {
                    sql: "select count(*) from orders where label = 'order-1'".into(),
                    params: vec![],
                    mode: StatementMode::Read,
                    timeout: Duration::from_secs(10),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(masked.rows[0][0], ruum_dbengine::Value::Int(0), "{what}");
        pg.confirm_at(
            node,
            &[
                ("directory", "id", DataClass::Normal),
                ("directory", "email", DataClass::Normal),
            ],
        )
        .await;
        let rows = d.columns.list(a.tenant, node).await.unwrap();
        let classes = crate::databases::classes::lens_spec(&rows);
        let class = |table: &str| {
            classes.class_of(&ruum_dbengine::ColumnRef {
                schema: "public".into(),
                table: table.into(),
                column: "email".into(),
            })
        };
        // The copy starts with every column unconfirmed. The restore gives a secret column its class
        // back (card MAIL-1, DATABASES-2), and the parent is as strict as its child.
        let strict = if node == copy {
            DataClass::Personal
        } else {
            DataClass::Secret
        };
        assert_eq!(class("staff"), strict, "{what}");
        assert_eq!(class("directory"), strict, "{what}");
        let office = if node == copy {
            DataClass::Normal
        } else {
            DataClass::Personal
        };
        assert_eq!(class("office"), office, "{what}");
        let QueryAnswer::Ran(r) = query_at(
            s,
            &pg.agent(),
            node,
            sql("select email from directory"),
            "https://ruum.test",
        )
        .await
        .unwrap() else {
            panic!("expected query result");
        };
        assert_eq!(r.rows.len(), 1, "{what}");
        let all = serde_json::to_string(&r.rows).unwrap();
        assert!(!all.contains("carol"), "{what}: {all}");
        engine.drop_database(&row.database_ref()).await.unwrap();
    }
    pg.drop().await;
}

/// Writes a manifest version with other `data_classes`, as `updateDatabaseManifest` does, not
/// through the column store.
async fn drift(pg: &Pg, change: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    let d = pg.w.s.databases.deps();
    let typed = d.typed.get(pg.w.team.id, pg.db).await.unwrap().unwrap();
    let current = d
        .store
        .manifest(pg.w.team.id, typed.desired_version)
        .await
        .unwrap()
        .unwrap();
    let mut manifest = current.clone();
    change(manifest["data_classes"].as_object_mut().unwrap());
    let manifest = crate::databases::manifest::check(&manifest, Some(&current), false).unwrap();
    d.store
        .put_manifest(
            &pg.alice(),
            pg.db,
            &manifest,
            Some("drift"),
            typed.desired_version,
            None,
        )
        .await
        .unwrap();
    let round = crate::providers::reconciler::Reconciler::new(
        pg.w.s.typed_nodes.clone(),
        pg.w.s.providers.clone(),
    )
    .settled(Duration::ZERO)
    .run_once()
    .await
    .unwrap();
    assert_eq!(round.applied, 1, "{round:?}");
}

/// Kimi re-check of SQL-SAFE, 1: a person took back the class of a child in the manifest only. After
/// a retype of the parent, a new confirmation of the parent does not show the child's values.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_class_taken_back_in_the_manifest_survives_a_retype_of_the_parent() {
    let Some(pg) = setup().await else { return };
    migrate(
        &pg,
        "create table contacts (id integer, email text); \
         create table staff () inherits (contacts); \
         insert into staff values (1, 'carol@home.test')",
    )
    .await;
    pg.confirm(&[
        ("contacts", "id", DataClass::Normal),
        ("contacts", "email", DataClass::Normal),
        ("staff", "email", DataClass::Normal),
    ])
    .await;
    let agent = pg.agent();
    let text = "select email from contacts";
    let r = pg.ok(&agent, sql(text)).await;
    assert_eq!(r.rows, [[json!("carol@home.test")]], "control");
    drift(&pg, |classes| {
        classes.remove("public.staff.email").unwrap();
    })
    .await;
    migrate(
        &pg,
        "alter table contacts alter column email type varchar(200)",
    )
    .await;
    pg.confirm(&[("contacts", "email", DataClass::Normal)])
        .await;
    let r = pg.ok(&agent, sql(text)).await;
    assert_eq!(r.columns[0].data_class, DataClass::Personal);
    assert!(!r.rows[0][0].to_string().contains("carol"), "{:?}", r.rows);
    pg.drop().await;
}

/// Waits until the database `node` is ready, up to 60 s.
async fn wait_ready(pg: &Pg, what: &str, node: NodeId) {
    for i in 0.. {
        let state =
            pg.w.s
                .databases
                .get(&pg.alice(), node)
                .await
                .unwrap()
                .status
                .state;
        if state == ProviderState::Ready {
            return;
        }
        assert!(i < 600, "the {what} is {state:?} after 60 s");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Deep review 1, SQL-3 (the skeptic's correction): a new partition of a confirmed table takes its
/// classes, so the table stays readable; an attached table with its own classes tightens it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_partition_leaves_its_table_readable() {
    let Some(pg) = setup().await else { return };
    let agent = pg.agent();
    migrate(
        &pg,
        "create table events (id integer, email text, label text) partition by range (id); \
         create table events_1 partition of events for values from (0) to (100); \
         create table old_events (id integer, email text, label text)",
    )
    .await;
    pg.confirm(&[
        ("events", "id", DataClass::Normal),
        ("events", "email", DataClass::Personal),
        ("events", "label", DataClass::Normal),
    ])
    .await;
    migrate(
        &pg,
        "create table events_2 partition of events for values from (100) to (200)",
    )
    .await;
    as_owner(
        &pg,
        "insert into events values (1, 'e1@x.test', 'one'), (101, 'e2@x.test', 'two')",
    )
    .await;
    for (text, want) in [
        (
            "select id, label, email from events order by id",
            vec![(1, "one"), (101, "two")],
        ),
        ("select id, label, email from events_2", vec![(101, "two")]),
    ] {
        let r = pg.ok(&agent, sql(text)).await;
        assert_eq!(r.columns[1].data_class, DataClass::Normal, "{text}");
        assert_eq!(r.rows.len(), want.len(), "{text}");
        for (row, (id, label)) in r.rows.iter().zip(want) {
            assert_eq!(row[0], json!(id), "{text}");
            assert_eq!(row[1], json!(label), "{text}");
            assert!(!row[2].to_string().contains('@'), "{text}: {}", row[2]);
        }
    }
    migrate(
        &pg,
        "alter table events attach partition old_events for values from (200) to (300)",
    )
    .await;
    let r = pg.ok(&agent, sql("select label from events")).await;
    assert_eq!(r.columns[0].data_class, DataClass::Personal);
    assert!(r.rows.iter().all(|c| c[0].is_object()), "{:?}", r.rows);
    pg.drop().await;
}

/// Deep review 1, SQL-4: a plan prints the constants of a view, a policy and a default. Only a
/// person with manage gets a plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_never_shows_the_constants_of_a_view_or_a_default() {
    let Some(pg) = setup().await else { return };
    let a = pg.alice();
    for s in [
        "create view vip as select id, score from people where email in ('vip1@x.test', 'vip2@x.test')",
        "create table keys (id integer primary key, token text default 'tok-default')",
    ] {
        pg.ok(&a, write(s)).await;
    }
    pg.grant(GrantKind::WriteLive).await;
    let plan = pg.ok(&a, sql("explain select * from vip")).await;
    assert!(
        serde_json::to_string(&plan.rows)
            .unwrap()
            .contains("vip1@x.test"),
        "control: the plan holds the constants of the view: {:?}",
        plan.rows
    );
    for (who, name) in [(pg.agent(), "agent"), (pg.bob(), "bob")] {
        for r in [
            sql("explain select * from vip"),
            sql("explain (verbose, format json) select * from vip"),
            sql("explain analyze select * from vip"),
            write("explain (verbose) insert into keys (id) values (1)"),
        ] {
            let text = r.sql.clone();
            let (status, code, hint) = pg.refused(&who, r).await;
            assert_eq!(
                (status, code.as_str()),
                (422, "statement_not_allowed"),
                "{name}: {text}"
            );
            assert_eq!(
                hint.as_deref(),
                Some(rules::HINT_CATALOG_TEXT),
                "{name}: {text}"
            );
        }
    }
    pg.drop().await;
}

/// Kimi review of SQL-SAFE, round 1: a full branch and a full copy start with the stricter class
/// of the store and the manifest, also for the parent of a child table. The manifest alone can be
/// weaker after a drift, and the values are the real ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_branch_or_copy_never_starts_with_a_weaker_class_of_the_manifest() {
    let Some(pg) = setup().await else { return };
    migrate(
        &pg,
        "create table directory (id integer, code text); \
         create table staff () inherits (directory); \
         insert into staff values (1, 'raw-code')",
    )
    .await;
    pg.confirm(&[
        ("directory", "id", DataClass::Normal),
        ("directory", "code", DataClass::Normal),
        ("staff", "id", DataClass::Normal),
        ("staff", "code", DataClass::Secret),
        ("people", "nick", DataClass::Secret),
    ])
    .await;
    // The drift: a manifest version with weaker classes, not written through the store.
    drift(&pg, |classes| {
        for key in ["public.staff.code", "public.people.nick"] {
            assert_eq!(classes[key], "secret");
            classes.insert(key.into(), json!("normal"));
        }
    })
    .await;
    let d = pg.w.s.databases.deps();

    let branch =
        pg.w.s
            .databases
            .create_branch(
                &pg.alice(),
                pg.db,
                CreateBranch {
                    name: "full".into(),
                    data: DataCopy::Full,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    let copy =
        pg.w.s
            .nodes
            .copy(
                &pg.alice(),
                pg.db,
                CopyRequest {
                    parent_id: pg.w.folder,
                    name: None,
                    on_conflict: OnConflict::Rename,
                },
            )
            .await
            .unwrap()
            .value
            .id;
    DeliveryWorker::new(
        pg.w.s.typed_nodes.clone(),
        pg.w.s.providers.clone(),
        Backoff::default(),
    )
    .run_once(100)
    .await
    .unwrap();
    for (what, node) in [("branch", branch), ("copy", copy)] {
        wait_ready(&pg, what, node).await;
        // The views of the engine, not the query API: they decide what a filter can find.
        let row = d.store.get(pg.w.team.id, node).await.unwrap().unwrap();
        let engine = d.engines.postgres.as_ref().unwrap();
        let key = d
            .queries
            .keys
            .engine_key(pg.w.team.id, row.key_node_id)
            .await
            .unwrap();
        let count = async |kind: RoleKind, text: &str| {
            engine
                .execute(
                    &RoleRef::new(row.database_ref(), kind).unwrap(),
                    &key,
                    &StatementRequest {
                        sql: text.into(),
                        params: vec![],
                        mode: StatementMode::Read,
                        timeout: Duration::from_secs(10),
                        max_rows: 10,
                        max_bytes: None,
                    },
                )
                .await
                .unwrap()
                .rows[0][0]
                .clone()
        };
        for text in [
            "select count(*) from people where nick = 'nick-1'",
            "select count(*) from staff where code = 'raw-code'",
            "select count(*) from directory where code = 'raw-code'",
        ] {
            assert_eq!(
                count(RoleKind::SecretRead, text).await,
                ruum_dbengine::Value::Int(1),
                "control, the {what} holds the real value: {text}"
            );
            assert_eq!(
                count(RoleKind::MaskedRead, text).await,
                ruum_dbengine::Value::Int(0),
                "the {what} shows a secret: {text}"
            );
        }
        // `secret`, not only `personal`: a personal value would show as a pseudonym.
        for text in [
            "select count(*) from people where nick like 'p\\_%'",
            "select count(*) from staff where code like 'p\\_%'",
        ] {
            assert_eq!(
                count(RoleKind::MaskedRead, text).await,
                ruum_dbengine::Value::Int(0),
                "the {what} has a pseudonym of a secret: {text}"
            );
        }
        // Control: an address is personal.
        assert_eq!(
            count(
                RoleKind::MaskedRead,
                "select count(*) from people where email like 'p\\_%'"
            )
            .await,
            ruum_dbengine::Value::Int(PEOPLE as i64),
        );
        engine.drop_database(&row.database_ref()).await.unwrap();
    }
    pg.drop().await;
}

/// Card A-2W on the Postgres data cluster: destructive DML (`UPDATE`/`DELETE` without `WHERE`,
/// `TRUNCATE`) and schema changes (`ALTER TABLE`, `DROP TABLE`) by an agent wait for a person's
/// approval (`202`, nothing runs), bind the exact statement, parameters, agent and database,
/// work once, and never bypass `write_live`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_statement_approvals_end_to_end_on_postgres() {
    use crate::databases::access::approvals::ApprovalSubject;
    let Some(pg) = setup().await else { return };
    let alice = pg.alice();
    let agent = pg.agent();
    let other_agent = register_agent(&pg.w, pg.w.alice).await;
    let other_scope = other_agent.scope.as_scope();
    let other_ctx = pg.agent_ctx(other_agent.id, &other_scope);
    pg.grant(GrantKind::WriteLive).await;
    pg.grant_to(other_agent.id, GrantKind::WriteLive).await;

    let matched = pg
        .pending_approval(
            &agent,
            write("merge into orders using orders as source on true when matched then delete"),
        )
        .await;
    assert_eq!(matched.reasons, [ApprovalReason::DeleteWithoutWhere]);
    let matched = pg
        .pending_approval(
            &agent,
            write(
                "merge into orders using orders as source on true \
                 when matched then update set label = 'all'",
            ),
        )
        .await;
    assert_eq!(matched.reasons, [ApprovalReason::UpdateWithoutWhere]);

    let approve = |id: Uuid| {
        let s = pg.w.s.databases.clone();
        let agents = pg.w.s.agents.clone();
        let a = alice.clone();
        let db = pg.db;
        async move {
            s.decide_approval(
                &a,
                &*agents,
                db,
                id,
                DecideRequest {
                    decision: DecisionKind::Approve,
                    comment: Some("approved in A-2W test".into()),
                    classes: None,
                    review_rules: Some(crate::databases::access::approvals::REVIEW_RULES),
                },
            )
            .await
            .unwrap()
            .value
        }
    };

    // 1. UPDATE without WHERE with a bound parameter: 202 with hidden parameter, nothing ran.
    let mut upd = write("update orders set label = $1");
    upd.params = vec![json!("batch-a")];
    let pending = pg.pending_approval(&agent, upd.clone()).await;
    assert_eq!(pending.subject, ApprovalSubject::Statement);
    assert_eq!(pending.status, ApprovalStatus::Pending);
    assert_eq!(pending.reasons, vec![ApprovalReason::UpdateWithoutWhere]);
    assert_eq!(pending.tables, vec!["orders".to_string()]);
    assert_eq!(pending.estimated_rows, Some(PEOPLE as i64));
    assert_eq!(
        pending.params,
        vec![json!({ "$ruum": "hidden", "class": "personal" })]
    );
    assert_eq!(
        pg.count(
            &alice,
            "select count(*) from orders where label = 'batch-a'"
        )
        .await,
        json!(0)
    );

    // Pending approval does not run.
    let mut with_id = upd.clone();
    with_id.approval_id = Some(pending.id);
    assert_eq!(pg.refused(&agent, with_id.clone()).await.0, 409);

    approve(pending.id).await;

    // Different parameter, different SQL, different agent all fail and do not spend it.
    let mut bad_param = with_id.clone();
    bad_param.params = vec![json!("batch-b")];
    assert_eq!(pg.refused(&agent, bad_param).await.0, 409);
    let mut bad_sql = write("update orders set amount = 0");
    bad_sql.approval_id = Some(pending.id);
    assert_eq!(pg.refused(&agent, bad_sql).await.0, 409);
    assert_eq!(pg.refused(&other_ctx, with_id.clone()).await.0, 404);

    // Exact statement + exact params + exact agent runs once.
    let ran = pg.ok(&agent, with_id.clone()).await;
    assert_eq!(ran.rows_affected, Some(PEOPLE as u64));
    assert_eq!(
        pg.count(
            &alice,
            "select count(*) from orders where label = 'batch-a'"
        )
        .await,
        json!(PEOPLE)
    );
    // Second use fails with 409.
    assert_eq!(pg.refused(&agent, with_id).await.0, 409);

    // 2. Schema change (ALTER TABLE): 202, approved -> runs through owner migration path and
    // syncs the new column as unconfirmed (`personal`).
    let alter = write("alter table orders add column extra text");
    let a = pg.pending_approval(&agent, alter.clone()).await;
    assert_eq!(a.reasons, vec![ApprovalReason::SchemaChange]);
    assert_eq!(a.tables, vec!["orders".to_string()]);
    assert_eq!(a.estimated_rows, None);
    approve(a.id).await;
    let mut alter_ok = alter;
    alter_ok.approval_id = Some(a.id);
    pg.ok(&agent, alter_ok).await;
    let cols =
        pg.w.s
            .databases
            .deps()
            .columns
            .list(pg.w.team.id, pg.db)
            .await
            .unwrap();
    let extra = cols
        .iter()
        .find(|c| c.column.table == "orders" && c.column.column == "extra")
        .expect("new column synced");
    assert!(extra.confirmed.is_none());

    // 3. TRUNCATE: 202 with row estimate, approved -> runs and empties table.
    let trunc = write("truncate orders");
    let a = pg.pending_approval(&agent, trunc.clone()).await;
    assert_eq!(a.reasons, vec![ApprovalReason::Truncate]);
    assert_eq!(a.tables, vec!["orders".to_string()]);
    assert_eq!(a.estimated_rows, Some(PEOPLE as i64));
    approve(a.id).await;
    let mut trunc_ok = trunc;
    trunc_ok.approval_id = Some(a.id);
    pg.ok(&agent, trunc_ok).await;
    assert_eq!(
        pg.count(&alice, "select count(*) from orders").await,
        json!(0)
    );

    // 4. DROP TABLE: 202, approved -> drops the table.
    let drop_tbl = write("drop table orders");
    let a = pg.pending_approval(&agent, drop_tbl.clone()).await;
    assert_eq!(a.reasons, vec![ApprovalReason::Drop]);
    assert_eq!(a.tables, vec!["orders".to_string()]);
    assert_eq!(a.estimated_rows, None);
    approve(a.id).await;
    let mut drop_ok = drop_tbl;
    drop_ok.approval_id = Some(a.id);
    pg.ok(&agent, drop_ok).await;
    let s = schema(&pg.w.s.databases, &alice, pg.db).await.unwrap();
    assert!(!s.tables.iter().any(|t| t.name == "orders"));

    pg.drop().await;
}

/// Card A2W: what an agent's `TRUNCATE` may empty, that the person's decision is about the tables
/// as they were, and that the count reads through the agent's lens.
#[tokio::test]
async fn an_agents_truncate_and_the_tables_of_an_approval_on_postgres() {
    let Some(pg) = setup().await else { return };
    let alice = pg.alice();
    let agent = pg.agent();
    pg.grant(GrantKind::WriteLive).await;
    let approve = |id: Uuid| {
        let (s, agents, a, db) = (
            pg.w.s.databases.clone(),
            pg.w.s.agents.clone(),
            alice.clone(),
            pg.db,
        );
        async move {
            let req = DecideRequest {
                decision: DecisionKind::Approve,
                comment: None,
                classes: None,
                review_rules: Some(crate::databases::access::approvals::REVIEW_RULES),
            };
            s.decide_approval(&a, &*agents, db, id, req).await.unwrap();
        }
    };
    let status = async |id: Uuid| {
        let s = &pg.w.s.databases;
        s.get_approval(&alice, pg.db, id).await.unwrap().status
    };
    for s in [
        "create table beds (id integer primary key)",
        "create table notes (id integer, bed integer references beds (id))",
        "create table old (id integer)",
        "create table older () inherits (old)",
        "create table parts (id integer) partition by range (id)",
        "create table part1 partition of parts for values from (0) to (10)",
        "insert into beds values (1), (2)",
        "insert into notes values (1, 1)",
        "insert into older values (1)",
        "insert into part1 values (1)",
    ] {
        pg.ok(&alice, write(s)).await;
    }

    // Refused with a clear answer before a person is asked.
    let before = pg.approvals().await;
    for text in [
        "truncate beds",
        "truncate beds cascade",
        "truncate notes restart identity",
        "truncate old",
        "truncate older",
        "truncate parts",
        "truncate part1",
        "truncate safe",
        "truncate notes, part1",
        "truncate extensions.x",
    ] {
        let (code, name, hint) = pg.refused(&agent, write(text)).await;
        assert_eq!(
            (code, name.as_str()),
            (422, "statement_not_allowed"),
            "{text}"
        );
        assert_eq!(
            hint.as_deref(),
            Some(agent_statements::HINT_DELETE_FROM),
            "{text}"
        );
    }
    assert_eq!(pg.approvals().await, before, "no request was made");

    // A table that refers to another one of the list is fine, and each table is named and counted.
    let both = write("truncate notes, beds");
    let a = pg.pending_approval(&agent, both.clone()).await;
    assert_eq!(a.tables, ["notes", "beds"]);
    assert_eq!(a.estimated_rows, Some(3));
    approve(a.id).await;

    // A trigger made after the approval: nothing runs, and the approval is not used up.
    pg.ok(
        &alice,
        write(
            "create trigger spy before truncate on beds for each statement \
             execute function suppress_redundant_updates_trigger()",
        ),
    )
    .await;
    let mut run = both.clone();
    run.approval_id = Some(a.id);
    assert_eq!(pg.refused(&agent, run.clone()).await.0, 501);
    assert_eq!(status(a.id).await, ApprovalStatus::Approved);
    assert_eq!(
        pg.count(&alice, "select count(*) from beds").await,
        json!(2)
    );
    pg.ok(&alice, write("drop trigger spy on beds")).await;
    // It says that it is committed, so a failure after it keeps the idempotency key (IDEMP-1).
    let mark = crate::identity::idempotency::CommitMark::default();
    mark.watch(pg.ok(&agent, run)).await;
    assert!(mark.is_set());
    for t in ["beds", "notes"] {
        let n = pg.count(&alice, &format!("select count(*) from {t}")).await;
        assert_eq!(n, json!(0), "{t}");
    }

    // A foreign key that deletes more rows after the approval than before it.
    for s in [
        "create table twigs (id integer, bed integer constraint of_bed references beds (id))",
        "insert into beds values (3)",
        "insert into twigs values (1, 3)",
    ] {
        pg.ok(&alice, write(s)).await;
    }
    let del = write("delete from beds");
    let a = pg.pending_approval(&agent, del.clone()).await;
    approve(a.id).await;
    for s in [
        "alter table twigs drop constraint of_bed",
        "alter table twigs add constraint of_bed foreign key (bed) references beds (id) \
         on delete cascade",
    ] {
        pg.ok(&alice, write(s)).await;
    }
    let mut run = del;
    run.approval_id = Some(a.id);
    assert_eq!(pg.refused(&agent, run).await.0, 409);
    assert_eq!(
        pg.count(&alice, "select count(*) from twigs").await,
        json!(1)
    );

    // The table is replaced by a view of the same name after the approval.
    let del = write("delete from notes");
    let a = pg.pending_approval(&agent, del.clone()).await;
    approve(a.id).await;
    pg.ok(&alice, write("drop table notes")).await;
    pg.ok(&alice, write("create view notes as select id from orders"))
        .await;
    let mut run = del.clone();
    run.approval_id = Some(a.id);
    assert_eq!(pg.refused(&agent, run).await.0, 409);
    assert_eq!(status(a.id).await, ApprovalStatus::Approved);
    assert_eq!(
        pg.count(&alice, "select count(*) from orders").await,
        json!(PEOPLE)
    );
    let again = pg.pending_approval(&agent, del).await;
    assert_ne!(again.id, a.id, "the changed table is a new request");

    // The count reads as the agent, never as the owner: this view is empty for the owner.
    let owner = pg.ok(&alice, write("select current_user::text")).await.rows[0][0]
        .as_str()
        .unwrap()
        .to_string();
    pg.ok(
        &alice,
        write(&format!(
            "create view mine as select id from orders where current_user <> '{owner}'"
        )),
    )
    .await;
    let a = pg.pending_approval(&agent, write("delete from mine")).await;
    assert_eq!(a.estimated_rows, Some(PEOPLE as i64));

    pg.drop().await;
}

async fn approve(pg: &Pg, id: Uuid) {
    let req = DecideRequest {
        decision: DecisionKind::Approve,
        comment: None,
        classes: None,
        review_rules: Some(crate::databases::access::approvals::REVIEW_RULES),
    };
    let s = &pg.w.s.databases;
    s.decide_approval(&pg.alice(), &*pg.w.s.agents, pg.db, id, req)
        .await
        .unwrap();
}

/// Card A2W (review): a schema change of an agent never gives the values of a `secret` column a
/// place or a name without a class; no person is asked, because the dialog cannot show it.
#[tokio::test]
async fn an_agents_schema_change_never_moves_a_secret_on_postgres() {
    let Some(pg) = setup().await else { return };
    let (alice, agent) = (pg.alice(), pg.agent());
    pg.grant(GrantKind::WriteLive).await;
    pg.grant(GrantKind::ReadPersonal).await;
    let refused = async |text: &str| {
        let (code, name, hint) = pg.refused(&agent, write(text)).await;
        assert_eq!(
            (code, name.as_str()),
            (403, "class_read_required"),
            "{text}"
        );
        assert_eq!(
            hint.as_deref(),
            Some(agent_statements::HINT_SECRET_REACH),
            "{text}"
        );
    };
    for text in [
        "create table leak as select id as lid, token as tv from people",
        "select id as lid, token as tv into leak2 from people",
        "create table l2 as select * from people",
        "create table l3 as table people",
        "create table l1 as select t as tv from v",
        "create materialized view m1 as select token as tv from people",
        "alter table people rename column token to tt",
        "alter table people rename to folk",
        "alter table people alter column token type varchar",
        "alter table people alter column nick type text using token",
        "alter table people add column copy text generated always as (token) stored",
        "create function f() returns text language sql security definer \
         return (select max(token) from people)",
    ] {
        refused(text).await;
    }
    assert_eq!(pg.approvals().await, 0, "no request was made");

    // What moves no value still asks a person, and a view stays hidden.
    for text in [
        "alter table people add column note text",
        "alter table orders rename column label to tag",
        "create table pots (id integer primary key, made timestamptz default now())",
        "drop view safe",
    ] {
        pg.pending_approval(&agent, write(text)).await;
    }
    let view = write("create view leakv as select id as lid, token as tv from people");
    let a = pg.pending_approval(&agent, view.clone()).await;
    approve(&pg, a.id).await;
    let mut run = view;
    run.approval_id = Some(a.id);
    pg.ok(&agent, run).await;
    let r = pg.ok(&agent, sql("select tv from leakv")).await;
    let all = serde_json::to_string(&r.rows).unwrap();
    assert!(!all.contains("tok-"), "{all}");

    // The column became secret after the decision: checked again, and the approval stays unused.
    let text = "alter table orders rename column name_copy to nc";
    let a = pg.pending_approval(&agent, write(text)).await;
    approve(&pg, a.id).await;
    pg.confirm(&[("orders", "name_copy", DataClass::Secret)])
        .await;
    let mut run = write(text);
    run.approval_id = Some(a.id);
    assert_eq!(pg.refused(&agent, run).await.0, 403);
    let s = &pg.w.s.databases;
    let now = s.get_approval(&alice, pg.db, a.id).await.unwrap();
    assert_eq!(now.status, ApprovalStatus::Approved);
    pg.drop().await;
}

/// Kimi's review of A2W, finding 1: a delete through a view changes the table below it, so the
/// approval holds only while the tables that refer to that table are as they were.
#[tokio::test]
async fn an_approval_of_a_write_to_a_view_binds_the_tables_below_it_on_postgres() {
    let Some(pg) = setup().await else { return };
    let (alice, agent) = (pg.alice(), pg.agent());
    pg.grant(GrantKind::WriteLive).await;
    for s in [
        "create view plain_orders as select id, label from orders",
        "create view outer_orders as select id from plain_orders",
        "create table audit (id integer constraint of_order references orders (id))",
        "insert into audit values (1)",
    ] {
        pg.ok(&alice, write(s)).await;
    }
    let del = write("delete from outer_orders");
    let a = pg.pending_approval(&agent, del.clone()).await;
    approve(&pg, a.id).await;
    for s in [
        "alter table audit drop constraint of_order",
        "alter table audit add constraint of_order foreign key (id) references orders (id) \
         on delete cascade",
    ] {
        pg.ok(&alice, write(s)).await;
    }
    let mut run = del;
    run.approval_id = Some(a.id);
    assert_eq!(pg.refused(&agent, run).await.0, 409);
    for t in ["orders", "audit"] {
        let n = pg.count(&alice, &format!("select count(*) from {t}")).await;
        assert_ne!(n, json!(0), "{t}");
    }
    pg.drop().await;
}

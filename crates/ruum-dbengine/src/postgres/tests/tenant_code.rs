//! Tenant code and masked sessions (decision 0004-38, design 8.5; review-Q-2-2 P-1,
//! review-Q-2-3 R-1 and N-2, the S-21 panel).
//!
//! - The catalog check finds each kind of tenant code on its own (one clause per kind), and
//!   never the functions of the allow-listed extensions.
//! - The engine's line: a `masked_write` or `write` session never writes where tenant code
//!   exists, before the statement and again after it (the race of a trigger made in between).
//! - A guard: the catalog places that can hold a function or an expression are the ones the
//!   check knows, so a Postgres upgrade that adds one fails here.

use super::*;
use crate::postgres::depends::{TenantCode, tenant_code};
use std::time::Duration;

/// `t (id, n)` and `audit (what)`, every column `normal`, made by a migration (so the lens has
/// them), and one row in `t`.
async fn plain_fixture<'e>(engine: &'e PostgresEngine, extensions: &[&str]) -> Fixture<'e> {
    let key = vector_key();
    let mut new = conformance::new_database(Uuid::now_v7());
    new.extensions = extensions.iter().map(|e| e.to_string()).collect();
    let created = engine
        .create_database(&new, &key)
        .await
        .expect("create_database");
    let f = Fixture {
        engine,
        created,
        key,
        key_bytes: std::array::from_fn(|i| i as u8),
    };
    let request = MigrationRequest {
        up: "CREATE TABLE t (id integer PRIMARY KEY, n integer, body text, tsv tsvector); \
             CREATE TABLE audit (what text); CREATE SEQUENCE side;"
            .to_string(),
        timeout: Duration::from_secs(10),
        dry_run: false,
    };
    engine
        .apply_migration(
            f.db(),
            &f.key,
            &request,
            &ClassSync {
                personal: vec![],
                secret: vec![],
            },
        )
        .await
        .expect("migration");
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO t (id, n) VALUES (1, 0)",
        vec![],
    )
    .await
    .expect("insert");
    f
}

async fn found(engine: &PostgresEngine, f: &Fixture<'_>) -> TenantCode {
    let mut conn = dbhost(engine, f.db()).await;
    let out = tenant_code(&mut conn, &role_name(&f.created, RoleKind::Owner))
        .await
        .expect("tenant code");
    close(conn).await;
    out
}

/// Runs a script of the tenant in an `owner` session.
async fn as_owner(engine: &PostgresEngine, f: &Fixture<'_>, sql: &str) {
    let mut conn = session(engine, f.db(), RoleKind::Owner).await;
    psql(&mut conn, sql).await.expect(sql);
    close(conn).await;
}

/// A label, the tenant's script, the script that drops it, and the clause it must set.
type Case = (
    &'static str,
    &'static str,
    &'static str,
    fn(TenantCode) -> bool,
);

/// One case per clause of the check: the object alone sets its clause, and dropping it leaves
/// the database without tenant code. The functions of an allow-listed extension never count.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_kind_of_tenant_code_is_found_on_its_own() {
    let Some(engine) = engine().await else { return };
    let f = plain_fixture(&engine, &["citext", "pgcrypto"]).await;
    // Control: tables, views, an index, a sequence, the extensions, and expressions that call only
    // functions of the allow-list are no tenant code.
    as_owner(
        &engine,
        &f,
        "CREATE VIEW plain AS SELECT id, n FROM t; CREATE INDEX t_n ON t (n); \
         CREATE SEQUENCE s; CREATE TYPE mood AS ENUM ('a', 'b'); \
         ALTER TABLE t ADD CONSTRAINT n_ok CHECK (n >= 0); \
         CREATE OPERATOR ### (LEFTARG = text, RIGHTARG = text, FUNCTION = textcat); \
         CREATE VIEW listed AS SELECT id, upper(body) AS b, n + 1 AS n1, count(*) OVER () AS c FROM t; \
         CREATE INDEX t_low ON t (lower(body)); \
         ALTER TABLE t ADD COLUMN g text GENERATED ALWAYS AS (upper(body)) STORED; \
         CREATE DOMAIN small AS integer CHECK (VALUE < 1000)",
    )
    .await;
    let mut conn = dbhost(&engine, f.db()).await;
    let ext = psql(
        &mut conn,
        "SELECT count(*) FROM pg_proc WHERE pronamespace = 'extensions'::regnamespace",
    )
    .await
    .unwrap();
    close(conn).await;
    assert_ne!(ext, "0", "the extensions have functions");
    assert_eq!(found(&engine, &f).await, TenantCode::default());

    let cases: &[Case] = &[
        (
            "a plpgsql function",
            "CREATE FUNCTION f(x integer) RETURNS integer LANGUAGE plpgsql STABLE AS \
             $$ BEGIN RETURN x; END $$",
            "DROP FUNCTION f(integer)",
            |c| c.functions,
        ),
        (
            "a SQL function with a standard body",
            "CREATE FUNCTION g(x integer) RETURNS integer LANGUAGE sql IMMUTABLE RETURN x + 1",
            "DROP FUNCTION g(integer)",
            |c| c.functions,
        ),
        (
            "a procedure",
            "CREATE PROCEDURE p() LANGUAGE sql AS $$ SELECT 1 $$",
            "DROP PROCEDURE p()",
            |c| c.functions,
        ),
        (
            "an aggregate over a built-in function",
            "CREATE AGGREGATE total(integer) (SFUNC = int4pl, STYPE = integer)",
            "DROP AGGREGATE total(integer)",
            |c| c.functions,
        ),
        (
            "a range type (its constructors are functions)",
            "CREATE TYPE span AS RANGE (SUBTYPE = integer)",
            "DROP TYPE span",
            |c| c.functions,
        ),
        (
            "a trigger with a built-in function",
            "CREATE TRIGGER t_tsv BEFORE INSERT OR UPDATE ON t FOR EACH ROW \
             EXECUTE FUNCTION tsvector_update_trigger(tsv, 'pg_catalog.simple', body)",
            "DROP TRIGGER t_tsv ON t",
            |c| c.triggers && !c.functions,
        ),
        (
            "a disabled trigger",
            "CREATE TRIGGER t_off BEFORE UPDATE ON t FOR EACH ROW \
             EXECUTE FUNCTION tsvector_update_trigger(tsv, 'pg_catalog.simple', body); \
             ALTER TABLE t DISABLE TRIGGER t_off",
            "DROP TRIGGER t_off ON t",
            |c| c.triggers,
        ),
        (
            "a rule",
            "CREATE RULE t_copy AS ON UPDATE TO t DO ALSO INSERT INTO audit VALUES ('x')",
            "DROP RULE t_copy ON t",
            |c| c.rules && !c.functions && !c.triggers,
        ),
        (
            "a disabled rule",
            "CREATE RULE t_copy2 AS ON INSERT TO t DO ALSO INSERT INTO audit VALUES ('x'); \
             ALTER TABLE t DISABLE RULE t_copy2",
            "DROP RULE t_copy2 ON t",
            |c| c.rules,
        ),
        (
            "a policy",
            "CREATE POLICY t_p ON t USING (n >= 0)",
            "DROP POLICY t_p ON t",
            |c| c.policies && !c.functions,
        ),
        // Built-in functions outside the allow-list (decision 0004-38 (b), review-Q-2-harden
        // H-1): not tenant functions, but code that runs on the real rows.
        (
            "a view that calls a built-in function outside the allow-list",
            "CREATE VIEW sv AS SELECT id, setseed(n / 1000.0) IS NULL AS x FROM t",
            "DROP VIEW sv",
            |c| c.unlisted_functions && !c.functions,
        ),
        (
            "a CHECK constraint that calls a built-in function outside the allow-list",
            "ALTER TABLE t ADD CONSTRAINT c_rand CHECK (random() < 2)",
            "ALTER TABLE t DROP CONSTRAINT c_rand",
            |c| c.unlisted_functions && !c.functions,
        ),
        (
            "a domain whose CHECK calls a built-in function outside the allow-list",
            "CREATE DOMAIN d_rand AS integer CHECK (random() < 2)",
            "DROP DOMAIN d_rand",
            |c| c.unlisted_functions && !c.functions,
        ),
        (
            "an index expression outside the allow-list",
            "CREATE INDEX i_expr ON t ((array_to_tsvector(ARRAY['x' || coalesce(body, '')])))",
            "DROP INDEX i_expr",
            |c| c.unlisted_functions && !c.functions,
        ),
        (
            "a generated column outside the allow-list",
            "ALTER TABLE t ADD COLUMN gen tsvector GENERATED ALWAYS AS \
             (array_to_tsvector(ARRAY['x' || coalesce(body, '')])) STORED",
            "ALTER TABLE t DROP COLUMN gen",
            |c| c.unlisted_functions && !c.functions,
        ),
    ];
    for (label, make, drop, clause) in cases {
        as_owner(&engine, &f, make).await;
        let c = found(&engine, &f).await;
        assert!(clause(c) && c.any(), "{label}: {c:?}");
        as_owner(&engine, &f, drop).await;
        assert_eq!(
            found(&engine, &f).await,
            TenantCode::default(),
            "{label}: dropped"
        );
    }
}

fn update(sql: &str) -> StatementRequest {
    StatementRequest {
        sql: sql.to_string(),
        params: vec![],
        mode: StatementMode::Write,
        timeout: Duration::from_secs(10),
        max_rows: 100,
        max_bytes: None,
    }
}

async fn state_of(engine: &PostgresEngine, f: &Fixture<'_>) -> String {
    let mut conn = session(engine, f.db(), RoleKind::Owner).await;
    let out = psql(
        &mut conn,
        "SELECT (SELECT n FROM public.t WHERE id = 1)::text || '/' || \
                (SELECT count(*) FROM public.audit)::text || '/' || \
                (SELECT last_value::text || CASE WHEN is_called THEN '+' ELSE '' END \
                   FROM public.side)",
    )
    .await
    .unwrap();
    close(conn).await;
    out
}

/// The tenant's trigger: a `SECURITY DEFINER` function of the owner (so it can write `audit`
/// whatever the session's rights) that copies the row into `audit`, and takes a number of the
/// sequence `side`, which no rollback gives back: so the tests see whether the statement ran at
/// all (the check before it) or ran and was rolled back (the check after it).
const COPY_TRIGGER: &str = "CREATE FUNCTION public.log_it() RETURNS trigger LANGUAGE plpgsql \
     SECURITY DEFINER SET search_path = public AS \
     $$ BEGIN INSERT INTO public.audit VALUES (NEW.n::text); PERFORM nextval('public.side'); \
     RETURN NEW; END $$; \
     CREATE TRIGGER t_log AFTER UPDATE ON public.t FOR EACH ROW EXECUTE FUNCTION public.log_it()";

const DROP_TRIGGER: &str = "DROP TRIGGER t_log ON public.t; DROP FUNCTION public.log_it()";

/// The engine's line by itself: `masked_write` and `write` never write where tenant code
/// exists; `owner` does; a read of `write` runs. Then the race: a trigger made after the first
/// check and before the statement fires in the statement, and the check after it rolls the whole
/// transaction back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn masked_write_kinds_refuse_tenant_code_before_and_after_the_statement() {
    let Some(engine) = engine().await else { return };
    let f = plain_fixture(&engine, &[]).await;
    let refused = |r: Result<StatementOutcome, EngineError>| matches!(&r, Err(EngineError::StatementNotAllowed(m)) if m == "tenant_code_on_live");
    // Control: without tenant code both kinds write.
    for kind in [RoleKind::MaskedWrite, RoleKind::Write] {
        engine
            .execute(
                &f.role(kind),
                &f.key,
                &update("UPDATE t SET n = 1 WHERE id = 1"),
            )
            .await
            .expect("a write without tenant code runs");
    }
    assert_eq!(state_of(&engine, &f).await, "1/0/1");
    as_owner(&engine, &f, COPY_TRIGGER).await;
    for kind in [RoleKind::MaskedWrite, RoleKind::Write] {
        let r = engine
            .execute(
                &f.role(kind),
                &f.key,
                &update("UPDATE t SET n = 2 WHERE id = 1"),
            )
            .await;
        assert!(refused(r), "{kind:?}");
        // A read in mode write is refused too: the transaction is writable, and tenant code in
        // a view could write. The query layer sends reads of masked sessions read-only.
        let r = engine
            .execute(&f.role(kind), &f.key, &update("SELECT n FROM t"))
            .await;
        assert!(refused(r), "{kind:?}: a read in a writable transaction");
        let mut read = update("SELECT n FROM t");
        read.mode = StatementMode::Read;
        engine
            .execute(&f.role(kind), &f.key, &read)
            .await
            .expect("a read-only read runs");
    }
    assert_eq!(
        state_of(&engine, &f).await,
        "1/0/1",
        "nothing ran: the statement never started"
    );
    engine
        .execute(
            &f.role(RoleKind::Owner),
            &f.key,
            &update("UPDATE t SET n = 3 WHERE id = 1"),
        )
        .await
        .expect("the owner writes");
    assert_eq!(
        state_of(&engine, &f).await,
        "3/1/1+",
        "the trigger ran for the owner"
    );
    as_owner(
        &engine,
        &f,
        &format!("{DROP_TRIGGER}; DELETE FROM public.audit"),
    )
    .await;

    // The race: the trigger comes between the first check and the statement.
    for (kind, seq) in [(RoleKind::MaskedWrite, "2+"), (RoleKind::Write, "3+")] {
        *engine.between_checks.lock() = Some(COPY_TRIGGER.to_string());
        let r = engine
            .execute(
                &f.role(kind),
                &f.key,
                &update("UPDATE t SET n = 4 WHERE id = 1"),
            )
            .await;
        assert!(refused(r), "{kind:?}: the check after the statement");
        assert!(
            engine.between_checks.lock().is_none(),
            "{kind:?}: the script ran"
        );
        // The trigger ran (the sequence moved on, which no rollback undoes), and its copy and
        // the statement were rolled back.
        assert_eq!(
            state_of(&engine, &f).await,
            format!("3/0/{seq}"),
            "{kind:?}: the statement and the trigger's copy were rolled back"
        );
        as_owner(&engine, &f, DROP_TRIGGER).await;
    }
    // Control: with nothing made in between, the write runs.
    engine
        .execute(
            &f.role(RoleKind::MaskedWrite),
            &f.key,
            &update("UPDATE t SET n = 5 WHERE id = 1"),
        )
        .await
        .expect("the write runs");
    assert_eq!(state_of(&engine, &f).await, "5/0/3+");
}

/// Every catalog column that points to a function (`pg_get_catalog_foreign_keys`) and every
/// catalog column that holds an expression (`pg_node_tree`). Each place is covered by a clause of
/// the check, or cannot hold tenant code (see the comment of each line). A Postgres upgrade that
/// adds a place fails this test: then decide its clause and add it here.
const FUNCTION_PLACES: &[&str] = &[
    // The functions clause: a tenant function is a row of pg_proc, whatever points to it.
    "pg_aggregate.aggcombinefn",
    "pg_aggregate.aggdeserialfn",
    "pg_aggregate.aggfinalfn",
    "pg_aggregate.aggfnoid",
    "pg_aggregate.aggminvtransfn",
    "pg_aggregate.aggmtransfn",
    "pg_aggregate.aggmfinalfn",
    "pg_aggregate.aggserialfn",
    "pg_aggregate.aggtransfn",
    // Access methods, languages, FDWs, conversions, transforms, text search parsers and
    // templates: superuser only, or C functions (superuser).
    "pg_am.amhandler",
    // Support functions of operator classes and families: NOT superuser-only or C-only. Only a
    // superuser can create the class, but the function it names can be any function, an
    // extension's or one of the tenant (review-Q-2-harden-2 F-2). An index calls it on the raw
    // keys. The unlisted_support clause covers it (`allow::unlisted_index_support`, with the
    // operators of `pg_amop`); a tenant function there is also in the functions clause.
    "pg_amproc.amproc",
    "pg_cast.castfunc",
    "pg_conversion.conproc",
    // Event triggers: the event_triggers clause.
    "pg_event_trigger.evtfoid",
    "pg_foreign_data_wrapper.fdwhandler",
    "pg_foreign_data_wrapper.fdwvalidator",
    "pg_language.laninline",
    "pg_language.lanplcallfoid",
    "pg_language.lanvalidator",
    "pg_operator.oprcode",
    "pg_operator.oprjoin",
    "pg_operator.oprrest",
    "pg_proc.prosupport",
    "pg_range.rngcanonical",
    "pg_range.rngsubdiff",
    "pg_transform.trffromsql",
    "pg_transform.trftosql",
    // The triggers clause (a trigger can call a built-in function).
    "pg_trigger.tgfoid",
    "pg_ts_parser.prsend",
    "pg_ts_parser.prsheadline",
    "pg_ts_parser.prslextype",
    "pg_ts_parser.prsstart",
    "pg_ts_parser.prstoken",
    "pg_ts_template.tmplinit",
    "pg_ts_template.tmpllexize",
    "pg_type.typanalyze",
    "pg_type.typinput",
    "pg_type.typmodin",
    "pg_type.typmodout",
    "pg_type.typoutput",
    "pg_type.typreceive",
    "pg_type.typsend",
    "pg_type.typsubscript",
];

const EXPRESSION_PLACES: &[&str] = &[
    // Defaults and generated columns: built-ins only unless they call a tenant function (the
    // functions clause); a built-in default is no tenant code (design 8.5, accepted).
    "pg_attrdef.adbin",
    // Partition bounds: constants.
    "pg_class.relpartbound",
    // Check constraints and domain checks: the unlisted_checks and unlisted_domains clauses; a
    // cast to a domain in a view or policy follows the checks of the domain on the read side
    // (`allow::bad_types_cte`, review-Q-2-harden-2 F-1).
    "pg_constraint.conbin",
    // Index expressions and predicates: the unlisted_indexes clause.
    "pg_index.indexprs",
    "pg_index.indpred",
    "pg_partitioned_table.partexprs",
    // The policies clause.
    "pg_policy.polqual",
    "pg_policy.polwithcheck",
    // Function bodies and argument defaults: the functions clause.
    "pg_proc.proargdefaults",
    "pg_proc.prosqlbody",
    // Row filters of publications: logical decoding evaluates them, never a write session; a
    // publication needs CREATE on the database, which the tenant does not have.
    "pg_publication_rel.prqual",
    // Rules (a view's own `_RETURN` is its query): the rules clause.
    "pg_rewrite.ev_action",
    "pg_rewrite.ev_qual",
    // Extended statistics: evaluated by ANALYZE (owner only), never in a write. A masked copy
    // analyzes its tables only in step 4, after the `ruum_copy` entry points are gone
    // (review-d3b required change 1, `an_analyze_of_the_masked_tables_cannot_reach_ruum_copy`).
    "pg_statistic_ext.stxexprs",
    // Trigger conditions: the triggers clause.
    "pg_trigger.tgqual",
    // Domain defaults: as defaults.
    "pg_type.typdefaultbin",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_catalog_places_that_hold_code_are_known() {
    let Some(engine) = engine().await else { return };
    let f = plain_fixture(&engine, &[]).await;
    let mut conn = dbhost(&engine, f.db()).await;
    let functions = psql(
        &mut conn,
        "SELECT DISTINCT k.fktable::text || '.' || c FROM pg_get_catalog_foreign_keys() k, \
         unnest(k.fkcols) c WHERE k.pktable = 'pg_proc'::regclass ORDER BY 1",
    )
    .await
    .unwrap();
    let expressions = psql(
        &mut conn,
        "SELECT c.relname || '.' || a.attname FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid \
         WHERE c.relnamespace = 'pg_catalog'::regnamespace AND c.relkind = 'r' \
           AND a.atttypid = 'pg_node_tree'::regtype AND a.attnum > 0 AND NOT a.attisdropped \
         ORDER BY 1",
    )
    .await
    .unwrap();
    close(conn).await;
    let sorted = |list: &[&str]| {
        let mut v: Vec<String> = list.iter().map(|s| s.to_string()).collect();
        v.sort();
        v.join("\n")
    };
    assert_eq!(
        functions,
        sorted(FUNCTION_PLACES),
        "a catalog place of functions is new or gone: decide its clause of the tenant-code check"
    );
    assert_eq!(
        expressions,
        sorted(EXPRESSION_PLACES),
        "a catalog place of expressions is new or gone: decide its clause of the tenant-code check"
    );
}

// ------------------------------------------------------------- clauses that need a superuser

/// A masked write of `masked_write` and of `write` is refused by the engine with
/// `tenant_code_on_live`, and changes nothing; `owner` still writes.
async fn masked_writes_are_refused(engine: &PostgresEngine, f: &Fixture<'_>, label: &str) {
    let before = state_of(engine, f).await;
    for kind in [RoleKind::MaskedWrite, RoleKind::Write] {
        let r = engine
            .execute(
                &f.role(kind),
                &f.key,
                &update("UPDATE t SET n = n + 1 WHERE id = 1"),
            )
            .await;
        assert!(
            matches!(&r, Err(EngineError::StatementNotAllowed(m)) if m == "tenant_code_on_live"),
            "{label}: {kind:?}: {r:?}"
        );
    }
    assert_eq!(
        state_of(engine, f).await,
        before,
        "{label}: nothing changed"
    );
    assert!(
        engine.tenant_code_on_live(f.db()).await.unwrap(),
        "{label}: tenant_code_on_live"
    );
}

/// The `relations` clause by execution (decision 0004-38 (b); STATUS "Next cards" 0): a foreign
/// table of the tenant is tenant code (a write to it goes to another server). Only a superuser
/// can make a foreign data wrapper, so the superuser makes one without a handler, a server and a
/// foreign table, and gives the table to the database's `owner`. The check finds the
/// `relations` clause alone, the engine refuses masked writes, and after the drop both are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_table_counts_as_tenant_code_and_stops_masked_writes() {
    let Some(engine) = engine().await else { return };
    let f = plain_fixture(&engine, &[]).await;
    let db = f.db().engine_name.clone();
    let owner = lens::ident(&role_name(&f.created, RoleKind::Owner));
    let Some(_) = superuser(
        &db,
        &format!(
            "CREATE FOREIGN DATA WRAPPER ruum_test_fdw;
             CREATE SERVER ruum_test_srv FOREIGN DATA WRAPPER ruum_test_fdw;
             CREATE FOREIGN TABLE public.remote (id integer) SERVER ruum_test_srv;
             ALTER FOREIGN TABLE public.remote OWNER TO {owner};"
        ),
    ) else {
        return;
    };
    let c = found(&engine, &f).await;
    assert_eq!(
        c,
        TenantCode {
            relations: true,
            ..TenantCode::default()
        },
        "the foreign table sets the relations clause alone"
    );
    masked_writes_are_refused(&engine, &f, "a foreign table").await;
    superuser(
        &db,
        "DROP FOREIGN TABLE public.remote; DROP SERVER ruum_test_srv; \
         DROP FOREIGN DATA WRAPPER ruum_test_fdw;",
    );
    assert_eq!(found(&engine, &f).await, TenantCode::default(), "dropped");
    engine
        .execute(
            &f.role(RoleKind::MaskedWrite),
            &f.key,
            &update("UPDATE t SET n = n + 1 WHERE id = 1"),
        )
        .await
        .expect("a masked write runs again");
}

/// The `event_triggers` clause by execution (decision 0004-38 (b); STATUS "Next cards" 0): an
/// event trigger owned by the database's `owner`. Postgres lets only a superuser own an event
/// trigger, so the test makes the owner a superuser for the moment of the `ALTER ... OWNER`
/// (as a later grant would) and takes it back. The trigger's function lives in a schema of the
/// superuser, so the `functions` clause stays `false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_trigger_of_the_owner_counts_as_tenant_code_and_stops_masked_writes() {
    let Some(engine) = engine().await else { return };
    let f = plain_fixture(&engine, &[]).await;
    let db = f.db().engine_name.clone();
    let owner = lens::ident(&role_name(&f.created, RoleKind::Owner));
    let Some(_) = superuser(
        &db,
        &format!(
            "CREATE SCHEMA ruum_test_su;
             CREATE FUNCTION ruum_test_su.evt() RETURNS event_trigger LANGUAGE plpgsql AS
               $$ BEGIN END $$;
             CREATE EVENT TRIGGER ruum_test_evt ON ddl_command_start
               EXECUTE FUNCTION ruum_test_su.evt();
             ALTER ROLE {owner} SUPERUSER;
             ALTER EVENT TRIGGER ruum_test_evt OWNER TO {owner};
             ALTER ROLE {owner} NOSUPERUSER;"
        ),
    ) else {
        return;
    };
    let c = found(&engine, &f).await;
    assert_eq!(
        c,
        TenantCode {
            event_triggers: true,
            ..TenantCode::default()
        },
        "the event trigger sets the event_triggers clause alone"
    );
    let sites = engine.code_sites(f.db()).await.unwrap();
    assert!(sites.events && !sites.is_empty(), "{sites:?}");
    masked_writes_are_refused(&engine, &f, "an event trigger").await;
    superuser(
        &db,
        "DROP EVENT TRIGGER ruum_test_evt; DROP SCHEMA ruum_test_su CASCADE;",
    );
    assert_eq!(found(&engine, &f).await, TenantCode::default(), "dropped");
    assert!(engine.code_sites(f.db()).await.unwrap().is_empty());
}

/// Each function slot of a type (decision 0004-39 (e); STATUS "Next cards" 0): a type whose
/// input, output, receive, send, modifier input or output, analyze or subscript function, or
/// (for a range) canonical or subtype-difference function, is not built in is unvetted
/// (`bad_types`), slot by slot. A tenant cannot make such a type (a base type needs a
/// superuser), so the superuser points one slot of a tenant's type at a tenant function at a
/// time, and puts it back. This proves each slot of the clause, not an attack.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_function_slot_of_a_type_is_checked() {
    let Some(engine) = engine().await else { return };
    let f = plain_fixture(&engine, &[]).await;
    as_owner(
        &engine,
        &f,
        "CREATE TYPE slot_e AS ENUM ('a'); CREATE TYPE slot_r AS RANGE (SUBTYPE = float8); \
         CREATE FUNCTION slot_fn(x integer) RETURNS integer LANGUAGE sql IMMUTABLE RETURN x",
    )
    .await;
    let db = f.db().engine_name.clone();
    let unvetted = |ty: &'static str| {
        let engine = &engine;
        let f = &f;
        async move {
            let mut conn = dbhost(engine, f.db()).await;
            let out: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "with recursive {} select exists (select 1 from bad_types b \
                  where b.oid operator(pg_catalog.=) pg_catalog.to_regtype($2))",
                crate::postgres::allow::ctes(1)
            )))
            .persistent(false)
            .bind(crate::postgres::allow::row_functions())
            .bind(ty)
            .fetch_one(&mut conn)
            .await
            .expect("bad_types");
            close(conn).await;
            out
        }
    };
    if superuser(&db, "SELECT 1").is_none() {
        return;
    }
    assert!(!unvetted("public.slot_e").await, "control: the enum");
    assert!(!unvetted("public.slot_r").await, "control: the range");
    for slot in [
        "typinput",
        "typoutput",
        "typreceive",
        "typsend",
        "typmodin",
        "typmodout",
        "typanalyze",
        "typsubscript",
    ] {
        let old = superuser(
            &db,
            &format!("SELECT {slot}::oid FROM pg_type WHERE oid = 'public.slot_e'::regtype"),
        )
        .unwrap();
        superuser(
            &db,
            &format!(
                "UPDATE pg_type SET {slot} = 'public.slot_fn'::regproc \
                  WHERE oid = 'public.slot_e'::regtype"
            ),
        );
        assert!(unvetted("public.slot_e").await, "{slot}: unvetted");
        superuser(
            &db,
            &format!(
                "UPDATE pg_type SET {slot} = {old}::oid::regproc \
                  WHERE oid = 'public.slot_e'::regtype"
            ),
        );
        assert!(!unvetted("public.slot_e").await, "{slot}: put back");
    }
    for slot in ["rngcanonical", "rngsubdiff"] {
        let old = superuser(
            &db,
            &format!("SELECT {slot}::oid FROM pg_range WHERE rngtypid = 'public.slot_r'::regtype"),
        )
        .unwrap();
        superuser(
            &db,
            &format!(
                "UPDATE pg_range SET {slot} = 'public.slot_fn'::regproc \
                  WHERE rngtypid = 'public.slot_r'::regtype"
            ),
        );
        assert!(unvetted("public.slot_r").await, "{slot}: unvetted");
        superuser(
            &db,
            &format!(
                "UPDATE pg_range SET {slot} = {old}::oid::regproc \
                  WHERE rngtypid = 'public.slot_r'::regtype"
            ),
        );
        assert!(!unvetted("public.slot_r").await, "{slot}: put back");
    }
}

/// T-573: where a write starts a function of the tenant, one place at a time. A stamp trigger, a
/// built-in function and the functions of an extension are no such place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_place_that_starts_a_function_is_found() {
    let Some(engine) = engine().await else { return };
    let f = plain_fixture(&engine, &["citext"]).await;
    as_owner(
        &engine,
        &f,
        "CREATE FUNCTION stamp() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN NEW.n := 0; RETURN NEW; END $$; \
         CREATE TRIGGER stamp BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION stamp(); \
         ALTER TABLE t ADD COLUMN at timestamptz DEFAULT now(); \
         CREATE VIEW plain AS SELECT id, upper(body) AS b FROM t",
    )
    .await;
    assert!(engine.code_sites(f.db()).await.unwrap().is_empty());
    as_owner(
        &engine,
        &f,
        "CREATE FUNCTION f(x integer) RETURNS integer LANGUAGE plpgsql IMMUTABLE AS \
           $$ BEGIN RETURN x; END $$; \
         CREATE FUNCTION trg() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN PERFORM f(1); RETURN NEW; END $$",
    )
    .await;
    let sites = engine.code_sites(f.db()).await.unwrap();
    assert_eq!(
        sites
            .functions
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["f", "trg"]
    );
    assert!(sites.relations.is_empty() && !sites.anywhere, "{sites:?}");
    let oid = {
        let catalog = engine.catalog(f.db()).await.unwrap();
        catalog.table("public", "t").unwrap().oid.unwrap()
    };
    // The table `t`, or (`None`) no table that can be named.
    let cases: [(&str, &str, Option<u32>); 19] = [
        (
            "CREATE TRIGGER x BEFORE UPDATE ON t FOR EACH ROW WHEN (f(NEW.n) > 0) \
             EXECUTE FUNCTION stamp()",
            "DROP TRIGGER x ON t",
            Some(oid),
        ),
        (
            "CREATE TRIGGER x AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION trg()",
            "DROP TRIGGER x ON t",
            Some(oid),
        ),
        (
            "CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION \
             tsvector_update_trigger(tsv, 'pg_catalog.simple', body)",
            "DROP TRIGGER x ON t",
            Some(oid),
        ),
        (
            "CREATE RULE x AS ON INSERT TO t DO ALSO INSERT INTO audit VALUES ('x')",
            "DROP RULE x ON t",
            Some(oid),
        ),
        (
            "ALTER TABLE t ALTER COLUMN n SET DEFAULT f(1)",
            "ALTER TABLE t ALTER COLUMN n DROP DEFAULT",
            Some(oid),
        ),
        (
            "ALTER TABLE t ALTER COLUMN body SET DEFAULT table_to_xml('audit', true, true, '')::text",
            "ALTER TABLE t ALTER COLUMN body DROP DEFAULT",
            Some(oid),
        ),
        (
            "ALTER TABLE t ADD CONSTRAINT x CHECK (f(n) >= 0)",
            "ALTER TABLE t DROP CONSTRAINT x",
            Some(oid),
        ),
        (
            "ALTER TABLE t ADD CONSTRAINT x CHECK (f(n) >= 0) NOT VALID",
            "ALTER TABLE t DROP CONSTRAINT x",
            Some(oid),
        ),
        (
            "ALTER TABLE t ADD CONSTRAINT x CHECK \
             (query_to_xml('select 1', true, true, '') IS NOT NULL)",
            "ALTER TABLE t DROP CONSTRAINT x",
            Some(oid),
        ),
        (
            "CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW \
             WHEN (query_to_xml('select 1', true, true, '') IS NOT NULL) EXECUTE FUNCTION stamp()",
            "DROP TRIGGER x ON t",
            Some(oid),
        ),
        ("CREATE INDEX x ON t (f(n))", "DROP INDEX x", Some(oid)),
        (
            "ALTER TABLE t ADD COLUMN g integer GENERATED ALWAYS AS (f(n)) STORED",
            "ALTER TABLE t DROP COLUMN g",
            Some(oid),
        ),
        (
            "CREATE DOMAIN x AS integer CHECK (query_to_xml('select 1', true, true, '') IS NOT NULL)",
            "DROP DOMAIN x",
            None,
        ),
        (
            "CREATE DOMAIN x AS text DEFAULT query_to_xml('select 1', true, true, '')::text",
            "DROP DOMAIN x",
            None,
        ),
        (
            "CREATE DOMAIN x AS integer CHECK (f(VALUE) > 0)",
            "DROP DOMAIN x",
            None,
        ),
        (
            "CREATE OPERATOR ## (RIGHTARG = integer, FUNCTION = f)",
            "DROP OPERATOR ## (NONE, integer)",
            None,
        ),
        (
            "CREATE TYPE pair AS (a integer); CREATE FUNCTION p(x pair) RETURNS integer LANGUAGE sql \
             IMMUTABLE AS $$ SELECT 1 $$; CREATE CAST (pair AS integer) WITH FUNCTION p(pair)",
            "DROP CAST (pair AS integer); DROP FUNCTION p(pair); DROP TYPE pair",
            None,
        ),
        // Postgres reads these two also for a change that touches no row.
        (
            "CREATE TABLE parts (id integer) PARTITION BY RANGE (f(id))",
            "DROP TABLE parts",
            None,
        ),
        (
            "CREATE STATISTICS x ON (f(n)), id FROM t",
            "DROP STATISTICS x",
            None,
        ),
    ];
    for (make, drop, want) in cases {
        as_owner(&engine, &f, make).await;
        let sites = engine.code_sites(f.db()).await.unwrap();
        assert_eq!(sites.relations.iter().next().copied(), want, "{make}");
        assert_eq!(sites.anywhere, want.is_none(), "{make}");
        // What the plan of a query over the table can work out: an index or a check.
        let planned = want.is_some() && (make.contains(" CHECK ") || make.contains(" INDEX "));
        assert_eq!(sites.planned.contains(&oid), planned, "{make}");
        as_owner(&engine, &f, drop).await;
        let sites = engine.code_sites(f.db()).await.unwrap();
        assert!(
            sites.relations.is_empty() && !sites.anywhere,
            "{drop}: {sites:?}"
        );
    }
    // A policy: the view that it reads has the call, and the table of the policy counts too.
    as_owner(
        &engine,
        &f,
        "CREATE VIEW calls AS SELECT f(1) AS x; \
         CREATE POLICY x ON t WITH CHECK ((SELECT x FROM calls) = 1)",
    )
    .await;
    let sites = engine.code_sites(f.db()).await.unwrap();
    assert!(sites.relations.contains(&oid), "{sites:?}");
    assert_eq!(
        sites.relations.len(),
        2,
        "the view and the table: {sites:?}"
    );
}

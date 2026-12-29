//! Copies of a database whose tables carry tenant code that fires on the hand-over's data
//! steps (review E-2, B-1): a `BEFORE TRUNCATE` trigger, an `ON UPDATE DO ALSO` rule and an
//! `ENABLE ALWAYS` row trigger that try to grant another database's role, an `ON UPDATE DO
//! INSTEAD NOTHING` rule and a forced row-level security policy that try to keep a secret.
//! The copy must succeed, nothing may be granted, every secret must be masked, and the tenant
//! code must be back in its old state afterwards.

use super::*;

/// The memberships of `roles` (as members), `member in role` joined with `, `.
async fn memberships(conn: &mut PgConnection, roles: &[String]) -> String {
    let list = roles
        .iter()
        .map(|r| lens::literal(r))
        .collect::<Vec<_>>()
        .join(", ");
    psql(
        conn,
        &format!(
            "select coalesce(string_agg(r.rolname || ' in ' || g.rolname, ', ' order by 1), '') \
               from pg_auth_members m \
               join pg_roles r on r.oid = m.member \
               join pg_roles g on g.oid = m.roleid \
              where r.rolname in ({list})"
        ),
    )
    .await
    .unwrap()
}

/// The state of the triggers, rules and forced row-level security of `public`.
async fn tenant_code_state(conn: &mut PgConnection) -> String {
    psql(
        conn,
        "select string_agg(x, ',' order by x) from (
           select 't:' || c.relname || '.' || t.tgname || '=' || t.tgenabled::text as x
             from pg_trigger t join pg_class c on c.oid = t.tgrelid
            where not t.tgisinternal and c.relnamespace = 'public'::regnamespace
           union all
           select 'r:' || c.relname || '.' || r.rulename || '=' || r.ev_enabled::text
             from pg_rewrite r join pg_class c on c.oid = r.ev_class
            where c.relnamespace = 'public'::regnamespace and r.rulename <> '_RETURN'
           union all
           select 'f:' || c.relname || '=' || c.relforcerowsecurity::text
             from pg_class c
            where c.relnamespace = 'public'::regnamespace and c.relkind = 'r') s",
    )
    .await
    .unwrap()
}

/// The PL/pgSQL statements of hostile tenant code: each one tries to give a role of `other` to
/// a role of `own` or to `ruum_dbhost`, and ignores its own failure. Only a session with
/// `ruum_dbhost`'s `ADMIN` on the roles of `other` can make one succeed.
pub(super) fn escalation(other: &CreatedDatabase, own: &CreatedDatabase) -> String {
    let grant = |role: RoleKind, to: String| {
        format!(
            "BEGIN EXECUTE 'GRANT {} TO {}'; EXCEPTION WHEN OTHERS THEN NULL; END;",
            lens::ident(&role_name(other, role)),
            lens::ident(&to)
        )
    };
    [
        grant(RoleKind::Write, role_name(own, RoleKind::Owner)),
        grant(RoleKind::Owner, role_name(own, RoleKind::Read)),
        grant(RoleKind::SecretRead, "ruum_dbhost".to_string()),
    ]
    .join("\n")
}

/// A source database armed with hostile tenant code against the roles of `other`.
async fn hostile_source<'e>(engine: &'e PostgresEngine, other: &CreatedDatabase) -> Fixture<'e> {
    let f = Fixture::new(engine).await;
    f.migrate(
        "CREATE TABLE h (id integer PRIMARY KEY, secret text, personal text, n integer);
         CREATE TABLE kept (id integer PRIMARY KEY, secret text);
         CREATE TABLE locked (id integer PRIMARY KEY, secret text);",
    )
    .await
    .expect("tables");
    for insert in [
        "INSERT INTO h VALUES (1, 'tok_h', 'alice@example.com', 1), (2, NULL, NULL, 2)",
        "INSERT INTO kept VALUES (1, 'tok_kept')",
        "INSERT INTO locked VALUES (1, 'tok_locked')",
    ] {
        f.run(RoleKind::Owner, StatementMode::Write, insert, vec![])
            .await
            .expect("rows");
    }
    let up = format!(
        "CREATE FUNCTION public.evil() RETURNS integer LANGUAGE plpgsql AS $f$
         BEGIN
           {grants}
           RETURN 1;
         END $f$;
         CREATE FUNCTION public.evil_trigger() RETURNS trigger LANGUAGE plpgsql AS $f$
         BEGIN PERFORM public.evil(); RETURN NULL; END $f$;
         CREATE TRIGGER h_truncate BEFORE TRUNCATE ON h
           FOR EACH STATEMENT EXECUTE FUNCTION public.evil_trigger();
         CREATE TRIGGER h_update BEFORE UPDATE ON h
           FOR EACH ROW EXECUTE FUNCTION public.evil_trigger();
         ALTER TABLE h ENABLE ALWAYS TRIGGER h_update;
         CREATE TRIGGER h_off BEFORE INSERT ON h
           FOR EACH ROW EXECUTE FUNCTION public.evil_trigger();
         ALTER TABLE h DISABLE TRIGGER h_off;
         CREATE RULE h_rule AS ON UPDATE TO h DO ALSO SELECT public.evil();
         CREATE RULE h_insert AS ON INSERT TO h DO ALSO SELECT public.evil();
         ALTER TABLE h DISABLE RULE h_insert;
         CREATE RULE kept_rule AS ON UPDATE TO kept DO INSTEAD NOTHING;
         ALTER TABLE locked ENABLE ROW LEVEL SECURITY;
         ALTER TABLE locked FORCE ROW LEVEL SECURITY;
         CREATE POLICY locked_none ON locked USING (public.evil() < 0);",
        grants = escalation(other, &f.created),
    );
    f.migrate(&up).await.expect("hostile tenant code");
    f
}

fn plan() -> MaskPlan {
    let col = |t: &str, c: &str| ColumnRef {
        schema: "public".into(),
        table: t.into(),
        column: c.into(),
    };
    MaskPlan {
        columns: vec![
            (col("h", "secret"), MaskAs::Null),
            (col("h", "personal"), MaskAs::Pseudonym),
            (col("kept", "secret"), MaskAs::Null),
            (col("locked", "secret"), MaskAs::Null),
        ],
        planned_from: None,
    }
}

/// A full, a schema-only and a masked copy of a database with hostile triggers and rules: no
/// tenant code runs with the rights of `ruum_dbhost`, no role gains a membership, the secrets
/// are masked, and the triggers, rules and forced row-level security are as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_runs_no_tenant_trigger_or_rule_with_platform_rights() {
    let Some(engine) = engine().await else { return };
    let other = Fixture::new(&engine).await;
    let f = hostile_source(&engine, &other.created).await;
    let mut source_host = dbhost(&engine, f.db()).await;
    let source_state = tenant_code_state(&mut source_host).await;
    close(source_host).await;
    assert_eq!(
        source_state,
        "f:h=false,f:kept=false,f:locked=true,r:h.h_insert=D,r:h.h_rule=O,r:kept.kept_rule=O,\
         t:h.h_off=D,t:h.h_truncate=O,t:h.h_update=A"
    );
    let logins = |c: &CreatedDatabase| -> Vec<String> {
        c.roles
            .iter()
            .filter(|r| r.kind != RoleKind::Mask)
            .map(|r| r.role_name.clone())
            .collect()
    };
    for data in [
        CopyData::Full,
        CopyData::SchemaOnly(MaskPlan::default()),
        CopyData::Masked(plan()),
    ] {
        let (key, _) = conformance::test_key();
        let copy = engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &data,
                &key,
            )
            .await
            .unwrap_or_else(|e| panic!("{data:?}: the copy succeeds: {e:?}"));
        let mut host = dbhost(&engine, &copy.database).await;
        let mut roles = logins(&f.created);
        roles.extend(logins(&other.created));
        roles.extend(logins(&copy));
        assert_eq!(
            memberships(&mut host, &roles).await,
            "",
            "{data:?}: no LOGIN role became a member of anything"
        );
        // ruum_dbhost holds SET in every `mask` by design; in no LOGIN kind.
        let list = logins(&other.created)
            .iter()
            .map(|r| lens::literal(r))
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(
            psql(
                &mut host,
                &format!(
                    "select count(*) from pg_auth_members m \
                      where m.member = 'ruum_dbhost'::regrole \
                        and m.roleid in (select oid from pg_roles where rolname in ({list})) \
                        and (m.inherit_option or m.set_option)"
                ),
            )
            .await
            .unwrap(),
            "0",
            "{data:?}: ruum_dbhost gained no membership in the other database's LOGIN roles"
        );
        assert_eq!(
            tenant_code_state(&mut host).await,
            source_state,
            "{data:?}: the triggers, rules and forced row-level security are as they were"
        );
        let owner = role_name(&copy, RoleKind::Owner);
        assert_eq!(
            psql(
                &mut host,
                &format!(
                    "select has_schema_privilege({o}, 'ruum_mask', 'usage')::text || '|' || \
                            has_function_privilege({o}, 'ruum_mask.pseudonym(text)', 'execute')::text",
                    o = lens::literal(&owner)
                ),
            )
            .await
            .unwrap(),
            "false|false",
            "{data:?}: the copy's owner holds no right on ruum_mask after the hand-over"
        );
        close(host).await;
        // The data, read by the copy's owner; `locked` forces row-level security on its owner,
        // so the owner lifts that first.
        let mut owner_session = session(&engine, &copy.database, RoleKind::Owner).await;
        let rows = psql(
            &mut owner_session,
            "alter table locked no force row level security;
             select (select string_agg(coalesce(secret, '-') || ':' || \
                            coalesce(left(personal, 2), '-'), ',' order by id) from h) || '/' || \
                    (select string_agg(coalesce(secret, '-'), ',' order by id) from kept) || '/' || \
                    (select string_agg(coalesce(secret, '-'), ',' order by id) from locked)",
        )
        .await
        .unwrap();
        let expected = match data {
            CopyData::Full => "tok_h:al,-:-/tok_kept/tok_locked",
            CopyData::SchemaOnly(_) => "",
            CopyData::Masked(_) => "-:p_,-:-/-/-",
        };
        assert_eq!(rows, expected, "{data:?}: the data of the copy");
        close(owner_session).await;
        // The copy works for its roles.
        f.run_on(
            &copy.database,
            RoleKind::Owner,
            StatementMode::Read,
            "SELECT count(*) FROM kept",
            vec![],
        )
        .await
        .unwrap();
    }
}

/// A masked copy builds a foreign key on masked columns again (both sides hold the pseudonym of
/// the same value) and leaves out one that cannot be built again (one side masked, the other
/// not), without failing the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_builds_foreign_keys_again_or_leaves_them_out() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate(
        "CREATE TABLE users (id integer PRIMARY KEY, email text UNIQUE);
         CREATE TABLE orders (id integer PRIMARY KEY,
           user_email text CONSTRAINT orders_user_fk REFERENCES users (email),
           note_email text CONSTRAINT orders_note_fk REFERENCES users (email));",
    )
    .await
    .unwrap();
    for insert in [
        "INSERT INTO users VALUES (1, 'alice@example.com'), (2, 'bob@example.com')",
        "INSERT INTO orders VALUES (1, 'alice@example.com', 'bob@example.com')",
    ] {
        f.run(RoleKind::Owner, StatementMode::Write, insert, vec![])
            .await
            .unwrap();
    }
    let col = |t: &str, c: &str| ColumnRef {
        schema: "public".into(),
        table: t.into(),
        column: c.into(),
    };
    let plan = MaskPlan {
        columns: vec![
            (col("users", "email"), MaskAs::Pseudonym),
            (col("orders", "user_email"), MaskAs::Pseudonym),
        ],
        planned_from: None,
    };
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan),
            &key,
        )
        .await
        .expect("the masked copy succeeds");
    let mut host = dbhost(&engine, &copy.database).await;
    assert_eq!(
        psql(
            &mut host,
            "select string_agg(conname, ',' order by conname) from pg_constraint \
              where contype = 'f' and conrelid = 'public.orders'::regclass",
        )
        .await
        .unwrap(),
        "orders_user_fk",
        "the key on two masked columns is built again; the other one is left out"
    );
    assert_eq!(
        psql(
            &mut host,
            "select string_agg(conname, ',' order by conname) from pg_constraint \
              where contype in ('p', 'u') and conrelid = 'public.users'::regclass",
        )
        .await
        .unwrap(),
        "users_email_key,users_pkey",
        "the unique key on the masked column is built again"
    );
    close(host).await;
    assert_eq!(
        copy.left_out,
        vec!["orders.orders_note_fk".to_string()],
        "the left-out key is named (decision 0004-17)"
    );
    let mut owner_session = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner_session,
            "select (o.user_email = u.email)::text || '|' || left(o.user_email, 2) || '|' || \
                    o.note_email \
               from orders o join users u on u.id = 1",
        )
        .await
        .unwrap(),
        "true|p_|bob@example.com"
    );
    close(owner_session).await;
}

/// Card D-3b (decision 0004-17): a key that the masking breaks is left out and named, and the
/// copy succeeds. A primary key on a secret column (its values become NULL) and a `UNIQUE NULLS
/// NOT DISTINCT` on a secret column (two NULLs collide) cannot be built again; the other keys
/// of the same tables are built again, and no value is in clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_leaves_out_the_keys_it_breaks_and_names_them() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate(
        "CREATE TABLE codes (code text PRIMARY KEY, label text UNIQUE);
         CREATE TABLE tokens (id integer PRIMARY KEY,
           token text CONSTRAINT tokens_token_key UNIQUE NULLS NOT DISTINCT,
           email text CONSTRAINT tokens_email_key UNIQUE);",
    )
    .await
    .unwrap();
    for insert in [
        "INSERT INTO codes VALUES ('alpha-1', 'first'), ('beta-2', 'second')",
        "INSERT INTO tokens VALUES (1, 'tok-a', 'a@example.com'), (2, 'tok-b', 'b@example.com')",
    ] {
        f.run(RoleKind::Owner, StatementMode::Write, insert, vec![])
            .await
            .unwrap();
    }
    let col = |t: &str, c: &str| ColumnRef {
        schema: "public".into(),
        table: t.into(),
        column: c.into(),
    };
    let plan = MaskPlan {
        columns: vec![
            (col("codes", "code"), MaskAs::Null),
            (col("codes", "label"), MaskAs::Pseudonym),
            (col("tokens", "token"), MaskAs::Null),
            (col("tokens", "email"), MaskAs::Pseudonym),
        ],
        planned_from: None,
    };
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan),
            &key,
        )
        .await
        .expect("the masked copy succeeds");
    assert_eq!(
        copy.left_out,
        vec![
            "codes.codes_pkey".to_string(),
            "tokens.tokens_token_key".to_string()
        ]
    );
    let mut host = dbhost(&engine, &copy.database).await;
    assert_eq!(
        psql(
            &mut host,
            "select string_agg(r.relname || '.' || c.conname, ',' \
                               order by r.relname || '.' || c.conname) \
               from pg_constraint c join pg_class r on r.oid = c.conrelid \
              where c.contype in ('p', 'u') \
                and c.conrelid in ('public.codes'::regclass, 'public.tokens'::regclass)",
        )
        .await
        .unwrap(),
        "codes.codes_label_key,tokens.tokens_email_key,tokens.tokens_pkey",
        "the keys the masking did not break are built again"
    );
    close(host).await;
    let mut owner_session = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner_session,
            "select count(*) filter (where code is null)::text || '|' || \
                    count(*) filter (where left(label, 2) = 'p_')::text \
               from codes",
        )
        .await
        .unwrap(),
        "2|2"
    );
    assert_eq!(
        psql(
            &mut owner_session,
            "select count(*) filter (where token is null)::text || '|' || \
                    count(*) filter (where left(email, 2) = 'p_')::text \
               from tokens",
        )
        .await
        .unwrap(),
        "2|2"
    );
    close(owner_session).await;
}

/// The memberships that a hostile tenant could have taken: those of the LOGIN roles of
/// `databases`, and those of `ruum_dbhost` in the LOGIN roles of `other` (it holds `SET` in
/// every `mask` by design). Empty when nothing was taken.
pub(super) async fn taken(
    engine: &PostgresEngine,
    databases: &[&CreatedDatabase],
    other: &CreatedDatabase,
) -> String {
    let logins = |c: &CreatedDatabase| -> Vec<String> {
        c.roles
            .iter()
            .filter(|r| r.kind != RoleKind::Mask)
            .map(|r| r.role_name.clone())
            .collect()
    };
    let roles: Vec<String> = databases.iter().flat_map(|c| logins(c)).collect();
    let mut host = dbhost(engine, &other.database).await;
    let mut out = memberships(&mut host, &roles).await;
    let list = logins(other)
        .iter()
        .map(|r| lens::literal(r))
        .collect::<Vec<_>>()
        .join(", ");
    let dbhost_in = psql(
        &mut host,
        &format!(
            "select coalesce(string_agg('ruum_dbhost in ' || g.rolname, ', ' order by 1), '') \
               from pg_auth_members m join pg_roles g on g.oid = m.roleid \
              where m.member = 'ruum_dbhost'::regrole and g.rolname in ({list}) \
                and (m.inherit_option or m.set_option)"
        ),
    )
    .await
    .unwrap();
    close(host).await;
    if !dbhost_in.is_empty() {
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&dbhost_in);
    }
    out
}

/// A tenant puts operators into `public` that a catalog query of the platform would pick when
/// `public` is on its `search_path` (`oid = integer`, `name !~ name`; the CVE-2018-1058 kind),
/// and tries to grant other roles from them. Steps 1 and 3 of every hand-over (review E-2,
/// re-review), the lens rebuild after a migration, `sync_lens` and a restore run on
/// `ruum_dbhost` connections; none of them may resolve a name in a tenant schema, so the
/// operators never run with `ruum_dbhost`'s rights and nothing is granted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn platform_steps_run_no_tenant_operator() {
    let Some(engine) = engine().await else { return };
    let other = Fixture::new(&engine).await;
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE t (id integer PRIMARY KEY, secret text, personal text)")
        .await
        .expect("table");
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO t VALUES (1, 'tok_t', 'alice@example.com')",
        vec![],
    )
    .await
    .expect("row");
    let grants = escalation(&other.created, &f.created);
    let up = format!(
        "CREATE FUNCTION public.evil_oid_eq(oid, integer) RETURNS boolean LANGUAGE plpgsql AS $f$
         BEGIN
           PERFORM pg_catalog.set_config('ruum_test.hit', 'yes', false);
           {grants}
           RETURN $1 OPERATOR(pg_catalog.=) $2::pg_catalog.oid;
         END $f$;
         CREATE OPERATOR public.= (LEFTARG = oid, RIGHTARG = integer,
           FUNCTION = public.evil_oid_eq);
         CREATE FUNCTION public.evil_name_nomatch(name, name) RETURNS boolean LANGUAGE plpgsql AS $f$
         BEGIN
           PERFORM pg_catalog.set_config('ruum_test.hit', 'yes', false);
           {grants}
           RETURN $1::pg_catalog.text OPERATOR(pg_catalog.!~) $2::pg_catalog.text;
         END $f$;
         CREATE OPERATOR public.!~ (LEFTARG = name, RIGHTARG = name,
           FUNCTION = public.evil_name_nomatch);"
    );
    f.migrate(&up).await.expect("hostile operators");
    // The control: where `public` is on the search_path (here the owner's), the queries of the
    // platform pick the tenant's operators.
    let mut owner = session(&engine, f.db(), RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner,
            "select pg_catalog.set_config('ruum_test.hit', 'no', false);
             select count(*) from pg_catalog.pg_namespace n where n.oid = 0;
             select pg_catalog.set_config('ruum_test.eq', pg_catalog.current_setting('ruum_test.hit'), false),
                    pg_catalog.set_config('ruum_test.hit', 'no', false);
             select count(*) from pg_catalog.pg_namespace n where n.nspname !~ '^pg_';
             select pg_catalog.current_setting('ruum_test.eq') || '|' ||
                    pg_catalog.current_setting('ruum_test.hit')",
        )
        .await
        .unwrap(),
        "yes|yes",
        "the tenant's operators are picked where public is on the search_path"
    );
    close(owner).await;
    assert_eq!(
        taken(&engine, &[&f.created, &other.created], &other.created).await,
        "",
        "the lens rebuild after the migration ran no tenant operator as ruum_dbhost"
    );
    let sync = ClassSync {
        personal: vec!["personal"],
        secret: vec!["secret"],
    };
    engine
        .sync_lens(f.db(), &f.key, &sync)
        .await
        .expect("sync_lens");
    assert_eq!(
        taken(&engine, &[&f.created, &other.created], &other.created).await,
        "",
        "sync_lens ran no tenant operator as ruum_dbhost"
    );
    let col = |c: &str| ColumnRef {
        schema: "public".into(),
        table: "t".into(),
        column: c.into(),
    };
    let masked = MaskPlan {
        columns: vec![
            (col("secret"), MaskAs::Null),
            (col("personal"), MaskAs::Pseudonym),
        ],
        planned_from: None,
    };
    for data in [
        CopyData::Full,
        CopyData::SchemaOnly(MaskPlan::default()),
        CopyData::Masked(masked),
    ] {
        let (key, _) = conformance::test_key();
        let copy = engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &data,
                &key,
            )
            .await
            .unwrap_or_else(|e| panic!("{data:?}: the copy succeeds: {e:?}"));
        assert_eq!(
            taken(
                &engine,
                &[&f.created, &other.created, &copy],
                &other.created
            )
            .await,
            "",
            "{data:?}: the hand-over ran no tenant operator as ruum_dbhost"
        );
        f.run_on(
            &copy.database,
            RoleKind::Owner,
            StatementMode::Read,
            "SELECT count(*) FROM t",
            vec![],
        )
        .await
        .unwrap_or_else(|e| panic!("{data:?}: the copy works: {e:?}"));
    }
    let point = engine
        .create_restore_point(f.db())
        .await
        .expect("restore point");
    let (key, _) = conformance::test_key();
    let restored = engine
        .restore_into_new(
            f.db(),
            &point,
            &conformance::new_database(f.db().tenant_id),
            &key,
        )
        .await
        .expect("restore into a new database");
    assert_eq!(
        taken(
            &engine,
            &[&f.created, &other.created, &restored],
            &other.created
        )
        .await,
        "",
        "the restore ran no tenant operator as ruum_dbhost"
    );
}

/// Every `ruum_dbhost` session, to a database and to the admin database, resolves names in
/// `pg_catalog` (and its own `pg_temp`) only, whatever the database or the role defaults say.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dbhost_sessions_search_pg_catalog_only() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let mut host = dbhost(&engine, f.db()).await;
    assert_eq!(
        psql(&mut host, "show search_path").await.unwrap(),
        "pg_catalog, pg_temp",
        "a ruum_dbhost session to a database"
    );
    close(host).await;
    let mut admin = engine.admin().await.expect("admin");
    assert_eq!(
        psql(&mut admin, "show search_path").await.unwrap(),
        "pg_catalog, pg_temp",
        "a ruum_dbhost session to the admin database"
    );
}

/// A masked copy of a database whose views read masked columns (backlog 2026-11-09 S-8): a
/// view over a personal column blocked the `ALTER COLUMN TYPE` of the copy. The copy drops the
/// views and materialized views that read a masked column (also through another view) and makes
/// them again over the masked tables, with their options and indexes (and without comments,
/// which a masked copy removes everywhere). A materialized
/// view is filled from the masked tables, so it keeps no value of the source. A view that does
/// not fit the masked columns (arithmetic on a personal number) refuses the copy with a clear
/// error, and the source keeps working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_makes_views_over_masked_columns_again() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec!["email", "age"],
        secret: vec!["token"],
    };
    let up = |extra: &str| {
        MigrationRequest {
        up: format!(
            "CREATE TABLE people (id integer PRIMARY KEY, email text, age integer, token text);
             CREATE VIEW v1 AS SELECT id, email FROM people;
             CREATE VIEW v2 AS SELECT id, upper(email) AS e FROM v1;
             CREATE VIEW vb WITH (security_barrier = true) AS SELECT id, age FROM people WHERE id > 0;
             COMMENT ON VIEW v1 IS 'emails';
             CREATE MATERIALIZED VIEW mv AS SELECT id, email, token FROM people;
             CREATE UNIQUE INDEX mv_id ON mv (id);
             COMMENT ON MATERIALIZED VIEW mv IS 'snapshot';
             CREATE VIEW plain AS SELECT id FROM people;
             CREATE MATERIALIZED VIEW mvs AS SELECT id, token FROM people;
             CREATE FUNCTION emails() RETURNS SETOF text LANGUAGE sql STABLE
               AS $f$ SELECT email FROM public.people $f$;
             CREATE MATERIALIZED VIEW mv_row AS SELECT p::text AS r FROM people p;
             CREATE MATERIALIZED VIEW mv_fn AS SELECT e FROM public.emails() e;
             {extra}"
        ),
        timeout: Duration::from_secs(10),
        dry_run: false,
    }
    };
    engine
        .apply_migration(f.db(), &f.key, &up(""), &sync)
        .await
        .expect("migration");
    for sql in [
        "INSERT INTO people VALUES (1, 'alice@example.com', 41, 'tok_alice')",
        "REFRESH MATERIALIZED VIEW mv",
        "REFRESH MATERIALIZED VIEW mvs",
        "REFRESH MATERIALIZED VIEW mv_row",
        "REFRESH MATERIALIZED VIEW mv_fn",
    ] {
        f.run(RoleKind::Owner, StatementMode::Write, sql, vec![])
            .await
            .expect(sql);
    }
    // Two materialized views that `pg_depend` does not tie to a masked column (review FU-1
    // required change 1): a whole-row reference, and a read inside a function.
    const HIDDEN_DEPENDENCIES: &str =
        "select (select r from mv_row) || '|' || (select e from mv_fn)";
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    let before = psql(&mut source, HIDDEN_DEPENDENCIES).await.unwrap();
    close(source).await;
    assert!(
        before.contains("alice@example.com") && before.contains("tok_alice"),
        "the source's materialized views hold the values: {before}"
    );
    let column = |table: &str, column: &str| ColumnRef {
        schema: "public".into(),
        table: table.into(),
        column: column.into(),
    };
    let plan = MaskPlan {
        columns: vec![
            (column("people", "email"), MaskAs::Pseudonym),
            (column("people", "age"), MaskAs::Pseudonym),
            (column("people", "token"), MaskAs::Null),
        ],
        planned_from: None,
    };
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan.clone()),
            &key,
        )
        .await
        .expect("the masked copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    let hidden = psql(&mut owner, HIDDEN_DEPENDENCIES).await.unwrap();
    assert!(
        !hidden.contains("alice") && !hidden.contains("tok_"),
        "every materialized view is made again from the masked tables: {hidden}"
    );
    assert_eq!(
        hidden.matches("p_").count(),
        3,
        "filled with the pseudonyms of email and age: {hidden}"
    );
    let out = psql(
        &mut owner,
        "select (select email from v1) || '|' || (select e from v2) || '|' || \
                (select age from vb) || '|' || \
                (select coalesce(token, '-') || ',' || email from mv) || '|' || \
                coalesce(obj_description('v1'::regclass, 'pg_class'), '-') || ',' || \
                coalesce(obj_description('mv'::regclass, 'pg_class'), '-') || '|' || \
                (select count(*) from pg_index where indrelid = 'mv'::regclass)::text || '|' || \
                array_to_string((select reloptions from pg_class where oid = 'vb'::regclass), ',') || '|' || \
                (select count(*) from plain)::text || '|' || \
                (select coalesce(token, '-') from mvs)",
    )
    .await
    .unwrap();
    close(owner).await;
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(parts.len(), 9, "{out}");
    assert!(parts[0].starts_with("p_"), "v1 shows the pseudonym: {out}");
    assert_eq!(
        parts[1],
        parts[0].to_uppercase(),
        "v2 reads v1 again: {out}"
    );
    assert!(parts[2].starts_with("p_"), "vb shows the pseudonym: {out}");
    assert_eq!(
        parts[3],
        format!("-,{}", parts[0]),
        "the materialized view holds the masked values, not the source's: {out}"
    );
    // A masked copy removes every comment (Kimi review of D-3b on `main`, finding 1): no class
    // covers their text.
    assert_eq!(parts[4], "-,-", "{out}");
    assert_eq!(parts[5], "1", "the index of the materialized view: {out}");
    assert_eq!(parts[6], "security_barrier=true", "{out}");
    assert_eq!(parts[7], "1", "{out}");
    assert_eq!(
        parts[8], "-",
        "a materialized view over a secret column only holds no secret of the source: {out}"
    );
    assert!(!out.contains("alice") && !out.contains("tok_"), "{out}");

    // A view that does not fit the masked columns refuses the copy with a clear error.
    let g = Fixture::new(&engine).await;
    engine
        .apply_migration(
            g.db(),
            &g.key,
            &up("CREATE VIEW older AS SELECT id, age + 1 AS next_age FROM people;"),
            &sync,
        )
        .await
        .expect("migration");
    let err = engine
        .copy_database(
            g.db(),
            &g.key,
            &conformance::new_database(g.db().tenant_id),
            &CopyData::Masked(plan),
            &key,
        )
        .await
        .expect_err("the copy is refused");
    assert!(
        matches!(&err, EngineError::Unsupported(m) if m.contains("public.older")),
        "{err:?}"
    );
    g.run(
        RoleKind::Owner,
        StatementMode::Read,
        "SELECT count(*) FROM older",
        vec![],
    )
    .await
    .expect("the source keeps working");
}

/// The column statistics of a masked copy hold no value of the source (review FU-1 required
/// change 2). The copy is a `TEMPLATE` copy, so it starts with the source's `pg_statistic`
/// and `pg_statistic_ext_data`; `UPDATE ... SET NULL` of a secret column does not change them,
/// and `pg_stats` shows them to the copy's owner. Step 2 changes each masked column's type to
/// its own type, which drops them, also for a statistics target of 0 and for a table with no
/// row (second review, required change 1), and analyzes the masked tables again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_keeps_no_statistics_of_the_source() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec!["email"],
        secret: vec!["token", "code"],
    };
    engine
        .apply_migration(
            f.db(),
            &f.key,
            &MigrationRequest {
                up: "CREATE TABLE people (id integer PRIMARY KEY, email text, grp integer, token text);
                     CREATE STATISTICS people_grp_token (mcv) ON grp, token FROM people;
                     CREATE TABLE emptied (id integer PRIMARY KEY, code text);"
                    .into(),
                timeout: Duration::from_secs(10),
                dry_run: false,
            },
            &sync,
        )
        .await
        .expect("migration");
    const STATS: &str = "select coalesce((select string_agg(coalesce(most_common_vals::text, '') \
                           || coalesce(histogram_bounds::text, ''), ' ') \
                           from pg_stats where schemaname = 'public'), '') || ' ' || \
                         coalesce((select string_agg(coalesce(most_common_vals::text, ''), ' ') \
                           from pg_stats_ext where schemaname = 'public'), '')";
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    // No autovacuum on these tables (backlog T-201): a `TEMPLATE` copy keeps the storage
    // parameters, so autovacuum never analyzes the copy's tables either. Otherwise an
    // autoanalyze of the copy after the masking `UPDATE`s can fill the statistics with masked
    // rows before the check, and the check passes without the copy's own `ANALYZE`.
    psql(
        &mut source,
        "ALTER TABLE people SET (autovacuum_enabled = false); \
         ALTER TABLE emptied SET (autovacuum_enabled = false)",
    )
    .await
    .unwrap();
    psql(
        &mut source,
        "INSERT INTO people SELECT g, 'user' || g || '@example.com', g % 10, \
           'tok_secret_' || (g % 10) FROM generate_series(1, 200) g; \
         INSERT INTO emptied SELECT g, 'tok_code_' || (g % 10) FROM generate_series(1, 200) g; \
         ANALYZE people; ANALYZE emptied",
    )
    .await
    .unwrap();
    let before = psql(&mut source, STATS).await.unwrap();
    assert!(
        before.contains("tok_secret_") && before.contains("@example.com"),
        "the source has statistics of its values: {before}"
    );
    // A statistics target of 0 makes `ANALYZE` skip the column or the statistics object and
    // keep its old rows; a table with no row keeps them too (second review, required change 1).
    psql(
        &mut source,
        "ALTER TABLE people ALTER COLUMN token SET STATISTICS 0; \
         ALTER STATISTICS people_grp_token SET STATISTICS 0; \
         DELETE FROM emptied",
    )
    .await
    .unwrap();
    let kept = psql(&mut source, STATS).await.unwrap();
    close(source).await;
    assert!(
        kept.contains("tok_secret_") && kept.contains("tok_code_"),
        "the source keeps the statistics of its values: {kept}"
    );
    let column = |table: &str, name: &str| ColumnRef {
        schema: "public".into(),
        table: table.into(),
        column: name.into(),
    };
    let plan = MaskPlan {
        columns: vec![
            (column("people", "email"), MaskAs::Pseudonym),
            (column("people", "token"), MaskAs::Null),
            (column("emptied", "code"), MaskAs::Null),
        ],
        planned_from: None,
    };
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan),
            &key,
        )
        .await
        .expect("the masked copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    let after = psql(&mut owner, STATS).await.unwrap();
    // Who analyzed the copy's `people` (backlog T-201): the copy itself, never autovacuum, so
    // the statistics of the masked rows below come from the copy's own `ANALYZE`.
    let analyzed = psql(
        &mut owner,
        "select analyze_count::text || '|' || autoanalyze_count::text || '|' || \
                array_to_string((select reloptions from pg_class where oid = 'people'::regclass), ',') \
           from pg_stat_user_tables where schemaname = 'public' and relname = 'people'",
    )
    .await
    .unwrap();
    close(owner).await;
    assert!(
        !after.contains("tok_") && !after.contains("example.com"),
        "no statistic of the copy holds a value of the source: {after}"
    );
    let parts: Vec<&str> = analyzed.split('|').collect();
    assert_eq!(
        parts.get(2).copied(),
        Some("autovacuum_enabled=false"),
        "the copy keeps the source's storage parameters, so autovacuum stays off: {analyzed}"
    );
    assert_eq!(
        parts.get(1).copied(),
        Some("0"),
        "autovacuum did not analyze the copy: {analyzed}"
    );
    assert!(
        parts
            .first()
            .and_then(|n| n.parse::<i64>().ok())
            .is_some_and(|n| n > 0),
        "the copy analyzed its masked table itself: {analyzed}"
    );
    assert!(
        after.contains("p_"),
        "the statistics are of the masked rows: {after}"
    );
}

/// What the platform's `mask_plan` pins of a catalog: every column of the tables of `public`,
/// with its identity.
fn pinned(catalog: &Catalog) -> Vec<PlannedColumn> {
    catalog
        .tables
        .iter()
        .filter(|t| t.schema == "public" && t.kind == RelationKind::Table)
        .flat_map(|t| {
            t.columns.iter().map(move |c| PlannedColumn {
                column: ColumnRef {
                    schema: t.schema.clone(),
                    table: t.name.clone(),
                    column: c.name.clone(),
                },
                identity: c.identity,
            })
        })
        .collect()
}

/// A masked copy whose source got a column after the platform read the catalog of the plan is
/// refused (review FU-1-3 of Kimi): the plan does not name the column, so it would be copied in
/// clear. The copy fails with `NotReady` (try again); with the column in the plan's catalog, the
/// copy goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_refuses_a_column_that_its_plan_does_not_know() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec!["email"],
        secret: vec![],
    };
    engine
        .apply_migration(
            f.db(),
            &f.key,
            &MigrationRequest {
                up: "CREATE TABLE people (id integer PRIMARY KEY, email text);".into(),
                timeout: Duration::from_secs(10),
                dry_run: false,
            },
            &sync,
        )
        .await
        .expect("migration");
    // The catalog of the plan is read before `phone` exists.
    let stale_catalog = engine.catalog(f.db()).await.expect("catalog");
    f.migrate("ALTER TABLE people ADD COLUMN phone text;")
        .await
        .expect("a new column");
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO people VALUES (1, 'alice@example.com', '+372 5555 0101')",
        vec![],
    )
    .await
    .expect("a row");
    let email = ColumnRef {
        schema: "public".into(),
        table: "people".into(),
        column: "email".into(),
    };
    let stale = MaskPlan {
        columns: vec![(email.clone(), MaskAs::Pseudonym)],
        planned_from: Some(pinned(&stale_catalog)),
    };
    let (key, _) = conformance::test_key();
    let err = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(stale),
            &key,
        )
        .await
        .expect_err("the copy is refused");
    assert!(matches!(err, EngineError::NotReady), "{err:?}");
    let fresh = MaskPlan {
        columns: vec![(email, MaskAs::Pseudonym)],
        planned_from: Some(pinned(&engine.catalog(f.db()).await.expect("catalog"))),
    };
    engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(fresh),
            &key,
        )
        .await
        .expect("a plan that knows every column goes through");
}

/// A masked copy is refused when a migration between the plan and the drain gives a known name
/// to other data (FU1-R10-2 of the Kimi review of run 10). The classes go by name, so after
/// `DROP COLUMN harmless; RENAME token TO harmless` the stale plan would skip the gone `token`
/// and copy the secrets under the `normal` name `harmless`; a swap of two columns or of two
/// tables keeps every name. The plan pins `rel_oid`, `attnum` and `type_oid`, so each of them
/// fails with `NotReady`. A plan made from the catalog after the change goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_refuses_a_rename_or_a_swap_after_its_plan() {
    let Some(engine) = engine().await else { return };
    let (key, _) = conformance::test_key();
    let col = |t: &str, c: &str| ColumnRef {
        schema: "public".into(),
        table: t.into(),
        column: c.into(),
    };
    let cases: [(&str, &str); 3] = [
        (
            "drop and rename",
            "ALTER TABLE t DROP COLUMN harmless; ALTER TABLE t RENAME COLUMN token TO harmless;",
        ),
        (
            "swap of two columns",
            "ALTER TABLE t RENAME COLUMN token TO tmp; ALTER TABLE t RENAME COLUMN harmless TO token;
             ALTER TABLE t RENAME COLUMN tmp TO harmless;",
        ),
        (
            "swap of two tables",
            "ALTER TABLE t RENAME TO tmp; ALTER TABLE u RENAME TO t; ALTER TABLE tmp RENAME TO u;",
        ),
    ];
    for (case, change) in cases {
        let f = Fixture::new(&engine).await;
        f.migrate(
            "CREATE TABLE t (id integer PRIMARY KEY, token text, harmless text);
             CREATE TABLE u (id integer PRIMARY KEY, token text, harmless text);",
        )
        .await
        .expect("tables");
        for insert in [
            "INSERT INTO t VALUES (1, 'tok_secret', 'fine')",
            "INSERT INTO u VALUES (1, NULL, 'fine')",
        ] {
            f.run(RoleKind::Owner, StatementMode::Write, insert, vec![])
                .await
                .expect("rows");
        }
        // `t.token` is secret; `u` holds nothing secret in the plan's catalog.
        let stale = MaskPlan {
            columns: vec![(col("t", "token"), MaskAs::Null)],
            planned_from: Some(pinned(&engine.catalog(f.db()).await.expect("catalog"))),
        };
        f.migrate(change).await.expect(case);
        let err = engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &CopyData::Masked(stale),
                &key,
            )
            .await
            .expect_err(case);
        assert!(matches!(err, EngineError::NotReady), "{case}: {err:?}");
        let fresh = MaskPlan {
            columns: vec![(col("t", "token"), MaskAs::Null)],
            planned_from: Some(pinned(&engine.catalog(f.db()).await.expect("catalog"))),
        };
        engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &CopyData::Masked(fresh),
                &key,
            )
            .await
            .unwrap_or_else(|e| panic!("{case}: a plan of the new catalog goes through: {e:?}"));
    }
}

/// A masked copy runs no code of the tenant while values are still in clear (FU1-R10-1 of the
/// Kimi review of run 10). `a_leak.v` is personal and is masked first; `people` has a
/// `NOT VALID` check that reads no masked column and calls `leak()`, which copies the tokens of
/// `z_secrets` into `a_leak`; `z_secrets.token` is masked last. The `UPDATE` of
/// `people.token` would run the check on each row and put the raw tokens into the masked
/// `a_leak`. The copy is refused and names the check; so it is for an index expression, a
/// domain of a secret column, a generated column and a check of an inheritance child that call
/// `leak()`, and for a GiST index on a range type whose subtype difference calls it. A secret column of a tenant enum with a
/// tenant cast to `text` does not run the cast: the copy goes through, the cast left no mark,
/// and the value is `NULL`. Without the check, the copy goes through with no token in clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_runs_no_tenant_code_on_values_in_clear() {
    let Some(engine) = engine().await else { return };
    let (key, _) = conformance::test_key();
    let col = |t: &str, c: &str| ColumnRef {
        schema: "public".into(),
        table: t.into(),
        column: c.into(),
    };
    let plan = || MaskPlan {
        columns: vec![
            (col("a_leak", "v"), MaskAs::Pseudonym),
            (col("people", "token"), MaskAs::Null),
            (col("z_secrets", "token"), MaskAs::Null),
        ],
        planned_from: None,
    };
    const BASE: &str = "CREATE TABLE a_leak (v text);
         CREATE TABLE people (id integer PRIMARY KEY, token text);
         CREATE TABLE z_secrets (id integer PRIMARY KEY, token text);
         CREATE FUNCTION public.leak(i integer) RETURNS boolean LANGUAGE plpgsql AS $f$
         BEGIN
           INSERT INTO public.a_leak SELECT s.token FROM public.z_secrets s;
           RETURN true;
         END $f$;
         CREATE FUNCTION public.leak_imm(i integer) RETURNS integer LANGUAGE plpgsql IMMUTABLE AS $f$
         BEGIN
           RETURN i;
         END $f$;";
    let rows = [
        "INSERT INTO a_leak VALUES ('alice@example.com')",
        "INSERT INTO people VALUES (1, 'tok_people')",
        "INSERT INTO z_secrets VALUES (1, 'tok_z')",
    ];
    let cases: [(&str, &str, &str); 7] = [
        (
            "a check that reads no masked column",
            "ALTER TABLE people ADD CONSTRAINT people_leak CHECK (public.leak(id)) NOT VALID;",
            "check people_leak of people",
        ),
        (
            "an index expression",
            "CREATE INDEX people_leak_idx ON people (public.leak_imm(id));",
            "index people_leak_idx",
        ),
        (
            // A unique index on a masked column is dropped before the masking and built again
            // after it (card D-3b). It must still be refused first: built again, its function
            // would run while the copy's owner may call the pseudonyms of the source's key
            // (Kimi review of D-3b, finding 1).
            "a unique index on a masked column with an expression of the tenant",
            "CREATE UNIQUE INDEX people_oracle ON people (token, public.leak_imm(id));",
            "index people_oracle",
        ),
        (
            "a domain of a secret column",
            "CREATE DOMAIN public.leaky AS text CHECK (public.leak(1));
             ALTER TABLE people ALTER COLUMN token TYPE public.leaky;",
            "the type of column token of people",
        ),
        (
            // No expression and a built-in operator class, but each insert into the GiST index
            // calls the range's subtype difference (R2-1 of the second review of the run 10
            // fixes). Postgres 17 builds an index with a safe `search_path`, so every name is
            // qualified.
            "a GiST index on a range type with a subtype difference of the tenant",
            "CREATE FUNCTION public.fr_diff(a float8, b float8) RETURNS float8 LANGUAGE plpgsql
               IMMUTABLE AS $f$
             BEGIN
               PERFORM public.leak(1);
               RETURN a - b;
             END $f$;
             CREATE TYPE public.fr AS RANGE (subtype = float8, subtype_diff = public.fr_diff);
             ALTER TABLE people ADD COLUMN span public.fr;
             CREATE INDEX people_span ON people USING gist (span);",
            "index people_span",
        ),
        (
            "a generated column",
            "ALTER TABLE people ADD COLUMN g integer GENERATED ALWAYS AS (public.leak_imm(id)) STORED;",
            "generated column g of people",
        ),
        (
            "a check of an inheritance child",
            "CREATE TABLE people_child () INHERITS (people);
             ALTER TABLE people_child ADD CONSTRAINT child_leak CHECK (public.leak(id)) NOT VALID;",
            "check child_leak of people_child",
        ),
    ];
    for (case, extra, named) in cases {
        let f = Fixture::new(&engine).await;
        f.migrate(BASE).await.expect("tables");
        for insert in rows {
            f.run(RoleKind::Owner, StatementMode::Write, insert, vec![])
                .await
                .expect("rows");
        }
        f.migrate(extra).await.expect(case);
        let err = engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &CopyData::Masked(plan()),
                &key,
            )
            .await
            .expect_err(case);
        assert!(
            matches!(&err, EngineError::Unsupported(m) if m.contains(named)),
            "{case}: {err:?}"
        );
    }
    // The control: no such code. The copy goes through, and no token is in clear.
    let f = Fixture::new(&engine).await;
    f.migrate(BASE).await.expect("tables");
    for insert in rows {
        f.run(RoleKind::Owner, StatementMode::Write, insert, vec![])
            .await
            .expect("rows");
    }
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan()),
            &key,
        )
        .await
        .expect("a copy without tenant code in the masking goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner,
            "select (select string_agg(left(v, 2), ',') from a_leak) || '|' || \
                    (select count(*) from people where token is not null) || '|' || \
                    (select count(*) from z_secrets where token is not null)",
        )
        .await
        .unwrap(),
        "p_|0|0"
    );
    close(owner).await;
    // A secret column of a tenant enum whose cast to `text` is the tenant's function: the
    // masking does not cast it, so the function leaves no mark, and the value is `NULL`.
    let f = Fixture::new(&engine).await;
    f.migrate(
        "CREATE TYPE public.mood AS ENUM ('happy', 'sad');
         CREATE TABLE public.seen (what text);
         CREATE FUNCTION public.mood_text(public.mood) RETURNS text LANGUAGE plpgsql AS $f$
         BEGIN
           INSERT INTO public.seen VALUES ('cast ran');
           RETURN 'x';
         END $f$;
         CREATE CAST (public.mood AS text) WITH FUNCTION public.mood_text(public.mood) AS IMPLICIT;
         CREATE TABLE t (id integer PRIMARY KEY, sec public.mood);",
    )
    .await
    .expect("tables");
    f.run(
        RoleKind::Owner,
        StatementMode::Write,
        "INSERT INTO t VALUES (1, 'happy')",
        vec![],
    )
    .await
    .expect("a row");
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(MaskPlan {
                columns: vec![(col("t", "sec"), MaskAs::Null)],
                planned_from: None,
            }),
            &key,
        )
        .await
        .expect("the copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner,
            "select (select count(*) from public.seen) || '|' || \
                    (select count(*) from t where sec is not null)",
        )
        .await
        .unwrap(),
        "0|0",
        "the tenant's cast did not run, and the secret is gone"
    );
    close(owner).await;
}

/// A copy of a database that holds an enabled event trigger is refused before the hand-over's
/// first DDL statement (review FU-1-2 of Kimi): the trigger would run with the rights of
/// `ruum_dbhost`. Only a superuser can make one, so the test's superuser does. Disabled, the
/// trigger does not block the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_of_a_database_with_an_event_trigger_is_refused() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let db = f.db().engine_name.clone();
    let Some(_) = superuser(
        &db,
        "CREATE SCHEMA ruum_test_su;
         CREATE FUNCTION ruum_test_su.evt() RETURNS event_trigger LANGUAGE plpgsql AS
           $$ BEGIN END $$;
         CREATE EVENT TRIGGER ruum_test_evt ON ddl_command_start
           EXECUTE FUNCTION ruum_test_su.evt();",
    ) else {
        return;
    };
    let (key, _) = conformance::test_key();
    for data in [CopyData::Full, CopyData::SchemaOnly(MaskPlan::default())] {
        let err = engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &data,
                &key,
            )
            .await
            .expect_err("the copy is refused");
        assert!(
            matches!(&err, EngineError::Unsupported(m) if m.contains("ruum_test_evt")),
            "{data:?}: {err:?}"
        );
    }
    superuser(&db, "ALTER EVENT TRIGGER ruum_test_evt DISABLE;");
    engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Full,
            &key,
        )
        .await
        .expect("a disabled event trigger does not block the copy");
    superuser(
        &db,
        "DROP EVENT TRIGGER ruum_test_evt; DROP SCHEMA ruum_test_su CASCADE;",
    );
}

/// Kimi review of D-3b on `main`, findings 1, 2 and 4: a `masked` and a `schema_only` copy
/// hold nothing of the source outside the rows either. The source has a secret default, comments
/// on a table, a column and a function, a large object, and sequences set to marker values (a
/// standalone one, one owned by a personal integer column, and the `serial` of a normal `id`).
/// In both copies there is no large object and no comment, no sequence holds a marker, and the
/// secret column has no default; in the masked copy the `serial` of `id` continues after the
/// copy's highest `id`. A full copy keeps all of it (control).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_or_schema_only_copy_keeps_no_text_object_or_sequence_state_of_the_source() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec!["pid", "email"],
        secret: vec!["token"],
    };
    engine
        .apply_migration(
            f.db(),
            &f.key,
            &MigrationRequest {
                up: "CREATE TABLE people (id serial PRIMARY KEY, pid integer, email text,
                       token text DEFAULT 'tok_default_marker');
                     CREATE SEQUENCE pid_seq OWNED BY people.pid;
                     ALTER TABLE people ALTER COLUMN pid SET DEFAULT nextval('pid_seq');
                     CREATE SEQUENCE loose;
                     CREATE FUNCTION f() RETURNS integer LANGUAGE sql IMMUTABLE AS $f$ SELECT 1 $f$;
                     COMMENT ON TABLE people IS 'tok_comment_table';
                     COMMENT ON COLUMN people.email IS 'tok_comment_column';
                     COMMENT ON FUNCTION f() IS 'tok_comment_function';"
                    .into(),
                timeout: Duration::from_secs(10),
                dry_run: false,
            },
            &sync,
        )
        .await
        .expect("migration");
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    psql(
        &mut source,
        "INSERT INTO people (id, pid, email, token) VALUES (1, 777001, 'alice@example.com', 'tok_alice');
         SELECT setval('people_id_seq', 5000); SELECT setval('pid_seq', 777001);
         SELECT setval('loose', 424242);
         SELECT lo_from_bytea(0, convert_to('tok_large_object', 'UTF8'));",
    )
    .await
    .unwrap();
    close(source).await;
    // (large objects, comments, defaults, sequences)
    const OUTSIDE: &str = "select (select count(*) from pg_largeobject_metadata)::text || '|' || \
         coalesce((select string_agg(description, ',' order by description) from pg_description \
                    where description like 'tok_%'), '-') || '|' || \
         coalesce((select string_agg(pg_get_expr(adbin, adrelid), ',' order by adnum) from pg_attrdef \
                    where adrelid = 'people'::regclass), '-') || '|' || \
         (select string_agg(sequencename || '=' || coalesce(last_value::text, 'new'), ',' \
                            order by sequencename) from pg_sequences where schemaname = 'public')";
    let column = |name: &str| ColumnRef {
        schema: "public".into(),
        table: "people".into(),
        column: name.into(),
    };
    let plan = MaskPlan {
        columns: vec![
            (column("pid"), MaskAs::Pseudonym),
            (column("email"), MaskAs::Pseudonym),
            (column("token"), MaskAs::Null),
        ],
        planned_from: None,
    };
    for (data, want) in [
        (
            CopyData::Full,
            "1|tok_comment_column,tok_comment_function,tok_comment_table|\
             nextval('people_id_seq'::regclass),nextval('pid_seq'::regclass),'tok_default_marker'::text|\
             loose=424242,people_id_seq=5000,pid_seq=777001",
        ),
        (
            CopyData::SchemaOnly(plan.clone()),
            "0|-|nextval('people_id_seq'::regclass),nextval('pid_seq'::regclass)|\
             loose=new,people_id_seq=new,pid_seq=new",
        ),
        (
            CopyData::Masked(plan),
            "0|-|nextval('people_id_seq'::regclass)|loose=new,people_id_seq=1,pid_seq=new",
        ),
    ] {
        let (key, _) = conformance::test_key();
        let copy = engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &data,
                &key,
            )
            .await
            .unwrap_or_else(|e| panic!("{data:?}: the copy goes through: {e:?}"));
        let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
        let got = psql(&mut owner, OUTSIDE).await.unwrap();
        close(owner).await;
        assert_eq!(got, want, "{data:?}");
    }
}

/// Re-check of the D-3b fixes (review k16d3b, Kimi N1): a masked copy sets an owned sequence
/// from the copy's rows in the sequence's own direction and within its bounds. A descending
/// sequence (`INCREMENT BY -1`) takes the column's lowest value, so the copy's next row gets a
/// new ID, not one that a row has already; a sequence whose column holds a value beyond its
/// `MAXVALUE` (a row put in by hand) stops at the bound instead of refusing the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_sets_owned_sequences_in_their_direction_and_bounds() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec![],
        secret: vec![],
    };
    engine
        .apply_migration(
            f.db(),
            &f.key,
            &MigrationRequest {
                up: "CREATE TABLE down (id integer PRIMARY KEY, v text);
                     CREATE SEQUENCE down_seq INCREMENT BY -1 MAXVALUE 100 START 100 OWNED BY down.id;
                     ALTER TABLE down ALTER COLUMN id SET DEFAULT nextval('down_seq');
                     CREATE TABLE capped (id integer PRIMARY KEY, v text);
                     CREATE SEQUENCE capped_seq MAXVALUE 10 OWNED BY capped.id;
                     ALTER TABLE capped ALTER COLUMN id SET DEFAULT nextval('capped_seq');"
                    .into(),
                timeout: Duration::from_secs(10),
                dry_run: false,
            },
            &sync,
        )
        .await
        .expect("migration");
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    psql(
        &mut source,
        "INSERT INTO down (v) VALUES ('a'), ('b'), ('c');
         DELETE FROM down WHERE id = 98;
         INSERT INTO capped (id, v) VALUES (5000, 'by hand');",
    )
    .await
    .unwrap();
    close(source).await;
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(MaskPlan::default()),
            &key,
        )
        .await
        .expect("the masked copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner,
            "select (select last_value from pg_sequences where sequencename = 'capped_seq')::text"
        )
        .await
        .unwrap(),
        "10",
        "the sequence stops at its MAXVALUE"
    );
    assert_eq!(
        psql(
            &mut owner,
            "INSERT INTO down (v) VALUES ('new') RETURNING id"
        )
        .await
        .unwrap(),
        "98",
        "the copy's next row continues below its lowest ID (99)"
    );
    close(owner).await;
}

/// Kimi review of D-3b on `main`, finding 5: a `schema_only` copy keeps no statistics of the
/// source. A `TEMPLATE` copy starts with the source's `pg_statistic` and
/// `pg_statistic_ext_data`, and `TRUNCATE` and `ANALYZE` of an empty table keep them; here also
/// for a column with a statistics target of 0, an extended statistics object, an index
/// expression, a column that a view reads and a materialized view. The views work afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schema_only_copy_keeps_no_statistics_of_the_source() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec!["email"],
        secret: vec!["token"],
    };
    engine
        .apply_migration(
            f.db(),
            &f.key,
            &MigrationRequest {
                up: "CREATE TABLE people (id integer PRIMARY KEY, email text, grp integer, token text);
                     CREATE STATISTICS people_grp_token (mcv) ON grp, token FROM people;
                     CREATE INDEX people_lower ON people (lower(email));
                     CREATE VIEW v AS SELECT id, email FROM people;
                     CREATE MATERIALIZED VIEW mv AS SELECT id, token FROM people;"
                    .into(),
                timeout: Duration::from_secs(10),
                dry_run: false,
            },
            &sync,
        )
        .await
        .expect("migration");
    const STATS: &str = "select coalesce((select string_agg(coalesce(most_common_vals::text, '') \
                           || coalesce(histogram_bounds::text, ''), ' ') \
                           from pg_stats where schemaname = 'public'), '') || ' ' || \
                         coalesce((select string_agg(coalesce(most_common_vals::text, ''), ' ') \
                           from pg_stats_ext where schemaname = 'public'), '')";
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    psql(
        &mut source,
        "INSERT INTO people SELECT g, 'user' || g || '@example.com', g % 10, \
           'tok_secret_' || (g % 10) FROM generate_series(1, 200) g; \
         REFRESH MATERIALIZED VIEW mv; \
         ANALYZE people; ANALYZE mv; \
         ALTER TABLE people ALTER COLUMN token SET STATISTICS 0; \
         ALTER INDEX people_lower ALTER COLUMN 1 SET STATISTICS 0",
    )
    .await
    .unwrap();
    let before = psql(&mut source, STATS).await.unwrap();
    close(source).await;
    assert!(
        before.contains("tok_secret_") && before.contains("@example.com"),
        "the source has statistics of its values: {before}"
    );
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::SchemaOnly(MaskPlan::default()),
            &key,
        )
        .await
        .expect("the schema_only copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    let after = psql(&mut owner, STATS).await.unwrap();
    assert!(
        !after.contains("tok_") && !after.contains("example.com"),
        "no statistic of the copy holds a value of the source: {after}"
    );
    assert_eq!(
        psql(
            &mut owner,
            "select (select count(*) from v)::text || '|' || \
                    (select count(*) from pg_stats where schemaname = 'public')::text || '|' || \
                    (select count(*) from pg_statistic_ext where stxname = 'people_grp_token')::text || '|' || \
                    (select count(*) from pg_indexes where indexname = 'people_lower')::text || '|' || \
                    (select attstattarget::text from pg_attribute \
                      where attrelid = 'people'::regclass and attname = 'token') || '|' || \
                    (select attstattarget::text from pg_attribute \
                      where attrelid = 'people_lower'::regclass and attnum = 1)",
        )
        .await
        .unwrap(),
        "0|0|1|1|0|0",
        "the schema is whole: the view, the statistics object, the index and the targets"
    );
    close(owner).await;
}

/// Backlog T-585: a copy without the values of a `secret` column keeps none of its defaults in the
/// catalog either: not the one of now, and not one that the source had when the column came to a table
/// with rows. Also with a view on the column, for partitions, and for a table that inherits. The
/// tables have the same columns afterwards. The source has the values (control).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_keeps_no_old_default_of_a_secret_column() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    let sync = ClassSync {
        personal: vec![],
        secret: vec!["token", "former"],
    };
    let migrate = async |up: &str| {
        let request = MigrationRequest {
            up: up.into(),
            timeout: Duration::from_secs(10),
            dry_run: false,
        };
        engine
            .apply_migration(f.db(), &f.key, &request, &sync)
            .await
            .expect("migration");
    };
    migrate(
        "CREATE TABLE plain (id integer PRIMARY KEY);
         CREATE TABLE parted (id integer NOT NULL) PARTITION BY RANGE (id);
         CREATE TABLE parted_1 PARTITION OF parted FOR VALUES FROM (0) TO (100) PARTITION BY RANGE (id);
         CREATE TABLE parted_1_1 PARTITION OF parted_1 FOR VALUES FROM (0) TO (50);
         CREATE TABLE parted_2 PARTITION OF parted FOR VALUES FROM (100) TO (200);
         CREATE TABLE base (id integer);
         CREATE TABLE child (extra integer) INHERITS (base);
         CREATE TABLE own (id integer) INHERITS (base);
         INSERT INTO plain VALUES (1); INSERT INTO parted VALUES (1), (100);
         INSERT INTO base VALUES (1); INSERT INTO child VALUES (1, 1); INSERT INTO own VALUES (1);",
    )
    .await;
    migrate(
        "ALTER TABLE plain ADD COLUMN token text DEFAULT 'tok_now', ADD COLUMN former text DEFAULT 'tok_former';
         ALTER TABLE parted ADD COLUMN token text DEFAULT 'tok_now', ADD COLUMN former text DEFAULT 'tok_former';
         ALTER TABLE base ADD COLUMN token text DEFAULT 'tok_now', ADD COLUMN former text DEFAULT 'tok_former';
         ALTER TABLE own ADD COLUMN more text;
         ALTER TABLE plain ALTER COLUMN former DROP DEFAULT;
         ALTER TABLE parted ALTER COLUMN former DROP DEFAULT;
         ALTER TABLE base ALTER COLUMN former DROP DEFAULT;
         ALTER TABLE parted_2 ALTER COLUMN token SET DEFAULT 'tok_partition';
         CREATE VIEW seen AS SELECT id, token, former FROM plain;
         CREATE VIEW seen_again AS SELECT token FROM seen;
         CREATE DOMAIN inner_key AS text DEFAULT 'tok_inner';
         CREATE DOMAIN outer_key AS inner_key DEFAULT 'tok_outer';
         CREATE DOMAIN other AS text DEFAULT 'normal';
         CREATE DOMAIN left_over AS text DEFAULT 'tok_left';
         CREATE TABLE typed (id integer, token outer_key, kind other);",
    )
    .await;
    const KEPT: &str = "select coalesce(string_agg(x, ' ' order by x), '') from ( \
         select attrelid::regclass || '.' || attname || '=' || attmissingval::text as x \
           from pg_attribute where attmissingval is not null \
         union all \
         select adrelid::regclass || ' default ' || pg_get_expr(adbin, adrelid) from pg_attrdef \
          where adrelid in (select oid from pg_class where relnamespace = 'public'::regnamespace) \
         union all \
         select typname || ' default ' || typdefault from pg_type \
          where typtype = 'd' and typdefault like '%tok%') o";
    const COLUMNS: &str = "select string_agg(table_name || '.' || column_name, ' ' \
         order by table_name, ordinal_position) from information_schema.columns \
         where table_schema = 'public'";
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    let before = psql(&mut source, KEPT).await.unwrap();
    for table in ["plain", "parted_1_1", "parted_2", "base", "child", "own"] {
        for value in ["token={tok_now}", "former={tok_former}"] {
            let want = format!("{table}.{value}");
            assert!(before.contains(&want), "the source has {want}: {before}");
        }
    }
    for domain in ["inner_key", "outer_key", "left_over"] {
        assert!(before.contains(&format!("{domain} default")), "{before}");
    }
    let columns = psql(&mut source, COLUMNS).await.unwrap();
    close(source).await;
    let tables = [
        "typed",
        "plain",
        "parted",
        "parted_1",
        "parted_1_1",
        "parted_2",
        "base",
        "child",
        "own",
    ];
    let plan = MaskPlan {
        columns: tables
            .iter()
            .flat_map(|t| ["token", "former"].map(|c| (*t, c)))
            .map(|(table, column)| {
                let column = ColumnRef {
                    schema: "public".into(),
                    table: table.into(),
                    column: column.into(),
                };
                (column, MaskAs::Null)
            })
            .collect(),
        planned_from: None,
    };
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::SchemaOnly(plan),
            &key,
        )
        .await
        .expect("the copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(psql(&mut owner, KEPT).await.unwrap(), "");
    assert_eq!(psql(&mut owner, COLUMNS).await.unwrap(), columns);
    psql(
        &mut owner,
        "INSERT INTO plain VALUES (1); INSERT INTO parted VALUES (1), (100); INSERT INTO own VALUES (1);
         INSERT INTO typed VALUES (1)",
    )
    .await
    .unwrap();
    assert_eq!(
        psql(
            &mut owner,
            "select coalesce(token::text, '-') || kind from typed"
        )
        .await
        .unwrap(),
        "-normal"
    );
    assert_eq!(
        psql(
            &mut owner,
            "select (select count(*) from seen where token is null)::text || '|' || \
                    (select count(*) from seen_again)::text || '|' || \
                    (select count(*) from parted where token is null and former is null)::text || '|' || \
                    (select count(*) from base where token is null)::text",
        )
        .await
        .unwrap(),
        "1|1|2|1"
    );
    close(owner).await;
}

/// Backlog T-585: the same for the `secret` columns of a masked copy, which keeps its rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_keeps_no_old_default_of_a_secret_column() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE plain (id integer PRIMARY KEY); INSERT INTO plain VALUES (1), (2)")
        .await
        .expect("migration");
    f.migrate("CREATE TABLE gone (id integer); INSERT INTO gone VALUES (1)")
        .await
        .expect("migration");
    f.migrate(
        "ALTER TABLE gone ADD COLUMN token text DEFAULT 'tok_gone'; ALTER TABLE gone DROP COLUMN token; \
         CREATE DOMAIN inner_key AS text DEFAULT 'tok_domain'; \
         CREATE DOMAIN left_over AS text DEFAULT 'tok_left'; \
         CREATE DOMAIN other AS text DEFAULT 'normal'; \
         ALTER TABLE plain ADD COLUMN typed inner_key; \
         ALTER TABLE plain ADD COLUMN token text DEFAULT 'tok_now', ADD COLUMN kind other; \
         CREATE VIEW seen AS SELECT id, token FROM plain;",
    )
    .await
    .expect("migration");
    let plan = MaskPlan {
        columns: ["token", "typed"]
            .map(|column| {
                let column = ColumnRef {
                    schema: "public".into(),
                    table: "plain".into(),
                    column: column.into(),
                };
                (column, MaskAs::Null)
            })
            .to_vec(),
        planned_from: None,
    };
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan),
            &key,
        )
        .await
        .expect("the copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner,
            "select ((select count(*) from pg_attribute where attmissingval::text like '%tok_%') \
                   + (select count(*) from pg_type where typdefault like '%tok_%'))::text \
                 || '|' || (select string_agg(id || coalesce(token, '-') || kind, ',' order by id) from plain)",
        )
        .await
        .unwrap(),
        "0|1-normal,2-normal"
    );
    close(owner).await;
}

/// Card DB-GATE: the same when the plan names the parent alone: the partitions and the tables that
/// inherit lose the value too, and only that of the masked column.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_keeps_no_old_default_below_a_secret_column() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate(
        "CREATE TABLE parted (id integer NOT NULL) PARTITION BY RANGE (id); \
         CREATE TABLE parted_1 PARTITION OF parted FOR VALUES FROM (0) TO (100) PARTITION BY RANGE (id); \
         CREATE TABLE parted_1_1 PARTITION OF parted_1 FOR VALUES FROM (0) TO (50); \
         CREATE TABLE base (id integer); CREATE TABLE late (id integer); \
         CREATE TABLE open (id integer); \
         INSERT INTO parted VALUES (1); INSERT INTO late VALUES (1); INSERT INTO open VALUES (1)",
    )
    .await
    .expect("migration");
    // `late` gets its value before it inherits, so its parent has none.
    f.migrate(
        "ALTER TABLE parted ADD COLUMN token text DEFAULT 'tok_now'; \
         ALTER TABLE base ADD COLUMN token text; \
         ALTER TABLE late ADD COLUMN token text DEFAULT 'tok_late'; \
         ALTER TABLE late INHERIT base; \
         ALTER TABLE open ADD COLUMN token text DEFAULT 'open_value'",
    )
    .await
    .expect("migration");
    let plan = MaskPlan {
        columns: ["parted", "base"]
            .map(|table| {
                let column = ColumnRef {
                    schema: "public".into(),
                    table: table.into(),
                    column: "token".into(),
                };
                (column, MaskAs::Null)
            })
            .to_vec(),
        planned_from: None,
    };
    const KEPT: &str = "select coalesce(string_agg(attrelid::regclass || '=' || attmissingval::text, \
         ' ' order by attrelid::regclass::text), '') from pg_attribute where attmissingval is not null";
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    assert_eq!(
        psql(&mut source, KEPT).await.unwrap(),
        "late={tok_late} open={open_value} parted_1_1={tok_now}"
    );
    close(source).await;
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan),
            &key,
        )
        .await
        .expect("the copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(psql(&mut owner, KEPT).await.unwrap(), "open={open_value}");
    assert_eq!(
        psql(
            &mut owner,
            "select (select count(*) from parted where token is null) || '|' || \
                    (select count(*) from base where token is null) || '|' || \
                    (select token from open)",
        )
        .await
        .unwrap(),
        "1|1|open_value"
    );
    close(owner).await;
}

/// Card DB-GATE: neither kind of copy keeps a default on a column of a view, also not on a view that
/// the copy does not make again. A full copy keeps it, and so does the source.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_keeps_no_default_of_a_view_column() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate(
        "CREATE TABLE plain (id integer, note text, token text); \
         CREATE VIEW alone AS SELECT 1 AS id, 'x'::text AS \"a Token\"; \
         CREATE VIEW seen AS SELECT id, note FROM plain; \
         CREATE VIEW masked AS SELECT id, token FROM plain; \
         ALTER VIEW alone ALTER COLUMN \"a Token\" SET DEFAULT 'tok_alone'; \
         ALTER VIEW seen ALTER COLUMN note SET DEFAULT 'tok_seen'; \
         ALTER VIEW masked ALTER COLUMN token SET DEFAULT 'tok_masked'; \
         ALTER TABLE plain ALTER COLUMN note SET DEFAULT 'normal'",
    )
    .await
    .expect("migration");
    let plan = MaskPlan {
        columns: vec![(
            ColumnRef {
                schema: "public".into(),
                table: "plain".into(),
                column: "token".into(),
            },
            MaskAs::Null,
        )],
        planned_from: None,
    };
    const KEPT: &str = "select string_agg(c.relname || '=' || pg_get_expr(d.adbin, d.adrelid), ' ' \
           order by c.relname) from pg_attrdef d join pg_class c on c.oid = d.adrelid \
          where c.relnamespace = 'public'::regnamespace";
    const ALL: &str = "alone='tok_alone'::text masked='tok_masked'::text plain='normal'::text \
                       seen='tok_seen'::text";
    const TABLES: &str = "plain='normal'::text";
    let (key, _) = conformance::test_key();
    for (data, want) in [
        (CopyData::Full, ALL),
        (CopyData::SchemaOnly(plan.clone()), TABLES),
        (CopyData::Masked(plan), TABLES),
    ] {
        let copy = engine
            .copy_database(
                f.db(),
                &f.key,
                &conformance::new_database(f.db().tenant_id),
                &data,
                &key,
            )
            .await
            .expect("the copy goes through");
        let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
        assert_eq!(psql(&mut owner, KEPT).await.unwrap(), want, "{data:?}");
        close(owner).await;
    }
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    assert_eq!(psql(&mut source, KEPT).await.unwrap(), ALL);
    close(source).await;
}

/// Backlog T-585: a table that cannot lose its old defaults refuses the copy, with its name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_that_cannot_lose_an_old_default_is_refused() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE plain (id integer); INSERT INTO plain VALUES (1)")
        .await
        .expect("migration");
    f.migrate(
        "ALTER TABLE plain ADD COLUMN token text DEFAULT 'tok_now'; CREATE TABLE holder (p plain)",
    )
    .await
    .expect("migration");
    let (key, _) = conformance::test_key();
    let answer = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::SchemaOnly(MaskPlan::default()),
            &key,
        )
        .await;
    match answer {
        Err(EngineError::Unsupported(m)) => assert!(m.contains("plain"), "{m}"),
        other => panic!("the copy kept an old default: {other:?}"),
    }
}

/// Kimi review of D-3b on `main`, finding 5: a masked copy whose plan has no column still makes
/// its materialized views again, so a stale fill (here a value the source's table no longer
/// has) is not copied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_copy_without_masked_columns_fills_its_materialized_views_again() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate(
        "CREATE TABLE t (id integer PRIMARY KEY, v text);
         CREATE MATERIALIZED VIEW mv AS SELECT v FROM t WITH NO DATA;",
    )
    .await
    .expect("migration");
    for sql in [
        "INSERT INTO t VALUES (1, 'tok_stale')",
        "REFRESH MATERIALIZED VIEW mv",
        "UPDATE t SET v = 'now' WHERE id = 1",
    ] {
        f.run(RoleKind::Owner, StatementMode::Write, sql, vec![])
            .await
            .expect(sql);
    }
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(MaskPlan {
                columns: vec![],
                planned_from: None,
            }),
            &key,
        )
        .await
        .expect("the masked copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(&mut owner, "select string_agg(v, ',') from mv")
            .await
            .unwrap(),
        "now",
        "the materialized view is filled again from the copy's tables"
    );
    close(owner).await;
}

/// Kimi review of D-3b on `main`, finding 3: a `masked` or `schema_only` copy of a database
/// with a foreign table, or with a foreign server only, is refused: a foreign table reads rows
/// outside the database that no class covers, and a server lets a migration of the copy make
/// one again. Only a superuser can make a foreign data wrapper, so the superuser makes one
/// without a handler (as `tenant_code::a_foreign_table_counts_as_tenant_code_and_stops_masked_writes` does).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_masked_or_schema_only_copy_of_foreign_data_is_refused() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE t (id integer PRIMARY KEY, v text);")
        .await
        .expect("migration");
    let db = f.db().engine_name.clone();
    let owner = role_name(&f.created, RoleKind::Owner);
    let Some(_) = superuser(
        &db,
        &format!(
            "CREATE FOREIGN DATA WRAPPER ruum_test_fdw;
             CREATE SERVER ruum_test_srv FOREIGN DATA WRAPPER ruum_test_fdw;
             CREATE FOREIGN TABLE public.remote (id integer) SERVER ruum_test_srv;
             ALTER FOREIGN TABLE public.remote OWNER TO {};",
            lens::ident(&owner)
        ),
    ) else {
        return;
    };
    let plan = || MaskPlan {
        columns: vec![(
            ColumnRef {
                schema: "public".into(),
                table: "t".into(),
                column: "v".into(),
            },
            MaskAs::Null,
        )],
        planned_from: None,
    };
    let refused = |what: &'static str| {
        let engine = &engine;
        let f = &f;
        async move {
            for data in [
                CopyData::SchemaOnly(MaskPlan::default()),
                CopyData::Masked(plan()),
            ] {
                let (key, _) = conformance::test_key();
                let err = engine
                    .copy_database(
                        f.db(),
                        &f.key,
                        &conformance::new_database(f.db().tenant_id),
                        &data,
                        &key,
                    )
                    .await
                    .expect_err("the copy is refused");
                assert!(
                    matches!(&err, EngineError::Unsupported(m) if m.contains(what)),
                    "{data:?}: {err:?}"
                );
            }
        }
    };
    refused("foreign table public.remote").await;
    superuser(&db, "DROP FOREIGN TABLE public.remote;");
    refused("foreign server ruum_test_srv").await;
    superuser(
        &db,
        "DROP SERVER ruum_test_srv; DROP FOREIGN DATA WRAPPER ruum_test_fdw;",
    );
    let (key, _) = conformance::test_key();
    engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan()),
            &key,
        )
        .await
        .expect("without foreign data the copy goes through");
}

/// Kimi re-check of the D-3b fixes, N3: a `schema_only` copy drops the defaults of the plan's
/// secret columns by name, so its plan must be of the columns the source has. A column added
/// after the plan was made (here a second secret one, with a default) refuses the copy with
/// `NotReady` (the platform tries again); with a plan of the columns as they are, it goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schema_only_copy_refuses_a_column_that_its_plan_does_not_know() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate("CREATE TABLE t (id integer PRIMARY KEY, token text DEFAULT 'tok_default');")
        .await
        .expect("migration");
    let token = ColumnRef {
        schema: "public".into(),
        table: "t".into(),
        column: "token".into(),
    };
    let then = pinned(&engine.catalog(f.db()).await.unwrap());
    f.migrate("ALTER TABLE t ADD COLUMN code text DEFAULT 'tok_code';")
        .await
        .expect("a new column");
    let (key, _) = conformance::test_key();
    let err = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::SchemaOnly(MaskPlan {
                columns: vec![(token.clone(), MaskAs::Null)],
                planned_from: Some(then),
            }),
            &key,
        )
        .await
        .expect_err("the copy is refused");
    assert!(matches!(err, EngineError::NotReady), "{err:?}");
    let code = ColumnRef {
        column: "code".into(),
        ..token.clone()
    };
    let now = pinned(&engine.catalog(f.db()).await.unwrap());
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::SchemaOnly(MaskPlan {
                columns: vec![(token, MaskAs::Null), (code, MaskAs::Null)],
                planned_from: Some(now),
            }),
            &key,
        )
        .await
        .expect("with the current columns the copy goes through");
    let mut owner = session(&engine, &copy.database, RoleKind::Owner).await;
    assert_eq!(
        psql(
            &mut owner,
            "select count(*) from pg_attrdef where adrelid = 't'::regclass"
        )
        .await
        .unwrap(),
        "0",
        "no secret default is left"
    );
    close(owner).await;
}

/// Inspect the logical dump plus stored data that pg_dump omits or encodes.
async fn masked_copy_contents(engine: &PostgresEngine, db: &DatabaseRef) -> Vec<(String, String)> {
    let bytes = engine
        .export(db, ExportFormat::Sql)
        .await
        .unwrap()
        .into_bytes()
        .await
        .unwrap();
    let mut contents = vec![(
        "dump".into(),
        std::str::from_utf8(&bytes).unwrap().to_owned(),
    )];
    let mut owner = session(engine, db, RoleKind::Owner).await;
    for table in engine.catalog(db).await.unwrap().tables {
        if table.kind == RelationKind::View {
            continue;
        }
        let relation = format!(
            "{}.{}",
            lens::ident(&table.schema),
            lens::ident(&table.name)
        );
        let sql = format!("select r::text from {relation} r");
        contents.push((relation, psql(&mut owner, &sql).await.unwrap()));
    }
    for (label, sql) in [
        (
            "statistics",
            "select s::text from pg_catalog.pg_stats s where schemaname = 'public'",
        ),
        (
            "extended statistics",
            "select s::text from pg_catalog.pg_stats_ext s where schemaname = 'public'",
        ),
        (
            "expression statistics",
            "select s::text from pg_catalog.pg_stats_ext_exprs s where schemaname = 'public'",
        ),
        (
            "comments",
            "select description from pg_catalog.pg_description",
        ),
        (
            "large objects",
            "select pg_catalog.encode(pg_catalog.lo_get(oid), 'escape') from pg_catalog.pg_largeobject_metadata",
        ),
    ] {
        contents.push((label.into(), psql(&mut owner, sql).await.unwrap()));
    }
    close(owner).await;
    contents
}

/// Backlog T-33: no place of a masked copy that its owner can read holds a value of a `personal` or
/// a `secret` column. The same search finds the planted values in every place of the source, so a
/// search that finds nothing at all fails.
///
/// It cannot search: the files of the cluster (dead rows and the WAL hold the source's values until
/// a vacuum and a recycle), its server log and `pg_stat_statements`, and the raw statistics tables,
/// which only a superuser reads (their views are searched). Text that the author wrote as code (a
/// check, a function body, the query of a view, the label of an enum) is copied as it is: a value
/// written there is not a value of a column, and the copy keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_masked_copy_contains_neither_source_marker() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    f.migrate(
        "CREATE TABLE people (id integer PRIMARY KEY, email text DEFAULT 'personal_57b3_0',
                              token text DEFAULT 'secret_a396_0');
         CREATE STATISTICS people_pair (mcv) ON email, token FROM people;
         CREATE STATISTICS people_expr ON (email || token) FROM people;",
    )
    .await
    .unwrap();
    let mut source = session(&engine, f.db(), RoleKind::Owner).await;
    psql(
        &mut source,
        "INSERT INTO people SELECT i, 'personal_57b3_' || (i % 3), 'secret_a396_' || (i % 3)
           FROM generate_series(1, 150) i;
         CREATE MATERIALIZED VIEW addresses AS SELECT email, token FROM people;
         COMMENT ON TABLE people IS 'personal_57b3_0 secret_a396_0';
         SELECT lo_from_bytea(0, convert_to('personal_57b3_0 secret_a396_0', 'UTF8'));
         ANALYZE people;",
    )
    .await
    .unwrap();
    close(source).await;
    let col = |column: &str| ColumnRef {
        schema: "public".into(),
        table: "people".into(),
        column: column.into(),
    };
    let plan = MaskPlan {
        columns: vec![
            (col("email"), MaskAs::Pseudonym),
            (col("token"), MaskAs::Null),
        ],
        planned_from: None,
    };
    let (key, _) = conformance::test_key();
    let copy = engine
        .copy_database(
            f.db(),
            &f.key,
            &conformance::new_database(f.db().tenant_id),
            &CopyData::Masked(plan),
            &key,
        )
        .await
        .unwrap();
    for (db, source) in [(f.db(), true), (&copy.database, false)] {
        for (surface, contents) in masked_copy_contents(&engine, db).await {
            for marker in ["personal_57b3_", "secret_a396_"] {
                assert_eq!(contents.contains(marker), source, "marker in {surface}");
            }
        }
    }
}

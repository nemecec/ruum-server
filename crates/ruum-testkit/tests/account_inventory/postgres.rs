use super::fixture::Person;
use ruum_core::TenantId;
use ruum_testkit::TenantFixture;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};

type Columns = BTreeMap<String, BTreeSet<String>>;
type Hit = (Option<TenantId>, String, String);

/// The class of each column.
type TableInventory = BTreeMap<String, String>;

type Inventory = BTreeMap<String, TableInventory>;

fn class_rank(class: &str) -> Option<u8> {
    match class {
        "direct" => Some(0),
        "id" => Some(1),
        "embedded" => Some(2),
        "none" => Some(3),
        _ => None,
    }
}

fn parse_inventory() -> Inventory {
    let json: Value =
        serde_json::from_str(include_str!("../../../../docs/account-inventory.json")).unwrap();
    assert!(
        json["status"]
            .as_str()
            .is_some_and(|s| matches!(s, "proposal" | "approved")),
        "docs/account-inventory.json must declare status as \"proposal\" or \"approved\""
    );
    assert!(
        json["note"].as_str().is_some_and(|s| !s.trim().is_empty()),
        "docs/account-inventory.json must carry a non-empty top-level note"
    );
    let tables = json["tables"]
        .as_object()
        .expect("docs/account-inventory.json must have a top-level \"tables\" object");
    let mut classified = Inventory::new();
    for (table, spec) in tables {
        let table_class = spec["class"]
            .as_str()
            .filter(|c| class_rank(c).is_some())
            .unwrap_or_else(|| panic!("unknown class for {table}"));
        assert!(
            spec["disposition"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            "missing disposition for {table}"
        );
        let mut cols = TableInventory::new();
        let mut best_rank = 3u8;
        for (class, names) in spec["columns"]
            .as_object()
            .unwrap_or_else(|| panic!("missing column classes for {table}"))
        {
            let rank =
                class_rank(class).unwrap_or_else(|| panic!("unknown class {class} in {table}"));
            let names = names
                .as_array()
                .unwrap_or_else(|| panic!("column list for {table}.{class} must be an array"));
            if !names.is_empty() && rank < best_rank {
                best_rank = rank;
            }
            for name in names {
                let name = name
                    .as_str()
                    .unwrap_or_else(|| panic!("non-string column name in {table}.{class}"));
                assert!(
                    cols.insert(name.to_owned(), class.clone()).is_none(),
                    "two classes for {table}.{name}"
                );
            }
        }
        let expected_class = match best_rank {
            0 => "direct",
            1 => "id",
            2 => "embedded",
            _ => "none",
        };
        assert_eq!(
            table_class, expected_class,
            "summary class for {table} must be {expected_class} based on its columns"
        );
        classified.insert(table.clone(), cols);
    }
    classified
}

fn inventory_columns() -> Columns {
    parse_inventory()
        .into_iter()
        .map(|(table, columns)| (table, columns.into_keys().collect()))
        .collect()
}

pub async fn check_schema(pool: &PgPool) {
    // LEFT JOIN includes a newly added table even if it has no columns.
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "select case when n.nspname = 'public' then c.relname::text
                     else n.nspname || '.' || c.relname end, a.attname::text
         from pg_class c join pg_namespace n on n.oid = c.relnamespace
         left join pg_attribute a on a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped
         where c.relkind in ('r','p','m') and n.nspname !~ '^pg_' and n.nspname <> 'information_schema'
           and (n.nspname, c.relname) <> ('public','_sqlx_migrations')
           and not exists (select from pg_depend d where d.classid = 'pg_class'::regclass
              and d.objid = c.oid and d.deptype = 'e')",
    )
    .fetch_all(pool)
    .await
    .expect("read migrated catalog");
    let mut real = Columns::new();
    for (table, column) in rows {
        real.entry(table).or_default().extend(column);
    }
    let diffs = differences(&real, &inventory_columns());
    assert!(diffs.is_empty(), "{}", format_drift(&diffs));
}

fn differences(real: &Columns, classified: &Columns) -> Vec<String> {
    let mut differences = Vec::new();
    for (from, to, label) in [
        (real, classified, "unclassified"),
        (classified, real, "absent from schema"),
    ] {
        for (table, columns) in from {
            match to.get(table) {
                None => {
                    let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
                    differences.push(format!(
                        "{label} table {table} (columns: {})",
                        columns.join(", ")
                    ));
                }
                Some(other) => differences.extend(
                    columns
                        .difference(other)
                        .map(|c| format!("{label} column {table}.{c}")),
                ),
            }
        }
    }
    differences
}

fn format_drift(differences: &[String]) -> String {
    format!(
        "Account inventory drift:\n{}\n\n\
         Update docs/account-inventory.json (see docs/STEP3.md, \"Classifying a schema change\").\n\
         - New table: add an entry under \"tables\" with \"class\", \"disposition\", and \"columns\" \
         grouping every column into one of: direct, id, embedded, none.\n\
         - Added or removed column: update that table's \"columns\" and summary \"class\".\n\
         - Removed table: delete its entry from \"tables\".\n\
         Then run: cargo test -p ruum-testkit --test account_inventory",
        differences.join("\n"),
    )
}

pub async fn read_tx(
    pool: &PgPool,
    tenant: TenantId,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("set transaction read only")
        .execute(&mut *tx)
        .await?;
    sqlx::query("select set_config('ruum.tenant_id', $1, true)")
        .bind(tenant.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn read_system_tx(
    pool: &PgPool,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("set transaction read only")
        .execute(&mut *tx)
        .await?;
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

fn contains(value: &Value, marker: &str) -> bool {
    match value {
        Value::String(s) => s.contains(marker),
        Value::Array(values) => values.iter().any(|v| contains(v, marker)),
        Value::Object(fields) => fields
            .iter()
            .any(|(k, v)| k.contains(marker) || contains(v, marker)),
        _ => false,
    }
}

pub async fn scan_hits(
    pool: &PgPool,
    tenants: &[TenantId],
    markers: &[&str],
) -> Result<BTreeSet<Hit>, sqlx::Error> {
    let inventory = parse_inventory();
    let mut hits = BTreeSet::new();
    let unique_tenants: BTreeSet<TenantId> = tenants.iter().copied().collect();
    for tenant in unique_tenants {
        let mut tx = read_tx(pool, tenant).await?;
        for (table, columns) in &inventory {
            let scope = if table == "tenants" {
                "id"
            } else if columns.contains_key("tenant_id") {
                "tenant_id"
            } else {
                continue;
            };
            let (schema, name) = table.split_once('.').unwrap_or(("public", table));
            let schema = schema.replace('"', "\"\"");
            let name = name.replace('"', "\"\"");
            let query =
                format!("select to_jsonb(t) from \"{schema}\".\"{name}\" t where {scope} = $1");
            let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
                .bind(tenant.0)
                .fetch_all(&mut *tx)
                .await?;
            for row in rows {
                for (col, value) in row.as_object().unwrap() {
                    for marker in markers.iter().copied().filter(|m| contains(value, m)) {
                        hits.insert((Some(tenant), format!("{table}.{col}"), marker.to_owned()));
                    }
                }
            }
        }
        tx.rollback().await?;
    }
    let global_tables: Vec<&String> = inventory
        .iter()
        .filter(|(table, columns)| {
            table.as_str() != "tenants" && !columns.contains_key("tenant_id")
        })
        .map(|(table, _)| table)
        .collect();
    if !global_tables.is_empty() {
        let mut tx = read_system_tx(pool).await?;
        for table in global_tables {
            let (schema, name) = table.split_once('.').unwrap_or(("public", table));
            let schema = schema.replace('"', "\"\"");
            let name = name.replace('"', "\"\"");
            let query = format!("select to_jsonb(t) from \"{schema}\".\"{name}\" t");
            let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
                .fetch_all(&mut *tx)
                .await?;
            for row in rows {
                for (col, value) in row.as_object().unwrap() {
                    for marker in markers.iter().copied().filter(|m| contains(value, m)) {
                        hits.insert((None, format!("{table}.{col}"), marker.to_owned()));
                    }
                }
            }
        }
        tx.rollback().await?;
    }
    Ok(hits)
}

pub fn require_hits(
    hits: &BTreeSet<Hit>,
    expected: &[(Option<TenantId>, &str, &str)],
) -> Result<(), String> {
    if hits.is_empty() {
        return Err("Postgres scanner found nothing at all".into());
    }
    let mut missing = Vec::new();
    for &(tenant, place, marker) in expected {
        if !hits.contains(&(tenant, place.to_owned(), marker.to_owned())) {
            match tenant {
                Some(id) => missing.push(format!(
                    "missing Postgres fixture marker at {place} in {id}"
                )),
                None => missing.push(format!("missing global Postgres fixture marker at {place}")),
            }
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing.join("\n"))
    }
}

pub async fn scan(pool: &PgPool, p: &Person, team: &TenantFixture, visited: &TenantFixture) {
    let user = p.user.to_string();
    let agent = p.agent.to_string();
    let pairwise = format!("pairwise:{}", p.reporter);
    let ids = [
        user.as_str(),
        agent.as_str(),
        &p.text,
        &p.email,
        &p.reporter,
        &p.original_subject,
        &pairwise,
    ];
    let hits = scan_hits(pool, &[team.id, p.home, visited.id], &ids)
        .await
        .expect("scan Postgres store");
    let expected = [
        (Some(p.home), "users.email", p.email.as_str()),
        (Some(p.home), "nodes.name", p.text.as_str()),
        (
            Some(p.home),
            "identities.subject",
            p.original_subject.as_str(),
        ),
        (Some(p.home), "identities.subject", p.text.as_str()),
        (Some(p.home), "identity_link_flows.user_id", user.as_str()),
        (Some(p.home), "removed_identities.user_id", user.as_str()),
        (Some(p.home), "mail_outbox.to_email", p.email.as_str()),
        (Some(p.home), "mail_outbox.payload", p.email.as_str()),
        (Some(team.id), "audit.data", p.text.as_str()),
        (Some(team.id), "audit.target_id", agent.as_str()),
        (Some(team.id), "app_usage_hours.actor_id", user.as_str()),
        (Some(team.id), "app_usage_events.actor_id", user.as_str()),
        (
            Some(team.id),
            "database_restore_points.label",
            p.text.as_str(),
        ),
        (Some(visited.id), "nodes.name", p.text.as_str()),
        (Some(team.id), "memberships.user_id", user.as_str()),
        (Some(team.id), "agents.owner_id", user.as_str()),
        (Some(team.id), "app_secrets.set_by", user.as_str()),
        (Some(team.id), "authz_outbox.updates", user.as_str()),
        (Some(visited.id), "issue_reports.context", p.text.as_str()),
        (Some(visited.id), "issue_reports.revealed", p.text.as_str()),
        (
            Some(visited.id),
            "telemetry_raw_holds.end_user",
            pairwise.as_str(),
        ),
        (
            Some(visited.id),
            "telemetry_end_user_day_keys.end_user",
            pairwise.as_str(),
        ),
        (Some(visited.id), "journal.data", p.text.as_str()),
        (
            Some(visited.id),
            "issue_reports.reporter",
            p.reporter.as_str(),
        ),
        (Some(visited.id), "app_events.on_behalf_of", user.as_str()),
        (None, "oauth_clients.client_name", p.text.as_str()),
    ];
    require_hits(&hits, &expected).unwrap_or_else(|e| panic!("{e}"));
    let wrong = hits_without_person_class(&hits, &parse_inventory());
    assert!(
        wrong.is_empty(),
        "docs/account-inventory.json says \"none\" for columns that hold a fixture marker: {wrong:?}"
    );
}

/// The places of `hits` whose class says that they hold no person.
fn hits_without_person_class(hits: &BTreeSet<Hit>, inventory: &Inventory) -> BTreeSet<String> {
    hits.iter()
        .filter(|(_, place, _)| {
            let (table, column) = place.rsplit_once('.').expect("table and column");
            inventory[table][column] == "none"
        })
        .map(|(_, place, _)| place.clone())
        .collect()
}

pub async fn scan_unplanted_must_fail(pool: &PgPool, tenants: &[TenantId]) {
    let absent = "fixture_unplanted_marker_zzzzzzzzzzzzzzzz";
    let hits = scan_hits(pool, tenants, &[absent])
        .await
        .expect("scan Postgres for absent marker");
    assert!(hits.is_empty(), "unexpected hit for unplanted marker");
    assert!(
        require_hits(&hits, &[(None, "oauth_clients.client_name", absent)]).is_err(),
        "scanner must fail when it finds nothing"
    );
}

#[test]
fn inventory_file_is_internally_consistent() {
    let inventory = parse_inventory();
    assert!(
        inventory.len() >= 100,
        "expected full platform schema in docs/account-inventory.json"
    );
}

#[test]
fn schema_drift_names_each_missing_and_stale_entry() {
    let live = Columns::from([
        ("new_table".into(), BTreeSet::from(["a".into(), "b".into()])),
        ("empty_table".into(), BTreeSet::new()),
        ("kept".into(), BTreeSet::from(["added".into()])),
    ]);
    let recorded = Columns::from([
        ("former_table".into(), BTreeSet::new()),
        ("kept".into(), BTreeSet::from(["removed".into()])),
    ]);
    let diffs = differences(&live, &recorded);
    assert_eq!(
        diffs,
        [
            "unclassified table empty_table (columns: )",
            "unclassified column kept.added",
            "unclassified table new_table (columns: a, b)",
            "absent from schema table former_table (columns: )",
            "absent from schema column kept.removed",
        ]
    );
    let message = format_drift(&diffs);
    assert!(message.contains("docs/account-inventory.json"));
    assert!(message.contains("docs/STEP3.md"));
    assert!(message.contains("direct, id, embedded, none"));
}

#[test]
fn a_single_nested_copy_is_visible() {
    let row = serde_json::json!({"entries": [{"details": {"note": "sample"}}]});
    assert!(contains(&row, "sample"));
    assert!(!contains(&row, "control"));
}

#[test]
fn a_marker_in_a_column_without_a_person_is_reported() {
    let inventory = Inventory::from([(
        "sample".into(),
        TableInventory::from([
            ("note".into(), "embedded".into()),
            ("size".into(), "none".into()),
        ]),
    )]);
    let hits = BTreeSet::from([
        (None, "sample.note".into(), "marker".into()),
        (None, "sample.size".into(), "marker".into()),
    ]);
    assert_eq!(
        hits_without_person_class(&hits, &inventory),
        BTreeSet::from(["sample.size".to_owned()])
    );
}

#[test]
fn empty_scan_is_rejected() {
    let err = require_hits(&BTreeSet::new(), &[]).unwrap_err();
    assert!(err.contains("found nothing"), "{err}");
}

#[tokio::test]
async fn postgres_scanner_fails_when_store_is_unreachable() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://ruum:ruum@127.0.0.1:1/unreachable")
        .unwrap();
    let result = scan_hits(&pool, &[TenantId::new()], &["fixture_unreachable"]).await;
    assert!(
        result.is_err(),
        "scanner must fail when Postgres cannot be reached"
    );
}

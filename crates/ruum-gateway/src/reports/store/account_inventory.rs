//! Exercise the gateway's own codecs. Looking up a code through the normal
//! handoff consumes it, so inspect the stored row with the test owner's connection.
use super::{Kind, MemoryReportStore, PgReportStore, ReportStore};
use crate::token::UserTokenSigner;
use crate::visit_store::{EntryKind, MemoryVisitStore, PgVisitStore, StoredEntry, VisitStore};
use ruum_core::TenantId;
use ruum_testkit::{Who, backend::Backend, fixtures};
use serde_json::{Value, json};
use std::time::Duration;

enum Reports {
    Memory(Box<MemoryReportStore>),
    Postgres(PgReportStore),
}

impl Reports {
    fn writer(&self) -> &dyn ReportStore {
        match self {
            Self::Memory(store) => store.as_ref(),
            Self::Postgres(store) => store,
        }
    }

    async fn inspect(&self, tenant: TenantId, kind: Kind, key: [u8; 32]) -> Result<String, String> {
        match self {
            Self::Memory(store) => match kind {
                Kind::Code => {
                    let rows = store.codes.lock().unwrap();
                    let row = rows
                        .entries
                        .get(&key)
                        .ok_or_else(|| "missing handoff code".to_owned())?;
                    assert_eq!(row.tenant, tenant);
                    Ok(row.value.clone())
                }
                Kind::Session => {
                    let rows = store.sessions.lock().unwrap();
                    let row = rows
                        .entries
                        .get(&key)
                        .ok_or_else(|| "missing report session".to_owned())?;
                    assert_eq!(row.tenant, tenant);
                    Ok(row.value.0.clone())
                }
            },
            Self::Postgres(store) => {
                let mut tx = store
                    .pool
                    .begin()
                    .await
                    .map_err(|e| format!("connect to report store: {e}"))?;
                sqlx::query("set transaction read only")
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| format!("set read only: {e}"))?;
                sqlx::query("select set_config('ruum.tenant_id', $1, true)")
                    .bind(tenant.to_string())
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| format!("set tenant context: {e}"))?;
                let sealed: Option<Vec<u8>> = sqlx::query_scalar(
                    "select payload from gateway_report_pending where tenant_id=$1 and kind=$2 and key=$3",
                )
                .bind(tenant)
                .bind(kind.name())
                .bind(&key[..])
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| format!("read stored report payload: {e}"))?;
                tx.rollback()
                    .await
                    .map_err(|e| format!("close read transaction: {e}"))?;
                let sealed = sealed.ok_or_else(|| "missing stored report payload".to_owned())?;
                store
                    .open(kind, &key, tenant, &sealed)
                    .ok_or_else(|| "decode stored report payload".to_owned())
            }
        }
    }
}

async fn markers(backend: Backend) {
    let (state, db) = backend.world().await;
    let world = fixtures::seed(&state).await;
    assert!(world.seeded);
    let tenant = world.b.id;
    let (reports, visits): (Reports, Box<dyn VisitStore>) = match &db {
        Some(db) => {
            let tokens = UserTokenSigner::generate("https://gateway.example.test");
            (
                Reports::Postgres(PgReportStore::new(db.pool().clone(), &tokens)),
                Box::new(PgVisitStore::new(db.pool().clone(), &tokens)),
            )
        }
        None => (
            Reports::Memory(Box::new(MemoryReportStore::new())),
            Box::new(MemoryVisitStore::new()),
        ),
    };

    let visit: [u8; 32] = rand::random();
    let mut expected = Vec::new();
    for team in [&world.a, &world.b] {
        let marker = fixtures::account_marker(team.user_id(Who::Member));
        let body = json!({"records": [{"note": marker}]}).to_string();
        let entry = StoredEntry {
            tenant,
            visit,
            kind: EntryKind::Record,
            payload: body.clone(),
        };
        assert_eq!(
            visits
                .put(&[entry], Duration::from_secs(600), 100, 10)
                .await
                .unwrap(),
            1
        );
        for kind in [Kind::Code, Kind::Session] {
            let key = rand::random();
            assert!(
                reports
                    .writer()
                    .put(
                        kind,
                        key,
                        tenant,
                        body.clone(),
                        Duration::from_secs(60),
                        100,
                        10
                    )
                    .await
                    .unwrap()
            );
            expected.push((kind, key, marker.clone()));
        }
    }
    let entries = visits
        .get(tenant, visit)
        .await
        .expect("read shared gateway visit");
    let notes: Vec<Value> = entries
        .into_iter()
        .map(|(kind, payload)| {
            assert_eq!(kind, EntryKind::Record);
            let value: Value = serde_json::from_str(&payload).unwrap();
            value
                .pointer("/records/0/note")
                .expect("decoded visit entry")
                .clone()
        })
        .collect();
    assert_eq!(notes.len(), 2);
    for (kind, key, marker) in expected {
        let payload = reports
            .inspect(tenant, kind, key)
            .await
            .expect("inspect stored gateway report");
        let value: Value = serde_json::from_str(&payload).expect("decoded report JSON");
        assert_eq!(value.pointer("/records/0/note"), Some(&json!(marker)));
        assert!(
            notes.contains(&json!(marker)),
            "missing marker in gateway visit"
        );
    }
    assert!(
        reports
            .inspect(tenant, Kind::Code, rand::random())
            .await
            .is_err(),
        "gateway report scanner must fail when key is absent"
    );
    assert!(
        visits
            .get(tenant, rand::random())
            .await
            .expect("read absent visit")
            .is_empty(),
        "unplanted gateway visit must have no entries"
    );
    drop(visits);
    drop(reports);
    drop(state);
    if let Some(db) = db {
        db.finish().await;
    }
    backend.finish().await;
}

#[tokio::test]
async fn memory_gateway_markers() {
    markers(Backend::memory()).await;
}

#[tokio::test]
async fn postgres_gateway_markers() {
    markers(Backend::postgres().await).await;
}

#[tokio::test]
async fn postgres_gateway_scanner_fails_when_store_is_unreachable() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://ruum:ruum@127.0.0.1:1/unreachable")
        .unwrap();
    let tokens = UserTokenSigner::generate("https://gateway.example.test");
    let reports = Reports::Postgres(PgReportStore::new(pool.clone(), &tokens));
    let visits = PgVisitStore::new(pool, &tokens);
    let tenant = TenantId::new();
    assert!(
        reports
            .inspect(tenant, Kind::Code, [1u8; 32])
            .await
            .is_err(),
        "report scanner must fail when Postgres cannot be reached"
    );
    assert!(
        visits.get(tenant, [1u8; 32]).await.is_err(),
        "visit scanner must fail when Postgres cannot be reached"
    );
}

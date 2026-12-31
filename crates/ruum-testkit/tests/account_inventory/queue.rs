use super::{fixture::Person, postgres::read_tx};
use ruum_core::apps::events::{
    AppEvents, EventLimits, EventSource, PlainEvent, Published, StoredEvent, WantedSubscription,
    memory::MemoryEventStore, postgres::PgEventStore,
};
use ruum_core::tenants::Plan;
use ruum_core::{NodeId, Services, TenantId, UserId};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::sync::Arc;
use uuid::Uuid;

enum Source {
    Postgres(PgPool),
    Memory(Arc<MemoryEventStore>),
}

pub struct Queue {
    codec: AppEvents,
    source: Source,
}

impl Queue {
    pub fn new(s: &Services, pool: Option<&PgPool>) -> Self {
        match pool {
            Some(pool) => Self {
                codec: AppEvents::new(
                    Arc::new(PgEventStore::new(pool.clone())),
                    s.tenant_keys.clone(),
                ),
                source: Source::Postgres(pool.clone()),
            },
            None => {
                let store = Arc::new(MemoryEventStore::default());
                Self {
                    codec: AppEvents::new(store.clone(), s.tenant_keys.clone()),
                    source: Source::Memory(store),
                }
            }
        }
    }

    pub async fn plant(&self, tenant: TenantId, app: NodeId, user: UserId, marker: &str) -> Uuid {
        let wanted = WantedSubscription {
            binding: "inventory".into(),
            topic: "inventory.check".into(),
            source: EventSource::App {
                app,
                api: "inventory".into(),
                scopes: vec!["inventory.read".into()],
            },
        };
        assert_eq!(
            self.codec
                .store
                .set_subscriptions(tenant, app, &[wanted])
                .await
                .unwrap(),
            1
        );
        let content =
            serde_json::to_vec(&json!({"entries": [{"details": {"note": marker}}]})).unwrap();
        let published = self
            .codec
            .publish(
                PlainEvent {
                    tenant,
                    app,
                    topic: "inventory.check",
                    scope: "inventory.read",
                    content: &content,
                    idempotency_key: None,
                    on_behalf_of: Some(user),
                    trace: None,
                },
                &EventLimits::of(Plan::Team),
            )
            .await
            .unwrap();
        match published {
            Published::Accepted {
                event,
                subscribers: 1,
                repeated: false,
            } => event,
            other => panic!("fixture queue refused delivery: {other:?}"),
        }
    }

    pub async fn inspect_event(
        &self,
        tenant: TenantId,
        event_id: Uuid,
    ) -> Result<(Option<UserId>, Value), String> {
        let event = match &self.source {
            Source::Memory(store) => store
                .queued_event(tenant, event_id)
                .ok_or_else(|| format!("missing queued memory event {event_id}"))?,
            Source::Postgres(pool) => {
                let mut tx = read_tx(pool, tenant)
                    .await
                    .map_err(|e| format!("connect to Postgres event queue: {e}"))?;
                let row = sqlx::query(
                    "select e.* from app_events e join app_event_deliveries d
                    on d.tenant_id = e.tenant_id and d.event_id = e.id
                    where e.tenant_id = $1 and e.id = $2 and d.state = 'waiting'",
                )
                .bind(tenant.0)
                .bind(event_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| format!("read queued Postgres event: {e}"))?;
                tx.rollback()
                    .await
                    .map_err(|e| format!("close event queue transaction: {e}"))?;
                let row = row.ok_or_else(|| format!("missing queued Postgres event {event_id}"))?;
                StoredEvent {
                    id: row.get("id"),
                    app: row.get("source_app_id"),
                    topic: row.get("topic"),
                    scope: row.get("scope"),
                    on_behalf_of: row.get("on_behalf_of"),
                    trace: row.get("trace"),
                    published_at: row.get("published_at"),
                    content: row.get("content"),
                }
            }
        };
        let opened = self
            .codec
            .inspect_content(tenant, &event)
            .await
            .map_err(|e| format!("decode stored queue content: {e}"))?;
        let body: Value =
            serde_json::from_slice(&opened).map_err(|e| format!("parse queued JSON: {e}"))?;
        Ok((event.on_behalf_of, body))
    }

    pub async fn scan(&self, tenant: TenantId, person: &Person) {
        let (on_behalf_of, body) = self
            .inspect_event(tenant, person.event)
            .await
            .expect("scan queued event");
        assert_eq!(on_behalf_of, Some(person.user));
        assert_eq!(
            body.pointer("/entries/0/details/note")
                .and_then(Value::as_str),
            Some(person.text.as_str()),
            "missing decoded queue marker"
        );
    }

    pub async fn assert_missing_event_fails(&self, tenant: TenantId) {
        assert!(
            self.inspect_event(tenant, Uuid::now_v7()).await.is_err(),
            "queue scanner must fail when no matching event exists"
        );
    }
}

#[tokio::test]
async fn queue_scanner_fails_when_store_is_unreachable_or_empty() {
    let services = Services::in_memory();
    let mem_queue = Queue::new(&services, None);
    mem_queue.assert_missing_event_fails(TenantId::new()).await;

    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://ruum:ruum@127.0.0.1:1/unreachable")
        .unwrap();
    let pg_queue = Queue::new(&services, Some(&pool));
    assert!(
        pg_queue
            .inspect_event(TenantId::new(), Uuid::now_v7())
            .await
            .is_err(),
        "queue scanner must fail when Postgres cannot be reached"
    );
}

//! The subscriptions of an app follow its live version (card R-6b2; design
//! `docs/design-proposals/2026-12-22-app-events.md`, sections 3.1 and 3.2).
//!
//! [`wanted_of`] is the rule: an entry of `events.subscribes` in the live manifest gives a
//! subscription while the live app has an active binding of that name, with the scopes of that
//! binding. An app in the trash has none.
//!
//! # Who keeps the rows
//!
//! - [`AppService::sync_event_subscriptions`] makes the rows what the rule says: at the end of each
//!   sync of the live bindings (a publish, a rollback, also the automatic one), when a person
//!   publishes the live version again, in the repair of a release that was cut off, and in the round
//!   of upkeep. The callers hold the live switch of the app.
//! - [`Subscriptions`] ends rows without the switch, where a binding ends: before the binding goes and
//!   once more after it. It only takes away, so it may run at any time.
//!
//! A sync may have read a binding that ends while it writes. So it reads again after each write, and
//! goes on until what it reads is what is there. When the binding ends after that read, the second step
//! of [`Subscriptions`] comes later than the write and ends the row.
//!
//! The switch of events ([`AppService::events_enabled`]) is not asked here: without it no version with
//! `events` is accepted, so there is nothing to keep.

use super::*;
use crate::apps::AppService;
use crate::apps::bindings::{BindingShape, Resolved, ResolvedKind, live_shapes, planned_by, token};
use crate::apps::store::{AppStore, BindingKind, BindingQuery, BindingRow};
use crate::error::{ApiError, ErrorCode};
use serde_json::{Value, json};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

/// The subscriptions of all apps that may match one topic.
const MAX_SUBSCRIBERS: usize = 20;
/// How often a sync writes before it gives up; the round of upkeep tries again.
const SYNC_ROUNDS: u32 = 5;
/// The active bindings that are read; a manifest has at most 30.
const BINDINGS_READ: u32 = 500;
/// The apps with subscriptions that one round of the repair visits for each tenant.
const APPS_PER_ROUND: u32 = 200;
/// Ruum's own topics, for a binding to a file or a folder.
pub(super) const NODE_TOPICS: [&str; 7] = [
    "node.created",
    "node.copied",
    "version.created",
    "node.renamed",
    "node.moved",
    "node.trashed",
    "node.restored",
];

/// An entry of `events.subscribes`.
struct Listens<'a> {
    binding: &'a str,
    topic: &'a str,
}

fn entries(manifest: &Value) -> Vec<Listens<'_>> {
    let list = manifest.pointer("/events/subscribes");
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Listens {
                binding: e.get("binding")?.as_str()?,
                topic: e.get("topic")?.as_str()?,
            })
        })
        .collect()
}

/// Whether a manifest has subscriptions.
pub(crate) fn subscribes(manifest: &Value) -> bool {
    !entries(manifest).is_empty()
}

fn held_of(row: &BindingRow) -> HeldBinding {
    let source = match (&row.kind, &row.api) {
        (BindingKind::Api, Some(api)) => EventSource::App {
            app: row.target_node_id,
            api: api.clone(),
            scopes: row.scopes.clone(),
        },
        _ => EventSource::Node(row.target_node_id),
    };
    HeldBinding {
        name: row.name.clone(),
        source,
    }
}

/// What a live app with this manifest and these active bindings receives. Of two bindings with one
/// name the newer counts: the older one is about to end.
fn wanted_of(manifest: &Value, rows: &[BindingRow]) -> Vec<WantedSubscription> {
    let shapes = live_shapes(manifest);
    let mut wanted: Vec<WantedSubscription> = Vec::new();
    for e in entries(manifest) {
        let row = rows
            .iter()
            .filter(|b| b.name == e.binding && planned_by(&shapes, b))
            .max_by_key(|b| b.id);
        let Some(row) = row else { continue };
        let sub = WantedSubscription {
            binding: e.binding.to_owned(),
            topic: e.topic.to_owned(),
            source: held_of(row).source,
        };
        if !wanted.iter().any(|w| w.key() == sub.key()) {
            wanted.push(sub);
        }
    }
    wanted
}

/// Whether both lists have the same subscriptions with the same scopes, in any order.
fn same(a: &[WantedSubscription], b: &[WantedSubscription]) -> bool {
    let scopes =
        |w: &WantedSubscription| -> HashSet<String> { w.source.scopes().iter().cloned().collect() };
    a.len() == b.len()
        && a.iter().all(|x| {
            b.iter()
                .any(|y| x.key() == y.key() && scopes(x) == scopes(y))
        })
}

/// The active bindings of the live version of an app.
async fn live_rows(store: &dyn AppStore, tenant: TenantId, app: NodeId) -> Result<Vec<BindingRow>> {
    let query = BindingQuery {
        app: Some(app),
        principal: Some(app.0),
        active_only: true,
        limit: BINDINGS_READ,
        ..Default::default()
    };
    store.list_bindings(tenant, &query).await
}

/// The active bindings of the live version of an app with their starts ([`resend::sendable_since`]).
pub(super) async fn binding_starts(
    store: &dyn AppStore,
    tenant: TenantId,
    app: NodeId,
) -> Result<Vec<resend::BindingStart>> {
    let rows = live_rows(store, tenant, app).await?;
    let start = |row: &BindingRow| resend::BindingStart {
        binding: held_of(row),
        at: row.created_at,
    };
    Ok(rows.iter().map(start).collect())
}

/// Ends subscriptions where bindings end (module docs).
pub(crate) struct Subscriptions<'a> {
    pub events: &'a dyn EventStore,
    pub store: &'a dyn AppStore,
}

impl Subscriptions<'_> {
    /// Ends every subscription of the live app that has no active binding outside `ending`, and takes
    /// away the scopes that only `ending` had.
    pub(crate) async fn end_without(
        &self,
        tenant: TenantId,
        app: NodeId,
        ending: &HashSet<Uuid>,
    ) -> Result<u32> {
        let mut held = Vec::new();
        for row in live_rows(self.store, tenant, app).await? {
            if !ending.contains(&row.id) {
                held.push(held_of(&row));
            }
        }
        self.events.keep_subscriptions(tenant, app, &held).await
    }

    /// [`Self::end_without`] for each live app in `rows`, which end.
    pub(crate) async fn end_with(&self, tenant: TenantId, rows: &[BindingRow]) -> Result<()> {
        let ending: HashSet<Uuid> = rows.iter().map(|b| b.id).collect();
        let live = rows.iter().filter(|b| b.principal_id == b.app_node_id.0);
        let apps: std::collections::BTreeSet<NodeId> = live.map(|b| b.app_node_id).collect();
        for app in apps {
            self.end_without(tenant, app, &ending).await?;
        }
        Ok(())
    }
}

fn invalid(i: usize, field: &str, code: &str, message: String) -> Error {
    let pointer = format!("/events/subscribes/{i}/{field}");
    Error::Api(
        ApiError::new(
            ErrorCode::ValidationFailed,
            format!("app.yaml is not valid: {message}"),
        )
        .with_hint(pointer.clone())
        .with_details(json!({ "stage": "bindings", "pointer": pointer, "code": code })),
    )
}

/// The topics of `api` that a binding with the scopes `requested` gets through `topic`.
fn covered<'a>(api: &'a Value, topic: &str, requested: &[String]) -> Vec<&'a str> {
    let topics = api.get("topics").and_then(Value::as_object);
    topics
        .into_iter()
        .flatten()
        .filter(|(name, t)| {
            let scope = t.get("scope").and_then(Value::as_str);
            matches(topic, name) && scope.is_some_and(|s| requested.iter().any(|r| r == s))
        })
        .map(|(name, _)| name.as_str())
        .collect()
}

impl AppService {
    /// What `app` should receive now, and what it receives.
    async fn subscription_sides(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<(Vec<WantedSubscription>, Vec<WantedSubscription>)> {
        let d = self.deps();
        let wanted = match self.live_manifest_of(tenant, app).await? {
            Some(m) if subscribes(&m) && !d.store.standing(tenant, app).await?.trashed => {
                wanted_of(&m, &live_rows(&*d.store, tenant, app).await?)
            }
            _ => Vec::new(),
        };
        let of = SubscriptionsOf::Receiver(app);
        let have = d.events.subscriptions(tenant, of).await?;
        Ok((wanted, have.into_iter().map(|(_, w)| w).collect()))
    }

    /// Whether the subscriptions of `app` are what its live version and its bindings say.
    pub(crate) async fn subscriptions_complete(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<bool> {
        let (wanted, have) = self.subscription_sides(tenant, app).await?;
        Ok(same(&wanted, &have))
    }

    /// Makes the subscriptions of `app` follow its live version (module docs). The caller holds the
    /// live switch. Whether anything changed.
    pub(crate) async fn sync_event_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<bool> {
        for round in 0..=SYNC_ROUNDS {
            let (wanted, have) = self.subscription_sides(tenant, app).await?;
            if same(&wanted, &have) {
                return Ok(round > 0);
            }
            if round < SYNC_ROUNDS {
                let events = &self.deps().events;
                events.set_subscriptions(tenant, app, &wanted).await?;
            }
        }
        Err(Error::Internal(
            "the subscriptions of an app changed during each try to write them".into(),
        ))
    }

    /// The repair of one app: only a difference takes the live switch.
    pub(crate) async fn repair_subscriptions_of(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<usize> {
        if self.subscriptions_complete(tenant, app).await? {
            return Ok(0);
        }
        let _switch = self.lock_live_switch(tenant, app).await?;
        let fixed = self.sync_event_subscriptions(tenant, app).await?;
        if fixed {
            tracing::warn!(target: "ruum::apps", %tenant, %app, "the repair fixed the event subscriptions of an app");
        }
        Ok(usize::from(fixed))
    }

    /// A part of the round of upkeep: the next apps of the tenant that have subscriptions. The apps
    /// that miss theirs come with their bindings ([`AppService::repair_bindings_round`]).
    pub(crate) async fn repair_subscribed_apps(&self, tenant: TenantId) -> Result<usize> {
        let after = cursors().get(&tenant).copied();
        let events = &self.deps().events;
        let apps = events
            .subscribed_apps(tenant, after, APPS_PER_ROUND)
            .await?;
        let mut fixed = 0;
        for app in &apps {
            // One app that fails does not keep the others from their repair.
            match self.repair_subscriptions_of(tenant, *app).await {
                Ok(n) => fixed += n,
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", %tenant, %app, error = %e,
                        "the repair of the event subscriptions of an app failed");
                }
            }
        }
        match apps.last().filter(|_| apps.len() as u32 >= APPS_PER_ROUND) {
            Some(last) => cursors().insert(tenant, *last),
            None => cursors().remove(&tenant),
        };
        Ok(fixed)
    }

    /// The check of a deploy and of a publish: each entry of `events.subscribes` names a binding of
    /// `resolved` and a topic that its binding asks the scope of. It reads the scopes that the
    /// manifest asks for: those of a preview are capped, often to none, and a preview receives
    /// nothing.
    pub(crate) async fn check_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        manifest: &Value,
        resolved: &[Resolved],
    ) -> Result<()> {
        let entries = entries(manifest);
        let shapes = live_shapes(manifest);
        // Of other apps, by publisher.
        let mut others: HashMap<NodeId, Vec<WantedSubscription>> = HashMap::new();
        // The topics that this app gets, one for each entry that gives it.
        let mut mine: Vec<(NodeId, &str, String)> = Vec::new();
        // Ruum's own events: of other apps, and of this one.
        let mut nodes: Option<usize> = None;
        for (i, e) in entries.iter().enumerate() {
            let twice = |o: &Listens<'_>| o.binding == e.binding && o.topic == e.topic;
            if entries[..i].iter().any(twice) {
                let text = "events.subscribes names a binding and a topic twice".into();
                return Err(invalid(i, "topic", "subscription_twice", text));
            }
            let Some(target) = resolved.iter().find(|r| r.name == e.binding) else {
                let text = format!("{} is not a binding of this app", e.binding);
                return Err(invalid(i, "binding", "binding_unknown", text));
            };
            match target.kind {
                ResolvedKind::Node => {
                    if !NODE_TOPICS.contains(&e.topic) {
                        let text = format!("{} is not an event of a file or a folder", e.topic);
                        return Err(invalid(i, "topic", "topic_unknown", text));
                    }
                    let n = match nodes {
                        Some(n) => n,
                        None => self.deps().events.node_subscriptions(tenant, app).await?,
                    } + 1;
                    if n > super::nodes::NODE_SUBSCRIPTIONS {
                        let text = format!(
                            "a space has at most {} subscriptions to events of files and folders",
                            super::nodes::NODE_SUBSCRIPTIONS
                        );
                        return Err(too_many(i, text, super::nodes::NODE_SUBSCRIPTIONS));
                    }
                    nodes = Some(n);
                }
                ResolvedKind::Database => {
                    let text = format!("the database {} has no events", e.binding);
                    return Err(invalid(i, "binding", "binding_without_events", text));
                }
                ResolvedKind::Api => {
                    let live = self.live_manifest_of(tenant, target.target).await?;
                    let name = target.api.as_deref().unwrap_or_default();
                    let api = live
                        .as_ref()
                        .and_then(|m| m.pointer(&format!("/apis/{}", token(name))))
                        .filter(|a| a.get("protocol").and_then(Value::as_str) == Some("events"));
                    let Some(api) = api else {
                        let text = format!("the API of the binding {} has no events", e.binding);
                        return Err(invalid(i, "binding", "binding_without_events", text));
                    };
                    let requested: Vec<String> = match shapes.get(e.binding) {
                        Some(BindingShape::Api { scopes, .. }) => scopes.iter().cloned().collect(),
                        _ => Vec::new(),
                    };
                    let topics = covered(api, e.topic, &requested);
                    if topics.is_empty() {
                        let text = format!(
                            "{} matches no topic that the scopes of the binding {} give",
                            e.topic, e.binding
                        );
                        return Err(invalid(i, "topic", "topic_not_covered", text));
                    }
                    if let Entry::Vacant(e) = others.entry(target.target) {
                        let of = SubscriptionsOf::Publisher(target.target);
                        let subs = self.deps().events.subscriptions(tenant, of).await?;
                        let subs = subs.into_iter().filter(|(a, _)| *a != app);
                        e.insert(subs.map(|(_, w)| w).collect());
                    }
                    for topic in topics {
                        mine.push((target.target, name, topic.to_owned()));
                        let own = mine
                            .iter()
                            .filter(|(t, a, n)| *t == target.target && *a == name && n == topic)
                            .count();
                        let theirs = others[&target.target]
                            .iter()
                            .filter(|w| w.source.api() == Some(name) && matches(&w.topic, topic))
                            .count();
                        if own + theirs > MAX_SUBSCRIBERS {
                            let text =
                                format!("a topic has at most {MAX_SUBSCRIBERS} subscriptions");
                            return Err(too_many(i, text, MAX_SUBSCRIBERS));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The refusal of the `i`th entry, which is one more than `max` subscriptions.
fn too_many(i: usize, text: String, max: usize) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, text)
            .with_hint("too_many_subscriptions")
            .with_details(json!({
                "pointer": format!("/events/subscribes/{i}/topic"),
                "max": max,
            })),
    )
}

/// Where the repair of each tenant goes on (this process).
fn cursors() -> std::sync::MutexGuard<'static, HashMap<TenantId, NodeId>> {
    static C: std::sync::OnceLock<std::sync::Mutex<HashMap<TenantId, NodeId>>> =
        std::sync::OnceLock::new();
    C.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

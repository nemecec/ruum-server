//! What a person sees of the events that an app receives, and sends again (card R-6d1; sections 3.8 and
//! 19 of the design): `listAppEventSubscriptions`, `listAppEventDeliveries`, `redeliverAppEvents`,
//! `replayAppEvents` and `discardAppEvents`.
//!
//! # Who
//!
//! - The lists need `edit` on the app that receives the events; agents may read them, share links not.
//! - Redeliver, replay and discard are for people only (`403 user_required`), with `manage` on that app:
//!   the app can do a real action again. Each writes one journal entry on the app, which the audit log
//!   shows too: the person, the subscription and a count.
//!
//! # No way around a check
//!
//! An action only makes deliveries **wait**. [`super::delivery`] asks the switch, the live version, who may
//! run, the binding, its scope and the relationship again before each request, and compares the time of
//! the **event** with the start of the present binding. That time never changes here.
//!
//! An event from before the present binding would only be dropped there, and its dead letter would be gone
//! without a word. So an action leaves it out first ([`sendable_since`]): the letter stays and is not
//! counted. The check of the delivery still decides, for a binding that changes after the action read it.
//!
//! # What can be sent again
//!
//! A dead letter of this subscription whose event is at most [`RESEND_AGE`] old, was published since
//! `active_since` and since the start of the present binding, and has a scope that the subscription still
//! has. With the 7 days that it may then wait,
//! an app sees an event ID again for less than the 30 days that `contracts/apps/README.md` names. All
//! other IDs (unknown, not dead, of another subscription or app, too old) get the same answer: nothing
//! changes, and they are not counted.
//!
//! # What the lists leave out
//!
//! The content, always. Deliveries that Ruum dropped (the app had no right to them). And every delivery of
//! Ruum's own events of a file or folder (`source: node`): a count of them says how often something
//! changed that the person perhaps does not see, and a part of them was never checked for the app
//! ([`super::nodes`]). Whether such a subscription is paused is shown only to who sees the bound folder.
//!
//! Redeliver, replay and discard of such a subscription answer with a count, so they also need `view` on its
//! file or folder, and they take only events for which the app was called.

use super::*;
use crate::apps::{AppService, refuse_share_link};
use crate::authz::{self, Role};
use crate::error::ApiError;
use crate::journal::{EventType, NewEntry};
use crate::paging::Cursor;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use time::UtcOffset;
use time::format_description::well_known::Rfc3339;

/// The dead letters that one call sends again or deletes, at most.
pub const MAX_LETTERS: usize = 1000;
/// The events that one replay sends, at most.
pub const MAX_REPLAY: usize = 10_000;
/// How old an event may be when its dead letter is sent again.
pub const RESEND_AGE: Duration = Duration::from_secs(21 * 24 * 3600);

// ------------------------------------------------------------------------------------ the store

/// A subscription, as [`EventStore::list_subscriptions`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionRow {
    pub id: Uuid,
    pub wanted: WantedSubscription,
    pub paused: bool,
    pub paused_until: Option<OffsetDateTime>,
    pub active_since: OffsetDateTime,
    pub ended_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    /// Deliveries that wait or run; 0 for Ruum's own events (the module docs).
    pub waiting: u32,
    pub oldest_waiting: Option<OffsetDateTime>,
    /// Dead letters by reason; none for Ruum's own events.
    pub dead: BTreeMap<String, u32>,
}

/// A delivery, as [`EventStore::list_deliveries`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRow {
    pub id: Uuid,
    pub event: Uuid,
    pub topic: String,
    pub state: DeliveryState,
    pub reason: Option<String>,
    pub attempts: u32,
    pub last_status: Option<u16>,
    pub replay: bool,
    pub published_at: OffsetDateTime,
    pub last_try: Option<OffsetDateTime>,
    /// When it may be tried next, for one that waits: `None` when its subscription ended.
    pub next_try: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
}

/// The states that a person sees (`AppEventDeliveryState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListedState {
    Waiting,
    Delivering,
    Delivered,
    Dead,
}

impl ListedState {
    pub(super) fn of(state: DeliveryState) -> Option<Self> {
        Some(match state {
            DeliveryState::Waiting => Self::Waiting,
            DeliveryState::Leased => Self::Delivering,
            DeliveryState::Delivered => Self::Delivered,
            DeliveryState::Dead => Self::Dead,
            DeliveryState::Dropped => return None,
        })
    }
}

/// Which dead letters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Letters {
    /// At most [`MAX_LETTERS`].
    Ids(Vec<Uuid>),
    /// The oldest [`MAX_LETTERS`].
    All,
}

impl Letters {
    pub(super) fn ids(&self) -> Option<&[Uuid]> {
        match self {
            Self::Ids(ids) => Some(ids),
            Self::All => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Redeliver(Letters),
    Replay {
        from: OffsetDateTime,
        to: OffsetDateTime,
        dry_run: bool,
    },
    Discard(Letters),
}

/// An active binding of the live app, and when its row started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingStart {
    pub binding: HeldBinding,
    pub at: OffsetDateTime,
}

/// The events of `wanted` that can be sent again were published at this time or later. A release that only
/// adds a scope makes a new binding row and keeps the subscription, so `active_since` is not enough.
///
/// Of two rows the newer counts, because the older one is about to end. Without a row nothing bounds it
/// here: the delivery finds no binding and ends as a dead letter again, which the person sees.
pub(super) fn sendable_since(
    active_since: OffsetDateTime,
    wanted: &WantedSubscription,
    starts: &[BindingStart],
) -> OffsetDateTime {
    let of = |s: &&BindingStart| {
        let (name, source) = (&s.binding.name, &s.binding.source);
        *name == wanted.binding
            && source.target() == wanted.source.target()
            && source.api() == wanted.source.api()
    };
    let bound = starts.iter().filter(of).map(|s| s.at).max();
    bound.map_or(active_since, |at| active_since.max(at))
}

/// The answer of [`EventStore::act`]. All but `Done` changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acted {
    Done {
        count: u32,
        /// `all` left others that the same call would take.
        more: bool,
    },
    /// The app has no such subscription.
    NoSubscription,
    /// The subscription ended, so nothing of it is sent.
    Ended,
    /// The tenant's window of new events is full: try again after this time.
    RateLimited(Duration),
    /// So many would wait for the subscription that it is over [`EventLimits::waiting`].
    BacklogFull,
    /// The tenant's storage has no room for the deliveries of a replay.
    StorageFull,
    /// A replay of more than [`MAX_REPLAY`] events.
    TooMany,
}

/// How many of `found` dead letters go back into a queue that has room for `free`. Those that the person
/// named go together or not at all; of `all` as many as fit.
pub(super) fn fits(letters: &Letters, found: usize, free: usize) -> Option<usize> {
    let n = found.min(MAX_LETTERS);
    match letters {
        Letters::Ids(_) => (n <= free).then_some(n),
        Letters::All => Some(n.min(free)).filter(|n| *n > 0),
    }
}

/// The journal entry of an action that changed `count` events.
pub(super) fn entry_of(
    app: NodeId,
    subscription: Uuid,
    action: &Action,
    count: u32,
) -> Result<NewEntry> {
    let mut data = serde_json::json!({ "subscription_id": subscription, "count": count });
    let event = match action {
        Action::Redeliver(_) => EventType::AppEventsRedelivered,
        Action::Discard(_) => EventType::AppEventsDiscarded,
        Action::Replay { from, to, .. } => {
            (data["from"], data["to"]) = (stamp(*from)?.into(), stamp(*to)?.into());
            EventType::AppEventsReplayed
        }
    };
    Ok(NewEntry {
        node_id: Some(app),
        revision: None,
        event,
        data,
    })
}

/// A time in UTC as RFC 3339 writes it. [`utc`] refused the times that it cannot write.
fn stamp(at: OffsetDateTime) -> Result<String> {
    at.format(&Rfc3339)
        .map_err(|e| Error::Internal(format!("a time of an event action: {e}")))
}

/// A time of a request in UTC. One that leaves the years 0 to 9999 there is refused: RFC 3339 cannot write
/// it, and the database driver panics on some of them.
fn utc(at: OffsetDateTime, pointer: &str) -> Result<OffsetDateTime> {
    at.checked_to_offset(UtcOffset::UTC)
        .filter(|at| (0..=9999).contains(&at.year()))
        .ok_or_else(|| invalid("the time must be in the years 0000 to 9999 in UTC", pointer))
}

/// The place of a subscription in its list: the active ones first, then by ID.
pub(super) fn place_cursor(ended: bool, id: Uuid) -> Cursor {
    let mut b = vec![u8::from(ended)];
    b.extend_from_slice(id.as_bytes());
    Cursor(URL_SAFE_NO_PAD.encode(b))
}

pub(super) fn parse_place(c: &Cursor) -> Result<(bool, Uuid)> {
    let place = || {
        let b = URL_SAFE_NO_PAD.decode(&c.0).ok()?;
        let (ended, id) = b.split_first()?;
        (*ended <= 1).then_some((*ended == 1, Uuid::from_slice(id).ok()?))
    };
    place().ok_or_else(crate::paging::bad_cursor)
}

/// A page of the rows after a cursor, of which the store read one more than `limit`.
pub(super) fn page_of<T>(mut items: Vec<T>, limit: u32, cursor: impl Fn(&T) -> Cursor) -> Page<T> {
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    let next_cursor = items.last().filter(|_| more).map(cursor);
    Page { items, next_cursor }
}

// -------------------------------------------------------------------------------- the contract

/// `AppEventSubscription`.
#[derive(Clone, Debug, Serialize)]
pub struct AppEventSubscription {
    pub id: Uuid,
    pub binding: String,
    pub topic: String,
    pub source: &'static str,
    pub target_node_id: NodeId,
    pub api: Option<String>,
    pub state: &'static str,
    #[serde(with = "time::serde::rfc3339")]
    pub active_since: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub paused_until: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub ended_at: Option<OffsetDateTime>,
    pub waiting: u32,
    pub dead: u32,
    pub dead_reasons: BTreeMap<String, u32>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub oldest_waiting_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl From<SubscriptionRow> for AppEventSubscription {
    fn from(r: SubscriptionRow) -> Self {
        let mut dead_reasons = BTreeMap::new();
        for (reason, n) in r.dead {
            *dead_reasons.entry(shown(reason)).or_default() += n;
        }
        let paused = r.paused && r.ended_at.is_none();
        Self {
            id: r.id,
            source: match r.wanted.source {
                EventSource::App { .. } => "app",
                EventSource::Node(_) => "node",
            },
            target_node_id: r.wanted.source.target(),
            api: r.wanted.source.api().map(str::to_owned),
            binding: r.wanted.binding,
            topic: r.wanted.topic,
            state: match (r.ended_at, paused) {
                (Some(_), _) => "ended",
                (None, true) => "paused",
                (None, false) => "active",
            },
            active_since: r.active_since,
            paused_until: r.paused_until.filter(|_| paused),
            ended_at: r.ended_at,
            waiting: r.waiting,
            dead: dead_reasons.values().sum(),
            dead_reasons,
            oldest_waiting_at: r.oldest_waiting,
            created_at: r.created_at,
        }
    }
}

/// `AppEventDelivery`.
#[derive(Clone, Debug, Serialize)]
pub struct AppEventDelivery {
    pub id: Uuid,
    pub event_id: Uuid,
    pub topic: String,
    pub state: ListedState,
    pub reason: Option<String>,
    pub attempts: u32,
    pub last_status: Option<u16>,
    pub replay: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub event_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_try_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub next_try_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub removed_at: Option<OffsetDateTime>,
}

impl AppEventDelivery {
    fn of(r: DeliveryRow) -> Option<Self> {
        let state = ListedState::of(r.state)?;
        let removed_at = r.finished_at.and_then(|at| match state {
            ListedState::Dead => Some(at + DEAD_KEPT),
            ListedState::Delivered => Some(at.max(r.published_at + EVENT_KEPT)),
            ListedState::Waiting | ListedState::Delivering => None,
        });
        Some(Self {
            id: r.id,
            event_id: r.event,
            topic: r.topic,
            state,
            reason: r.reason.map(shown),
            attempts: r.attempts,
            last_status: r.last_status,
            replay: r.replay,
            event_at: r.published_at,
            last_try_at: r.last_try,
            next_try_at: r.next_try,
            finished_at: r.finished_at,
            removed_at,
        })
    }
}

/// The word of the contract for a stored reason.
fn shown(reason: String) -> String {
    match reason.as_str() {
        "status" => "app_error".into(),
        _ => reason,
    }
}

/// `AppEventActionResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct AppEventActionResult {
    pub count: u32,
    pub more: bool,
}

/// `AppEventSelection`. An unknown field is refused: a misspelt one must not change what is sent again or
/// deleted.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppEventSelection {
    #[serde(default)]
    pub delivery_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub all: Option<bool>,
}

impl AppEventSelection {
    fn letters(self) -> Result<Letters> {
        match (self.delivery_ids, self.all) {
            (None, Some(true)) => Ok(Letters::All),
            (Some(ids), None) => {
                let different: HashSet<&Uuid> = ids.iter().collect();
                if ids.is_empty() || ids.len() > MAX_LETTERS || different.len() < ids.len() {
                    return Err(invalid("name 1 to 1000 different IDs", "/delivery_ids"));
                }
                Ok(Letters::Ids(ids))
            }
            (None, Some(false)) => Err(invalid("`all` can only be true", "/all")),
            _ => Err(invalid(
                "send exactly one of `delivery_ids` and `all`",
                "/delivery_ids",
            )),
        }
    }
}

/// `ReplayAppEventsRequest`, with unknown fields refused as in [`AppEventSelection`].
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayAppEvents {
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub to: OffsetDateTime,
    #[serde(default)]
    pub dry_run: bool,
}

fn invalid(message: &str, pointer: &str) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint(pointer)
            .with_details(serde_json::json!({ "pointer": pointer })),
    )
}

fn no_subscription() -> Error {
    Error::not_found("event subscription")
}

fn answer(acted: Acted) -> Result<AppEventActionResult> {
    let limited = |message: &str, hint: &str, wait: u64| {
        let e = ApiError::new(ErrorCode::RateLimited, message).with_hint(hint);
        Err(Error::Api(e.with_retry_after(wait)))
    };
    match acted {
        Acted::Done { count, more } => Ok(AppEventActionResult { count, more }),
        Acted::NoSubscription => Err(no_subscription()),
        Acted::Ended => Err(Error::Api(
            ApiError::new(ErrorCode::Conflict, "the subscription has ended").with_hint(
                "an event is sent only while the live version of the app subscribes to it",
            ),
        )),
        Acted::RateLimited(wait) => limited(
            "the space has too many app events at the moment",
            "event_rate",
            wait.as_secs().max(1),
        ),
        Acted::BacklogFull => limited(
            "too many events wait for this subscription",
            "event_backlog_full",
            60,
        ),
        Acted::StorageFull => limited(
            "the event storage of the space is full",
            "event_storage_full",
            60,
        ),
        Acted::TooMany => Err(invalid(
            "the range has more than 10,000 events; choose a shorter one",
            "/from",
        )),
    }
}

// --------------------------------------------------------------------------------- the service

impl AppService {
    /// The app, when the caller may read what it receives.
    async fn events_reader(&self, ctx: &Context, app: NodeId) -> Result<()> {
        refuse_share_link(ctx)?;
        self.app_node(ctx, app).await?;
        let d = self.deps();
        authz::require(&*d.authz, &*d.nodes, ctx, app, Role::Edit).await?;
        Ok(())
    }

    /// `listAppEventSubscriptions`.
    pub async fn list_app_event_subscriptions(
        &self,
        ctx: &Context,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<AppEventSubscription>> {
        self.events_reader(ctx, app).await?;
        let events = &self.deps().events;
        let mut p = events.list_subscriptions(ctx.tenant, app, page).await?;
        for row in &mut p.items {
            if let EventSource::Node(target) = row.wanted.source
                && row.paused
                && !self.sees(ctx, target).await?
            {
                (row.paused, row.paused_until) = (false, None);
            }
        }
        Ok(Page {
            items: p.items.into_iter().map(Into::into).collect(),
            next_cursor: p.next_cursor,
        })
    }

    /// Whether the caller sees the file or folder now.
    async fn sees(&self, ctx: &Context, node: NodeId) -> Result<bool> {
        let d = self.deps();
        match d.nodes.get(ctx, node).await {
            Ok(_) => Ok(true),
            Err(Error::Api(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `listAppEventDeliveries`.
    pub async fn list_app_event_deliveries(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        state: Option<ListedState>,
        page: PageRequest,
    ) -> Result<Page<AppEventDelivery>> {
        self.events_reader(ctx, app).await?;
        let events = &self.deps().events;
        let p = events
            .list_deliveries(ctx.tenant, app, subscription, state, page)
            .await?
            .ok_or_else(no_subscription)?;
        Ok(Page {
            items: p
                .items
                .into_iter()
                .filter_map(AppEventDelivery::of)
                .collect(),
            next_cursor: p.next_cursor,
        })
    }

    /// `redeliverAppEvents`.
    pub async fn redeliver_app_events(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        req: AppEventSelection,
    ) -> Result<AppEventActionResult> {
        self.act_on_events(ctx, app, subscription, || {
            Ok(Action::Redeliver(req.letters()?))
        })
        .await
    }

    /// `replayAppEvents`.
    pub async fn replay_app_events(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        req: ReplayAppEvents,
    ) -> Result<AppEventActionResult> {
        self.act_on_events(ctx, app, subscription, || {
            let (from, to) = (utc(req.from, "/from")?, utc(req.to, "/to")?);
            if from >= to {
                return Err(invalid("`from` must be before `to`", "/from"));
            }
            Ok(Action::Replay {
                from,
                to,
                dry_run: req.dry_run,
            })
        })
        .await
    }

    /// `discardAppEvents`.
    pub async fn discard_app_events(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        req: AppEventSelection,
    ) -> Result<AppEventActionResult> {
        self.act_on_events(ctx, app, subscription, || {
            Ok(Action::Discard(req.letters()?))
        })
        .await
    }

    /// Only a person with `manage` on the app that receives the events; the request is checked after it.
    async fn act_on_events(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        action: impl FnOnce() -> Result<Action>,
    ) -> Result<AppEventActionResult> {
        crate::actor::require_user_actor(ctx)?;
        let node = self.app_node(ctx, app).await?;
        let d = self.deps();
        authz::require(&*d.authz, &*d.nodes, ctx, app, Role::Manage).await?;
        let action = action()?;
        if node.trashed_at.is_some() && !matches!(action, Action::Discard(_)) {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the app is in the trash")
                    .with_hint("restore the app first (restoreNode)"),
            ));
        }
        let target = d.events.node_target(ctx.tenant, app, subscription).await?;
        if let Some(target) = target
            && !self.sees(ctx, target).await?
        {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "only people who see the bound file or folder can do this",
                )
                .with_hint("ask for access to the target of the binding"),
            ));
        }
        let limits = EventLimits::of(d.tenants.find(ctx.tenant).await?.plan);
        let starts = match action {
            Action::Discard(_) => Vec::new(),
            _ => subscriptions::binding_starts(&*d.store, ctx.tenant, app).await?,
        };
        let acted = d
            .events
            .act(ctx, app, subscription, &action, &starts, &limits);
        answer(acted.await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> std::result::Result<AppEventSelection, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn a_selection_is_exactly_one_of_ids_and_all() {
        let id = Uuid::now_v7();
        let one = format!("{{\"delivery_ids\": [\"{id}\"]}}");
        let letters = |json: &str| read(json).unwrap().letters();
        assert_eq!(letters(&one).unwrap(), Letters::Ids(vec![id]));
        assert_eq!(letters("{\"all\": true}").unwrap(), Letters::All);
        for bad in [
            "{}".to_owned(),
            "{\"all\": false}".into(),
            "{\"delivery_ids\": []}".into(),
            format!("{{\"delivery_ids\": [\"{id}\", \"{id}\"]}}"),
            format!("{{\"delivery_ids\": [\"{id}\"], \"all\": true}}"),
        ] {
            let Err(Error::Api(e)) = letters(&bad) else {
                panic!("{bad}");
            };
            assert_eq!(e.code, ErrorCode::ValidationFailed, "{bad}");
        }
        let many = |n| AppEventSelection {
            delivery_ids: Some((0..n).map(|_| Uuid::now_v7()).collect()),
            all: None,
        };
        assert!(many(MAX_LETTERS).letters().is_ok());
        assert!(many(MAX_LETTERS + 1).letters().is_err());
        // A misspelt field is refused, not ignored.
        assert!(read("{\"all\": true, \"delivery_id\": []}").is_err());
        let range = "\"from\": \"2026-12-21T00:00:00Z\", \"to\": \"2026-12-22T00:00:00Z\"";
        let replay = |more: &str| {
            serde_json::from_str::<ReplayAppEvents>(&format!("{{{range}{more}}}"))
                .map(|r| r.dry_run)
        };
        assert!(!replay("").unwrap());
        assert!(replay(", \"dry_run\": true").unwrap());
        assert!(replay(", \"dryRun\": true").is_err());
    }

    /// Times at both ends of the calendar, whose UTC time does not fit or cannot be written.
    #[test]
    fn a_time_that_leaves_the_calendar_in_utc_is_refused() {
        let read = |s: &str| utc(OffsetDateTime::parse(s, &Rfc3339).unwrap(), "/to");
        for bad in ["9999-12-31T23:59:59-01:00", "0000-01-01T00:00:00+01:00"] {
            let Err(Error::Api(e)) = read(bad) else {
                panic!("{bad}");
            };
            assert_eq!(e.code, ErrorCode::ValidationFailed, "{bad}");
            assert_eq!(e.hint.as_deref(), Some("/to"), "{bad}");
        }
        for (good, written) in [
            ("9999-12-31T23:59:59Z", "9999-12-31T23:59:59Z"),
            ("0000-01-01T00:00:00Z", "0000-01-01T00:00:00Z"),
            ("2026-01-01T00:00:00+02:00", "2025-12-31T22:00:00Z"),
        ] {
            assert_eq!(stamp(read(good).unwrap()).unwrap(), written);
        }
    }

    #[test]
    fn the_newest_row_of_the_same_binding_bounds_what_is_sent_again() {
        let at = |s| OffsetDateTime::UNIX_EPOCH + Duration::from_secs(s);
        let (shop, other) = (NodeId::new(), NodeId::new());
        let source = |app, api: &str| EventSource::App {
            app,
            api: api.into(),
            scopes: vec!["orders.read".into()],
        };
        let wanted = WantedSubscription {
            binding: "shop".into(),
            topic: "orders.*".into(),
            source: source(shop, "orders"),
        };
        let start = |name: &str, source, s| BindingStart {
            binding: HeldBinding {
                name: name.into(),
                source,
            },
            at: at(s),
        };
        let since = |starts: &[BindingStart]| sendable_since(at(10), &wanted, starts);
        assert_eq!(since(&[]), at(10));
        let strange = [
            start("more", source(shop, "orders"), 50),
            start("shop", source(other, "orders"), 50),
            start("shop", source(shop, "bills"), 50),
            start("shop", EventSource::Node(shop), 50),
        ];
        assert_eq!(since(&strange), at(10));
        let row = |s| start("shop", source(shop, "orders"), s);
        assert_eq!(since(&[row(5)]), at(10));
        assert_eq!(since(&[row(20), row(30), row(5)]), at(30));
    }

    #[test]
    fn a_place_in_the_list_is_read_back() {
        let id = Uuid::now_v7();
        for ended in [false, true] {
            assert_eq!(parse_place(&place_cursor(ended, id)).unwrap(), (ended, id));
        }
        for bad in ["", "AA", "!", "AgAAAAAAAAAAAAAAAAAAAAA"] {
            assert!(parse_place(&Cursor(bad.into())).is_err(), "{bad}");
        }
    }

    /// The bound that `contracts/apps/README.md` names: an app keeps the IDs for 30 days.
    #[test]
    fn no_id_comes_again_after_the_days_that_the_contract_names() {
        let longest = RESEND_AGE + EVENT_KEPT;
        assert!(longest < Duration::from_secs(30 * 24 * 3600));
        // A delivery that waited and then lay as a dead letter can still be sent again once.
        assert_eq!(RESEND_AGE, EVENT_KEPT + DEAD_KEPT);
    }
}

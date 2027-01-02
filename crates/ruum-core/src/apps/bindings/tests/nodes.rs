//! Card R-6e: Ruum's own events of a bound folder ([`crate::apps::events::nodes`]) with real bindings, from
//! the change to the body that the app gets. The rules of the store are in `apps/events/conformance/nodes.rs`,
//! the request to the app in the tests of `ruum-runtime-api`.

use super::deliveries::{BAD, Deliveries, HALF_DAY, HOLD, OK, body, deliveries, no, not, valid};
use super::resend::{postgres_world, system};
use super::subscriptions::receiver;
use super::*;
use crate::apps::events::delivery::EventDelivery;
use crate::apps::events::delivery::wire::{
    AddressAnswer, AddressQuery, DeliveryDone, DeliveryEnd, DeliveryRef, EventRequest, NotCalled,
    StartAnswer,
};
use crate::apps::events::nodes::{self, NODE_SUBSCRIPTIONS};
use crate::apps::events::resend::{AppEventSelection, ReplayAppEvents};
use crate::apps::events::{EventSource, EventStore as _, WantedSubscription};
use crate::blobs::{NewUpload, UploadTarget, chunk, chunking_for};
use crate::ids::VersionId;
use crate::nodes::{CopyRequest, MoveRequest, RestoreRequest};
use crate::paging::PageRequest;
use std::collections::{BTreeMap, HashSet};

const ALL: [&str; 7] = [
    "node.created",
    "node.copied",
    "version.created",
    "node.renamed",
    "node.moved",
    "node.trashed",
    "node.restored",
];

fn to_folder(folder: NodeId) -> String {
    format!("  files: {{ node: \"node:{folder}\", role: view }}\n")
}

/// The `app.yaml` of an app that gets `topics` of `folder`.
fn listener(folder: NodeId, topics: &[&str]) -> String {
    let subs: Vec<_> = topics.iter().map(|t| ("files", *t, "/hook")).collect();
    receiver(&to_folder(folder), &subs)
}

async fn move_to(s: &Services, c: &Context, id: NodeId, parent_id: NodeId) {
    let req = MoveRequest {
        parent_id,
        name: None,
        on_conflict: OnConflict::Fail,
        if_revision: None,
    };
    s.nodes.move_node(c, id, req).await.unwrap();
}

async fn rename(s: &Services, c: &Context, id: NodeId, name: &str) {
    let renamed = s.nodes.rename(c, id, name.into(), OnConflict::Fail, None);
    renamed.await.unwrap();
}

/// A file with `data`, or a new version of one.
async fn upload(
    s: &Services,
    c: &Context,
    target: UploadTarget,
    data: &str,
) -> (NodeId, VersionId) {
    let data = data.as_bytes();
    let params = chunking_for(data.len() as u64, Some("text/plain"));
    let req = NewUpload {
        target,
        content_type: Some("text/plain".into()),
        chunking: params.id.to_string(),
        size: data.len() as u64,
        content_hash: crate::blobs::Hash::of(data),
        chunks: chunk(data, params),
    };
    let up = s.transfers.create_upload(c, req.clone()).await.unwrap();
    let mut from = 0;
    for part in &req.chunks {
        let to = from + part.size as usize;
        if up.missing.contains(&part.hash) {
            let bytes = bytes::Bytes::copy_from_slice(&data[from..to]);
            let put = s.transfers.put_chunk(c, up.id, part.hash, bytes);
            put.await.unwrap();
        }
        from = to;
    }
    let (node, version) = s.transfers.complete_upload(c, up.id).await.unwrap().value;
    (node.id, version.id)
}

fn new_file(parent_id: NodeId, name: &str) -> UploadTarget {
    UploadTarget::NewFile {
        parent_id,
        name: name.into(),
        on_conflict: OnConflict::Fail,
    }
}

impl Deliveries {
    async fn listens_to(&self, folder: NodeId, topics: &[&str]) -> Uuid {
        self.e.live(self.e.app, &listener(folder, topics)).await
    }

    async fn read(&self) {
        nodes::read_tenant(&self.e.w.s, self.e.w.team.id)
            .await
            .unwrap();
    }

    /// The reader goes on and every due delivery is made. What the app got by topic, and why it got the
    /// others not.
    async fn all(&self) -> (BTreeMap<String, Vec<Value>>, Vec<NotCalled>) {
        self.read().await;
        let (mut got, mut refused) = (BTreeMap::<String, Vec<Value>>::new(), Vec::new());
        loop {
            let claimed = self.svc.claim(32).await.unwrap();
            if claimed.is_empty() {
                return (got, refused);
            }
            for r in claimed {
                match self.svc.start(&r).await.unwrap() {
                    StartAnswer::Ready(request) => {
                        let b = body(&request);
                        valid("event.schema.json", &b);
                        let to = self.there(&r, &request).await;
                        assert!(to == AddressAnswer::Ready { upstream_url: None });
                        self.end(&r, OK).await;
                        let topic = b["topic"].as_str().unwrap().to_owned();
                        got.entry(topic).or_default().push(b);
                    }
                    StartAnswer::No { reason } => {
                        self.end(&r, not(reason)).await;
                        refused.push(reason);
                    }
                    StartAnswer::Wait { reason } => panic!("{reason:?}"),
                }
            }
        }
    }

    /// Everything that comes is refused as `not_visible`.
    async fn nothing(&self, why: &str) {
        let (got, refused) = self.all().await;
        assert!(got.is_empty(), "{why}: {got:?}");
        assert!(
            refused.iter().all(|r| *r == NotCalled::NotVisible),
            "{why}: {refused:?}"
        );
    }

    async fn there(&self, r: &DeliveryRef, request: &EventRequest) -> AddressAnswer {
        let q = AddressQuery {
            delivery: *r,
            deployment_id: request.deployment_id,
            seen: request.seen,
        };
        self.svc.address(&q).await.unwrap()
    }

    /// The only one of a topic.
    async fn one(&self, topic: &str) -> Value {
        let (mut got, refused) = self.all().await;
        assert!(refused.is_empty(), "{topic}: {refused:?}");
        let mut of = got.remove(topic).unwrap_or_default();
        assert!(got.is_empty() && of.len() == 1, "{topic}: {of:?} {got:?}");
        of.remove(0)
    }

    async fn known(&self, id: Uuid) -> String {
        let keys = &self.e.w.s.tenant_keys;
        let key = keys.tenant_key(self.e.w.team.id).await.unwrap();
        crate::identity::app_sign_in::pairwise(key.as_bytes(), self.e.app, id)
    }

    /// What `app` itself changes: a new folder in `parent`, as the journal says it.
    fn change_by(&self, app: NodeId, parent: NodeId, node: NodeId) {
        let entry = crate::journal::NewEntry {
            node_id: Some(node),
            revision: Some(1),
            event: EventType::NodeCreated,
            data: json!({ "parent_id": parent, "name": "x", "kind": "folder" }),
        };
        let by = app_ctx(self.e.w.team.id, app);
        self.e.w.journal.append(&by, entry).unwrap();
    }
}

/// The path of a file through the bound folder, each change as one event with the state at its delivery.
#[tokio::test]
async fn each_change_of_a_bound_folder_comes_with_the_state_of_the_file() {
    let d = deliveries().await;
    let (w, app) = (&d.e.w, d.e.app);
    let (s, m) = (&w.s, w.m());
    d.listens_to(w.docs, &ALL).await;
    assert!(d.all().await.0.is_empty(), "nothing of before");

    // A file: the node and its version, each one event.
    let (file, v1) = upload(s, &m, new_file(w.docs, "a.txt"), "one").await;
    let (mut got, _) = d.all().await;
    let created = got.remove("node.created").unwrap().remove(0);
    let version = got.remove("version.created").unwrap().remove(0);
    assert!(got.is_empty());
    let state = json!({ "node_id": file, "kind": "file", "name": "a.txt", "parent_id": w.docs });
    assert_eq!(created["data"], state);
    let mut with_version = state.clone();
    with_version["version_id"] = json!(v1);
    assert_eq!(version["data"], with_version);
    let person = d.known(w.member.0).await;
    for b in [&created, &version] {
        assert_eq!(b["source"], "ruum");
        assert_eq!(b["binding"], "files");
        assert_eq!(
            (&b["actor"], &b["on_behalf_of"]),
            (&json!(person), &Value::Null)
        );
        assert!(!b.to_string().contains(&w.member.to_string()));
        assert!(b["revision"].as_i64().unwrap() >= 1);
    }
    assert_ne!(created["id"], version["id"]);

    rename(s, &m, file, "b.txt").await;
    assert_eq!(d.one("node.renamed").await["data"]["name"], "b.txt");

    // Inside the folder: the new parent. Out of it: nothing of where it is now, also after a rename there.
    let sub = folder(s, &m, w.docs, "Sub").await;
    assert_eq!(d.one("node.created").await["data"]["kind"], "folder");
    move_to(s, &m, file, sub).await;
    assert_eq!(d.one("node.moved").await["data"]["parent_id"], json!(sub));
    move_to(s, &m, file, w.private).await;
    rename(s, &m, file, "secret.txt").await;
    let gone = json!({ "node_id": file, "gone": true });
    let b = d.one("node.moved").await;
    assert_eq!(b["data"], gone);
    let text = b.to_string();
    assert!(!text.contains("secret") && !text.contains(&w.private.to_string()));
    // Back in: a move, not a new file.
    move_to(s, &m, file, w.docs).await;
    assert_eq!(d.one("node.moved").await["data"]["name"], "secret.txt");

    let req = CopyRequest {
        parent_id: w.docs,
        name: Some("copy.txt".into()),
        on_conflict: OnConflict::Fail,
    };
    let copy = s.nodes.copy(&m, file, req).await.unwrap().value.id;
    let (got, refused) = d.all().await;
    assert!(refused.is_empty());
    let copied = &got["node.copied"][0]["data"];
    assert_eq!(
        (&copied["node_id"], &copied["name"]),
        (&json!(copy), &json!("copy.txt"))
    );

    s.nodes.trash(&m, file, None).await.unwrap();
    assert_eq!(d.one("node.trashed").await["data"], gone);
    let req = RestoreRequest::default();
    s.nodes.restore(&m, file, req).await.unwrap();
    assert_eq!(
        d.one("node.restored").await["data"]["parent_id"],
        json!(w.docs)
    );

    // The bound folder itself: its parent is no matter of the app.
    rename(s, &m, w.docs, "Papers").await;
    let b = d.one("node.renamed").await;
    assert_eq!(
        b["data"],
        json!({ "node_id": w.docs, "kind": "folder", "name": "Papers" })
    );

    // Every ID once, and the logs of the app say what it got.
    let log = d.records(app).await;
    assert!(
        log.iter().all(|(_, l)| l.ends_with("delivered 204")),
        "{log:?}"
    );
}

/// The token is that of Ruum itself, and gives no right.
#[tokio::test]
async fn the_token_of_ruums_own_event_names_the_platform() {
    let d = deliveries().await;
    let w = &d.e.w;
    d.listens_to(w.docs, &["node.created"]).await;
    folder(&w.s, &w.m(), w.docs, "New").await;
    d.read().await;
    let r = d.due().await;
    let request = d.ready(&r).await;
    let payload = request
        .user_token
        .expose()
        .split('.')
        .nth(1)
        .unwrap()
        .to_owned();
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let c: Value = serde_json::from_slice(&engine.decode(payload).unwrap()).unwrap();
    valid("user-token.schema.json", &c);
    let b = body(&request);
    for (claim, want) in [
        ("sub", json!("platform:ruum")),
        ("actor", json!("event")),
        ("aud", json!(format!("app:{}", d.e.app))),
        ("roles", json!([])),
        ("node_roles", json!({})),
        ("on_behalf_of", Value::Null),
    ] {
        assert_eq!(c[claim], want, "{claim}");
    }
    assert_eq!(
        (&c["event"]["id"], &c["event"]["topic"]),
        (&b["id"], &b["topic"])
    );
    d.end(&r, OK).await;
}

/// The right is asked at the delivery: what the app cannot see then, it does not hear of.
#[tokio::test]
async fn the_app_hears_only_of_what_it_sees_at_the_delivery() {
    let d = deliveries().await;
    let w = &d.e.w;
    let (s, m) = (&w.s, w.m());
    let topics = [
        "node.created",
        "node.copied",
        "version.created",
        "node.renamed",
        "node.restored",
    ];
    d.listens_to(w.docs, &topics).await;

    // Outside, also when it comes in later: then only its move is a change of the folder.
    let other = folder(s, &m, w.private, "Other").await;
    rename(s, &m, other, "Another").await;
    upload(s, &m, new_file(w.private, "x.txt"), "x").await;
    d.read().await;
    assert!(
        d.svc.claim(32).await.unwrap().is_empty(),
        "no delivery at all"
    );
    move_to(s, &m, other, w.docs).await;
    d.nothing("came in").await;

    // Out of the folder, and into the trash, before the delivery.
    let (out, _) = upload(s, &m, new_file(w.docs, "out.txt"), "x").await;
    d.read().await;
    move_to(s, &m, out, w.private).await;
    d.nothing("moved out").await;
    let trashed = folder(s, &m, w.docs, "Trashed").await;
    d.read().await;
    s.nodes.trash(&m, trashed, None).await.unwrap();
    d.nothing("in the trash").await;
    // With the folder around it.
    let around = folder(s, &m, w.docs, "Around").await;
    folder(s, &m, around, "Within").await;
    d.read().await;
    move_to(s, &m, around, w.private).await;
    d.nothing("its folder moved out").await;

    // No relationship: it waits, and comes when it is there again.
    folder(s, &m, w.docs, "Late").await;
    let row = d.e.binding_rows().await.remove(0);
    let tuples = crate::apps::bindings::binding_tuples(&row);
    let gone = tuples.iter().cloned().map(RelationshipUpdate::Delete);
    s.authz.write(gone.collect()).await.unwrap();
    let (got, refused) = d.all().await;
    assert!(got.is_empty());
    assert_eq!(refused, [NotCalled::NotAllowed]);
    let back = tuples.into_iter().map(RelationshipUpdate::Touch);
    s.authz.write(back.collect()).await.unwrap();
    d.e.events.age(HOLD);
    assert_eq!(d.one("node.created").await["data"]["name"], "Late");

    // No binding: the end.
    folder(s, &m, w.docs, "Never").await;
    d.read().await;
    d.end_bindings().await;
    let (got, refused) = d.all().await;
    assert!(got.is_empty());
    assert_eq!(refused, [NotCalled::SubscriptionEnded]);
    // Nothing of it is in the logs of the app.
    let log = d.records(d.e.app).await;
    assert!(
        log.iter()
            .all(|(_, l)| !l.contains("not_visible") && !l.contains("ended")),
        "{log:?}"
    );
}

/// Another binding of the app to the place where a file went is another matter: the event is of the folder
/// of its own binding.
#[tokio::test]
async fn a_file_that_left_is_gone_also_when_the_app_sees_its_new_place() {
    let d = deliveries().await;
    let w = &d.e.w;
    let (s, m) = (&w.s, w.m());
    let bindings =
        to_folder(w.docs) + &format!("  other: {{ node: \"node:{}\", role: view }}\n", w.private);
    let subs = [
        ("files", "node.created", "/hook"),
        ("files", "node.moved", "/hook"),
        ("files", "node.trashed", "/hook"),
    ];
    d.e.live(d.e.app, &receiver(&bindings, &subs)).await;
    let new = folder(s, &m, w.docs, "New").await;
    d.read().await;
    move_to(s, &m, new, w.private).await;
    let (got, refused) = d.all().await;
    assert_eq!(refused, [NotCalled::NotVisible]);
    let gone = json!({ "node_id": new, "gone": true });
    assert_eq!(got["node.moved"][0]["data"], gone);
    assert_eq!(got.len(), 1);
    // A change there is none of the folder.
    s.nodes.trash(&m, new, None).await.unwrap();
    d.read().await;
    assert!(d.svc.claim(32).await.unwrap().is_empty());
    // And one in the folder whose old parent left it before the delivery.
    let box_ = folder(s, &m, w.docs, "Box").await;
    let inside = folder(s, &m, box_, "Inside").await;
    d.all().await;
    s.nodes.trash(&m, inside, None).await.unwrap();
    d.read().await;
    move_to(s, &m, box_, w.private).await;
    let (got, refused) = d.all().await;
    assert_eq!(refused, [NotCalled::NotVisible]);
    assert_eq!(got["node.moved"][0]["data"]["node_id"], json!(box_));
}

/// Between the request and the connection: another state is another request, and a file that left gives none.
#[tokio::test]
async fn a_change_after_the_start_stops_the_request() {
    let d = deliveries().await;
    let w = &d.e.w;
    let (s, m) = (&w.s, w.m());
    d.listens_to(w.docs, &["node.created"]).await;
    let new = folder(s, &m, w.docs, "First").await;
    d.read().await;
    let r = d.due().await;
    let first = d.ready(&r).await;
    let id = body(&first)["id"].clone();
    rename(s, &m, new, "Second").await;
    let refused = |reason| AddressAnswer::No { reason };
    assert!(d.there(&r, &first).await == refused(NotCalled::Changed));
    d.end(&r, not(NotCalled::Changed)).await;

    let r = d.due().await;
    let second = d.ready(&r).await;
    assert_eq!(body(&second)["data"]["name"], "Second");
    assert_eq!(body(&second)["id"], id, "the same event");
    // A runtime API that does not say what it has.
    let unsaid = EventRequest {
        seen: None,
        ..second.clone()
    };
    assert!(d.there(&r, &unsaid).await == refused(NotCalled::Error));
    assert!(d.there(&r, &second).await == AddressAnswer::Ready { upstream_url: None });
    move_to(s, &m, new, w.private).await;
    assert!(d.there(&r, &second).await == refused(NotCalled::NotVisible));
    d.end(&r, not(NotCalled::NotVisible)).await;
    assert!(d.all().await.0.is_empty());
}

/// A folder that comes in later brings no word of what was in it before.
#[tokio::test]
async fn a_folder_that_came_in_later_tells_nothing_of_what_left_it() {
    let d = deliveries().await;
    let w = &d.e.w;
    let (s, m) = (&w.s, w.m());
    d.listens_to(w.docs, &["node.trashed", "node.moved"]).await;
    let box_ = folder(s, &m, w.private, "Box").await;
    let trashed = folder(s, &m, box_, "Trashed").await;
    let moved = folder(s, &m, box_, "Moved").await;
    s.nodes.trash(&m, trashed, None).await.unwrap();
    move_to(s, &m, moved, w.private).await;
    move_to(s, &m, box_, w.docs).await;
    let (got, _) = d.all().await;
    let of: Vec<&Value> = got
        .values()
        .flatten()
        .map(|b| &b["data"]["node_id"])
        .collect();
    assert_eq!(of, [&json!(box_)], "only the folder itself");
    // From now on it is the app's.
    let inside = folder(s, &m, box_, "Inside").await;
    s.nodes.trash(&m, inside, None).await.unwrap();
    assert_eq!(
        d.one("node.trashed").await["data"],
        json!({ "node_id": inside, "gone": true })
    );
}

/// The binding came back: nothing of the time before it.
#[tokio::test]
async fn a_change_from_before_the_present_binding_is_dropped() {
    let d = deliveries().await;
    let w = &d.e.w;
    let live = d.listens_to(w.docs, &["node.created"]).await;
    folder(&w.s, &w.m(), w.docs, "Old").await;
    d.read().await;
    d.end_bindings().await;
    w.publish(&w.m(), d.e.app, live).await;
    folder(&w.s, &w.m(), w.docs, "New").await;
    let (got, refused) = d.all().await;
    assert_eq!(refused, [NotCalled::BeforeBinding]);
    let names: Vec<&Value> = got["node.created"]
        .iter()
        .map(|b| &b["data"]["name"])
        .collect();
    assert_eq!(names, ["New"]);
}

/// An app that changes its own folder hears nothing of it, and another app does.
#[tokio::test]
async fn an_app_gets_no_event_of_its_own_change() {
    let d = deliveries().await;
    let (w, app) = (&d.e.w, d.e.app);
    d.listens_to(w.docs, &["node.created"]).await;
    let own = folder(&w.s, &w.m(), w.private, "Own").await;
    d.change_by(app, w.docs, own);
    d.read().await;
    assert!(d.svc.claim(32).await.unwrap().is_empty());
    let other = folder(&w.s, &w.m(), w.private, "Other").await;
    move_to(&w.s, &w.m(), other, w.docs).await;
    d.change_by(d.e.shop, w.docs, other);
    let b = d.one("node.created").await;
    assert_eq!(b["actor"], json!(d.known(d.e.shop.0).await));
}

fn everything() -> AppEventSelection {
    AppEventSelection {
        delivery_ids: None,
        all: Some(true),
    }
}

fn last_day() -> ReplayAppEvents {
    let now = crate::now();
    ReplayAppEvents {
        from: now - time::Duration::days(1),
        to: now + time::Duration::minutes(1),
        dry_run: false,
    }
}

/// An event has one ID in each try, each replay and for each app; the lists say nothing of it; and only who
/// sees the folder can send it again.
#[tokio::test]
async fn a_replay_has_the_same_id_and_needs_the_folder() {
    let d = deliveries().await;
    let (w, app) = (&d.e.w, d.e.app);
    let (s, m, g) = (&w.s, w.m(), w.g());
    d.listens_to(w.private, &["node.created"]).await;
    folder(s, &m, w.private, "New").await;
    d.read().await;
    let id = d.once(BAD).await;
    d.e.events.age(HALF_DAY);

    let owner = w.o();
    let manage = s
        .sharing
        .add_grant(&owner, app, Grantee::User { id: w.guest }, Role::Manage);
    manage.await.unwrap();
    let listed = async |c: &Context| {
        let subs = s
            .apps
            .list_app_event_subscriptions(c, app, PageRequest::default());
        let sub = subs.await.unwrap().items.remove(0);
        let all = s
            .apps
            .list_app_event_deliveries(c, app, sub.id, None, PageRequest::default());
        assert!(all.await.unwrap().items.is_empty());
        assert_eq!((sub.waiting, sub.dead, sub.oldest_waiting_at), (0, 0, None));
        sub
    };
    let sub = listed(&m).await.id;
    assert_eq!(d.once(OK).await, id);

    for by in [&g, &m] {
        let sees = by.actor.actor.id.0 == w.member.0;
        let replay = s.apps.replay_app_events(by, app, sub, last_day()).await;
        let redeliver = s
            .apps
            .redeliver_app_events(by, app, sub, everything())
            .await;
        let discard = s.apps.discard_app_events(by, app, sub, everything()).await;
        if sees {
            assert_eq!(replay.unwrap().count, 1);
            assert_eq!(redeliver.unwrap().count + discard.unwrap().count, 0);
        } else {
            for refused in [replay, redeliver, discard] {
                assert_eq!(refusal(&refused.unwrap_err()).0, 403);
            }
        }
    }
    let r = d.due().await;
    let b = body(&d.ready(&r).await);
    assert_eq!((&b["id"], &b["replay"]), (&json!(id), &json!(true)));
    d.end(&r, OK).await;

    // Five different failures pause it; who does not see the folder does not learn it.
    for i in 0..5 {
        folder(s, &m, w.private, &format!("{i}")).await;
    }
    d.read().await;
    for _ in 0..5 {
        d.once(BAD).await;
    }
    let (theirs, ours) = (listed(&g).await, listed(&m).await);
    assert_eq!((theirs.state, theirs.paused_until), ("active", None));
    assert_eq!(ours.state, "paused");
}

/// The places that the journal does not have any more are left out, and the reader goes on.
#[tokio::test]
async fn a_journal_that_was_cut_does_not_stop_the_events() {
    let d = deliveries().await;
    let w = &d.e.w;
    let t = w.team.id;
    d.listens_to(w.docs, &["node.created"]).await;
    folder(&w.s, &w.m(), w.docs, "Read").await;
    d.read().await;
    folder(&w.s, &w.m(), w.docs, "Lost").await;
    folder(&w.s, &w.m(), w.docs, "Kept").await;
    let last = w.journal.entries(t).last().unwrap().seq;
    w.journal.prune_before(t, last);
    let (got, refused) = d.all().await;
    assert_eq!(refused, [NotCalled::NotVisible], "its entry is gone");
    let names: Vec<&Value> = got["node.created"]
        .iter()
        .map(|b| &b["data"]["name"])
        .collect();
    assert_eq!(names, ["Kept"]);
}

/// Without the switch nothing is read, and a deploy can not take more subscriptions than the reader serves.
#[tokio::test]
async fn the_switch_and_the_number_of_subscriptions() {
    let d = deliveries().await;
    let (w, t) = (&d.e.w, d.e.w.team.id);
    d.listens_to(w.docs, &["node.created"]).await;
    folder(&w.s, &w.m(), w.docs, "New").await;
    w.s.apps.set_events_enabled(false);
    assert_eq!(nodes::round(&w.s, None).await.unwrap(), None);
    assert_eq!(d.e.events.node_readers(t).await.unwrap().len(), 1);
    w.s.apps.set_events_enabled(true);
    nodes::round(&w.s, None).await.unwrap();
    assert!(d.e.events.node_readers(t).await.unwrap().is_empty());

    let wanted = |i: usize| WantedSubscription {
        binding: format!("b{i}"),
        topic: "node.created".into(),
        source: EventSource::Node(w.docs),
    };
    let others: Vec<_> = (0..NODE_SUBSCRIPTIONS - 1).map(wanted).collect();
    d.e.events
        .set_subscriptions(t, NodeId::new(), &others)
        .await
        .unwrap();
    // It has one already, and may keep it.
    d.listens_to(w.docs, &["node.created"]).await;
    let yaml = listener(w.docs, &["node.created", "node.moved"]);
    let refused = w.deploy(&w.m(), d.e.app, &yaml, w.projects).await;
    let (status, _, hint, details) = refusal(&refused.unwrap_err());
    assert_eq!(
        (status, hint.as_deref()),
        (409, Some("too_many_subscriptions"))
    );
    assert_eq!(details["max"], NODE_SUBSCRIPTIONS);
}

// ------------------------------------------------------------------------------- only Postgres

/// An app in a Postgres world that gets `topics` of `Docs`.
async fn postgres_listener(w: &World, name: &str, topics: &[&str]) -> NodeId {
    let m = w.m();
    let app = w.app_in(&m, w.projects, name).await;
    let dep = w
        .ready(&m, app, &listener(w.docs, topics), w.projects)
        .await;
    w.publish(&m, app, dep).await;
    app
}

/// The places that `app` has deliveries for, each with how many.
async fn places(pool: &sqlx::PgPool, app: NodeId) -> BTreeMap<i64, i64> {
    let mut tx = system(pool).await;
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "select d.seq, count(*) from app_event_deliveries d \
         join app_event_subscriptions s on s.tenant_id = d.tenant_id and s.id = d.subscription_id \
         where s.app_node_id = $1 group by 1",
    )
    .bind(app)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    rows.into_iter().collect()
}

/// The places of the changes in `folder` since `after`.
async fn changes(pool: &sqlx::PgPool, t: TenantId, folder: NodeId, after: i64) -> HashSet<i64> {
    let mut tx = system(pool).await;
    let places: Vec<i64> = sqlx::query_scalar(
        "select seq from journal where tenant_id = $1 and seq > $2 and type = 'node.created' \
           and data->>'parent_id' = $3",
    )
    .bind(t)
    .bind(after)
    .bind(folder.to_string())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    places.into_iter().collect()
}

/// Every waiting delivery of `app` ends as delivered.
async fn deliver_all(pool: &sqlx::PgPool, app: NodeId) {
    let mut tx = system(pool).await;
    sqlx::query(
        "update app_event_deliveries d set state = 'delivered', finished_at = now() \
         from app_event_subscriptions s where s.tenant_id = d.tenant_id \
           and s.id = d.subscription_id and s.app_node_id = $1 and d.state = 'waiting'",
    )
    .bind(app)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("update app_event_subscriptions set waiting = 0 where app_node_id = $1")
        .bind(app)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// 50,000 new files all arrive, each once, and an app that takes nothing does not slow the other. While the
/// tables of the events are locked, files go on as always.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_fifty_thousand_files_arrive_and_no_upload_waits(pool: sqlx::PgPool) {
    const FILES: usize = 50_000;
    let w = postgres_world(&pool).await;
    let (s, m, t) = (&w.s, w.m(), w.team.id);
    let app = postgres_listener(&w, "Quick", &["node.created"]).await;
    let stuck = postgres_listener(&w, "Stuck", &["node.created"]).await;
    let start = s.journal.latest_seq(&m).await.unwrap();
    let mut tx = system(&pool).await;
    let filled = sqlx::query(
        "with f as (select gen_random_uuid() as id, n from generate_series(1, $3) n), \
              made as (insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
                      created_by, updated_kind, updated_by) \
                  select id, $1, $2, 'f' || n, 'file', $4, 'user', $4, 'user', $4 from f), \
              counted as (update journal_counters set last_seq = last_seq + $3 where tenant_id = $1) \
         insert into journal (tenant_id, seq, node_id, revision, type, actor_kind, actor, data) \
         select $1, $5 + n, id, 1, 'node.created', 'user', $4, \
                jsonb_build_object('parent_id', $2, 'name', 'f' || n, 'kind', 'file') from f",
    )
    .bind(t)
    .bind(w.docs)
    .bind(FILES as i32)
    .bind(w.member.0)
    .bind(start)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(filled.rows_affected(), FILES as u64);
    tx.commit().await.unwrap();

    // The tables of the events are locked: the files do not notice, the reader waits for its turn.
    let mut locked = system(&pool).await;
    sqlx::raw_sql(
        "lock table app_event_subscriptions, app_event_deliveries, app_event_usage, app_events \
         in access exclusive mode",
    )
    .execute(&mut *locked)
    .await
    .unwrap();
    let reader = {
        let s = s.clone();
        tokio::spawn(async move { nodes::read_tenant(&s, t).await })
    };
    let began = std::time::Instant::now();
    for i in 0..10 {
        upload(s, &m, new_file(w.docs, &format!("up {i}")), "text").await;
    }
    let took = began.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert!(reader.await.unwrap().is_err(), "it could not read");
    locked.rollback().await.unwrap();

    let want = changes(&pool, t, w.docs, start).await;
    assert_eq!(want.len(), FILES + 10);
    let began = std::time::Instant::now();
    let mut rounds = 0;
    while places(&pool, app).await.len() < want.len() {
        rounds += 1;
        assert!(rounds < 500, "it does not end");
        nodes::read_tenant(s, t).await.unwrap();
        deliver_all(&pool, app).await;
        // Files go on while the events are read.
        if rounds % 20 == 0 {
            folder(s, &m, w.private, &format!("{rounds}")).await;
        }
    }
    eprintln!("{FILES} files: {rounds} rounds in {:?}", began.elapsed());
    let got = places(&pool, app).await;
    assert!(got.values().all(|n| *n == 1), "each once");
    assert_eq!(got.into_keys().collect::<HashSet<_>>(), want);
    // The other one has its first 1,000 and waits in the journal.
    let theirs = places(&pool, stuck).await;
    assert_eq!(theirs.len(), 1000);
    assert_eq!(theirs.keys().next().copied(), Some(start + 1));
}

/// Changes of transactions at the same time, and two servers that read: none is skipped, none comes twice.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_changes_at_the_same_time_are_never_skipped(small: sqlx::PgPool) {
    // The writers wait for each other with a connection each.
    let options = (*small.connect_options()).clone();
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(25);
    let pool = pool.connect_with(options).await.unwrap();
    let w = postgres_world(&pool).await;
    let (s, m, t) = (&w.s, w.m(), w.team.id);
    let app = postgres_listener(&w, "App", &["node.created"]).await;
    let start = s.journal.latest_seq(&m).await.unwrap();
    // One change has its place and is not committed: the reader does not pass it.
    let mut open = system(&pool).await;
    let entry = crate::journal::NewEntry {
        node_id: Some(w.docs),
        revision: Some(1),
        event: EventType::NodeCreated,
        data: json!({ "parent_id": w.docs, "name": "slow", "kind": "folder" }),
    };
    let slow = crate::journal::postgres::append(&mut open, &m, entry);
    let slow = slow.await.unwrap().seq;
    let writers: Vec<_> = (0..6)
        .map(|i| {
            let (s, m, docs) = (s.clone(), m.clone(), w.docs);
            tokio::spawn(async move {
                for n in 0..20 {
                    folder(&s, &m, docs, &format!("{i} {n}")).await;
                }
            })
        })
        .collect();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let readers: Vec<_> = (0..2)
        .map(|_| {
            let (s, stop) = (s.clone(), stop.clone());
            tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    let _ = nodes::read_tenant(&s, t).await;
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(places(&pool, app).await.keys().all(|p| *p < slow));
    open.commit().await.unwrap();
    for writer in writers {
        writer.await.unwrap();
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    for reader in readers {
        reader.await.unwrap();
    }
    nodes::read_tenant(s, t).await.unwrap();
    let got = places(&pool, app).await;
    assert!(got.values().all(|n| *n == 1), "each once");
    let want = changes(&pool, t, w.docs, start).await;
    assert_eq!(want.len(), 121);
    assert_eq!(got.into_keys().collect::<HashSet<_>>(), want);
    pool.close().await;
}

/// The whole way on Postgres. The same place of another change, as after a restore, is another event.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_the_same_place_after_a_restore_is_another_event(pool: sqlx::PgPool) {
    let w = postgres_world(&pool).await;
    let (s, m) = (&w.s, w.m());
    postgres_listener(&w, "App", &["node.created", "node.trashed"]).await;
    let new = folder(s, &m, w.docs, "New").await;
    nodes::read_tenant(s, w.team.id).await.unwrap();
    let svc = EventDelivery::new(s);
    let once = async || {
        let r = svc.claim(32).await.unwrap().remove(0);
        let StartAnswer::Ready(request) = svc.start(&r).await.unwrap() else {
            panic!("no request");
        };
        let done = async |end: DeliveryEnd| {
            let done = DeliveryDone {
                delivery: r,
                deployment_id: None,
                end,
                duration_ms: 1,
            };
            assert!(svc.done(&done).await.unwrap().recorded);
        };
        (body(&request), done(OK).await).0
    };
    let first = once().await;
    assert_eq!(first["data"]["name"], "New");
    let mut tx = system(&pool).await;
    for sql in [
        "update journal set at = at + interval '1 microsecond' where type = 'node.created'",
        "update app_event_deliveries set state = 'waiting', finished_at = null",
        "update app_event_subscriptions set waiting = 1 where topic = 'node.created'",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let second = once().await;
    assert_ne!(first["id"], second["id"]);
    assert_eq!(first["data"], second["data"]);
    s.nodes.trash(&m, new, None).await.unwrap();
    nodes::read_tenant(s, w.team.id).await.unwrap();
    assert_eq!(
        once().await["data"],
        json!({ "node_id": new, "gone": true })
    );
    assert_eq!(
        no(NotCalled::Error),
        StartAnswer::No {
            reason: NotCalled::Error
        }
    );
}

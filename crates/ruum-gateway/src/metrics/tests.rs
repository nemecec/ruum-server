//! Unit tests of the gateway's deployment counts (card W-3c).

use super::*;
use crate::host::{AppHost, Resolved};
use ruum_core::identity::app_sign_in::AppBinding;
use ruum_core::identity::app_sign_in::wire::{DeploymentInfo, SessionInfo};
use std::sync::Arc;

fn site(env: AppEnv) -> Site {
    let tenant_id = TenantId::new();
    let app_id = NodeId::new();
    let deployment_id = Uuid::now_v7();
    Site {
        host: AppHost {
            tenant_slug: "acme".into(),
            app_slug: "shop".into(),
            short_id: (env == AppEnv::Preview).then(|| "abcd1234".into()),
        },
        name: "shop.acme.ruumapps.localhost".into(),
        resolved: Resolved {
            tenant_id,
            app_id,
            deployment_id,
        },
        info: DeploymentInfo {
            environment: env,
            access: "platform".into(),
            public_approved: false,
            public_role: None,
            serving: true,
            sandbox: true,
            telemetry_mode: "privacy".into(),
            report_widget_enabled: false,
            report_widget_position: "bottom_right".into(),
        },
        binding: AppBinding::of(tenant_id, app_id, env, deployment_id),
        ui_origin: "https://ruum.localhost".into(),
        custom_domain: false,
    }
}

fn anonymous() -> Visitor {
    Visitor::Anonymous { roles: Vec::new() }
}

fn user(sub: &str) -> Visitor {
    Visitor::User {
        info: SessionInfo {
            sub: sub.into(),
            allowed: true,
            roles: Vec::new(),
            admitted: true,
            session_id: None,
        },
        session: format!("secret-of-{sub}"),
    }
}

fn partner() -> Visitor {
    Visitor::Partner {
        key_id: Uuid::now_v7(),
        name: "partner".into(),
        api: "orders".into(),
        scopes: Vec::new(),
    }
}

fn only(m: &DeploymentMetrics) -> GatewayMetricSample {
    let p = m.pending();
    assert_eq!(p.len(), 1, "{p:?}");
    p[0].sample.clone()
}

#[test]
fn counts_only_live_deployments_and_separates_4xx_from_5xx() {
    let m = DeploymentMetrics::new();
    let live = site(AppEnv::Live);
    let preview = site(AppEnv::Preview);
    let v = anonymous();

    // Preview requests are ignored completely.
    m.record_upstream(&preview, &v, StatusCode::INTERNAL_SERVER_ERROR);
    m.record_gateway_5xx(&preview, &v);
    assert!(m.pending().is_empty());

    // Live 2xx and 4xx count as requests only; 5xx from the app counts as `upstream_5xx`;
    // gateway 5xx as `gateway_5xx`; a static 503 (the platform's) is not counted at all.
    m.record_upstream(&live, &v, StatusCode::OK);
    m.record_upstream(&live, &v, StatusCode::BAD_REQUEST);
    m.record_upstream(&live, &v, StatusCode::NOT_FOUND);
    m.record_upstream(&live, &v, StatusCode::TOO_MANY_REQUESTS);
    m.record_upstream(&live, &v, StatusCode::INTERNAL_SERVER_ERROR);
    m.record_upstream(&live, &v, StatusCode::SERVICE_UNAVAILABLE);
    m.record_gateway_5xx(&live, &v);
    m.record_static(&live, &v, StatusCode::SERVICE_UNAVAILABLE);
    m.record_static(&live, &v, StatusCode::OK);
    m.record_static(&live, &v, StatusCode::NOT_FOUND);

    let s = only(&m);
    assert_eq!(s.requests, 9);
    assert_eq!(s.upstream_5xx, 2);
    assert_eq!(s.gateway_5xx, 1);
    assert!(s.anonymous && s.anonymous_error);
    assert_eq!((s.sources, s.error_sources), (0, 0));
}

#[test]
fn one_visitor_is_one_visitor_however_many_requests_it_sends() {
    let m = DeploymentMetrics::new();
    let live = site(AppEnv::Live);

    // A burst of failing and slow requests of one signed-in visitor: one visitor with errors.
    let mallory = user("mallory");
    for _ in 0..500 {
        m.record_upstream(&live, &mallory, StatusCode::INTERNAL_SERVER_ERROR);
        m.record_gateway_5xx(&live, &mallory);
    }
    // Many anonymous visitors (or one with a new cookie every time): one visitor together.
    for _ in 0..500 {
        m.record_upstream(&live, &anonymous(), StatusCode::INTERNAL_SERVER_ERROR);
    }
    let s = only(&m);
    assert_eq!(s.requests, 1_500);
    assert_eq!(s.sources, 1);
    assert_eq!(s.error_sources, 1);
    assert!(s.anonymous && s.anonymous_error);

    // A flood of good requests of one visitor adds one visitor, not thousands.
    let flood = user("flooder");
    for _ in 0..5_000 {
        m.record_upstream(&live, &flood, StatusCode::OK);
    }
    let s = only(&m);
    assert_eq!(s.sources, 2);
    assert_eq!(s.error_sources, 1);

    // Distinct people and partner keys each count once.
    for i in 0..4 {
        m.record_upstream(
            &live,
            &user(&format!("person-{i}")),
            StatusCode::BAD_GATEWAY,
        );
    }
    m.record_upstream(&live, &partner(), StatusCode::INTERNAL_SERVER_ERROR);
    let s = only(&m);
    assert_eq!(s.sources, 7);
    assert_eq!(s.error_sources, 6);
}

#[test]
fn signed_in_outsiders_of_a_public_app_are_anonymous() {
    let m = DeploymentMetrics::new();
    let outsider = |sub: &str| Visitor::User {
        info: SessionInfo {
            sub: sub.into(),
            allowed: false,
            roles: Vec::new(),
            admitted: false,
            session_id: None,
        },
        session: format!("secret-of-{sub}"),
    };
    assert_eq!(m.source_of(&outsider("x")), Source::Anonymous);
    let live = site(AppEnv::Live);
    for i in 0..50 {
        m.record_upstream(
            &live,
            &outsider(&format!("account-{i}")),
            StatusCode::INTERNAL_SERVER_ERROR,
        );
    }
    let s = only(&m);
    assert_eq!((s.sources, s.error_sources), (0, 0));
    assert!(s.anonymous_error);
}

/// Review of round 2, finding 1: a `signed_in` publication gives every account `use` through
/// `user:*`, so the core answers `allowed` but not `admitted` for an outsider. Such accounts
/// count together with the anonymous visitors; an admitted person counts alone. An older core
/// that does not send `admitted` makes every person anonymous (the safe side).
#[test]
fn signed_in_outsiders_of_a_signed_in_publication_are_anonymous() {
    let m = DeploymentMetrics::new();
    let person = |sub: &str, admitted: bool| Visitor::User {
        info: SessionInfo {
            sub: sub.into(),
            allowed: true,
            roles: Vec::new(),
            admitted,
            session_id: None,
        },
        session: format!("secret-of-{sub}"),
    };
    assert_eq!(m.source_of(&person("x", false)), Source::Anonymous);
    assert!(matches!(m.source_of(&person("x", true)), Source::Person(_)));
    let old_core: SessionInfo =
        serde_json::from_str(r#"{"sub":"x","allowed":true,"roles":[]}"#).unwrap();
    assert!(!old_core.admitted);
    let live = site(AppEnv::Live);
    for i in 0..50 {
        m.record_upstream(
            &live,
            &person(&format!("account-{i}"), false),
            StatusCode::INTERNAL_SERVER_ERROR,
        );
    }
    m.record_upstream(&live, &person("member", true), StatusCode::OK);
    let s = only(&m);
    assert_eq!((s.sources, s.error_sources), (1, 0));
    assert!(s.anonymous && s.anonymous_error);
}

/// A key of another deployment of `tenant`.
fn key_of(tenant: TenantId) -> Key {
    (tenant, NodeId::new(), Uuid::now_v7())
}

/// Review of round 2, finding 6: one workspace's many deployments never push out another
/// workspace's counts, and a full map makes room for a new deployment (the longest idle one
/// with nothing to send leaves), so a new publish is always counted.
#[test]
fn a_full_map_never_stops_counting_a_new_deployment() {
    let m = DeploymentMetrics::new();
    let t0 = ruum_core::now();
    // One busy workspace: only its first deployments are kept.
    let busy = TenantId::new();
    for _ in 0..MAX_TRACKED_DEPLOYMENTS_PER_TENANT + 5 {
        m.add_at(key_of(busy), Source::Anonymous, false, false, t0);
    }
    assert_eq!(m.tracked(), MAX_TRACKED_DEPLOYMENTS_PER_TENANT);
    // Many workspaces fill the map, each request later than the busy workspace's.
    let mut i = 1;
    while m.tracked() < MAX_TRACKED_DEPLOYMENTS {
        let at = t0 + time::Duration::milliseconds(i);
        m.add_at(key_of(TenantId::new()), Source::Anonymous, false, false, at);
        i += 1;
    }
    // The counts were sent, except those of one later deployment.
    m.acknowledge(&m.pending());
    let unsent = key_of(TenantId::new());
    let busy_kept =
        |m: &DeploymentMetrics| m.snapshot().iter().filter(|s| s.tenant_id == busy).count();
    // A new publish elsewhere is counted: the longest idle deployment with nothing to send
    // (one of the busy workspace's) left.
    let later = t0 + time::Duration::hours(1);
    m.add_at(unsent, Source::Anonymous, true, false, later);
    assert_eq!(m.tracked(), MAX_TRACKED_DEPLOYMENTS);
    assert_eq!(busy_kept(&m), MAX_TRACKED_DEPLOYMENTS_PER_TENANT - 1);
    let fresh = key_of(TenantId::new());
    m.add_at(fresh, Source::Anonymous, true, false, later);
    assert_eq!(m.tracked(), MAX_TRACKED_DEPLOYMENTS);
    assert_eq!(busy_kept(&m), MAX_TRACKED_DEPLOYMENTS_PER_TENANT - 2);
    let deployments: Vec<Uuid> = m.snapshot().iter().map(|s| s.deployment_id).collect();
    assert!(deployments.contains(&fresh.2) && deployments.contains(&unsent.2));
}

#[test]
fn visitor_keys_are_keyed_per_process_and_never_the_subject() {
    let a = DeploymentMetrics::new();
    let b = DeploymentMetrics::new();
    let v = user("alice");
    assert_eq!(a.source_of(&v), a.source_of(&v));
    assert_ne!(a.source_of(&v), b.source_of(&v));
    assert_ne!(a.source_of(&v), a.source_of(&user("bob")));
    assert_eq!(a.source_of(&anonymous()), Source::Anonymous);
    assert_ne!(a.gateway_id(), b.gateway_id());
}

#[test]
fn counts_are_cumulative_and_stay_until_the_core_takes_them() {
    let m = DeploymentMetrics::new();
    let live = site(AppEnv::Live);
    let v = user("carol");
    m.record_upstream(&live, &v, StatusCode::INTERNAL_SERVER_ERROR);
    m.record_upstream(&live, &v, StatusCode::OK);

    // Not taken: the same counts are pending again (a resend, never a second delta).
    let first = m.pending();
    assert_eq!(m.pending(), first);
    assert_eq!(first[0].sample.requests, 2);

    // Taken: nothing pending until the next request, which sends the slot's total.
    m.acknowledge(&first);
    assert!(m.pending().is_empty());
    m.record_upstream(&live, &v, StatusCode::OK);
    let next = only(&m);
    assert_eq!(next.slot_at, first[0].sample.slot_at);
    assert_eq!(next.requests, 3);
    assert_eq!(next.upstream_5xx, 1);
    assert_eq!(next.sources, 1);
    assert_eq!(next.error_sources, 1);

    // An acknowledgement of an older version leaves the newer counts pending.
    m.acknowledge(&first);
    assert_eq!(only(&m).requests, 3);
}

#[test]
fn a_slot_ends_after_its_length_and_waits_to_be_sent() {
    let m = DeploymentMetrics::new();
    let live = site(AppEnv::Live);
    let key = DeploymentMetrics::key(&live).unwrap();
    let t0 = ruum_core::now();
    m.add_at(key, m.source_of(&user("a")), true, false, t0);
    m.add_at(key, m.source_of(&user("b")), false, false, t0);
    // The next request after the slot's length starts a new slot.
    let t1 = t0 + SLOT + time::Duration::seconds(1);
    m.add_at(key, m.source_of(&user("a")), false, false, t1);

    let mut p = m.pending();
    p.sort_by_key(|p| p.sample.slot_at);
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].sample.slot_at, t0);
    assert_eq!(
        (
            p[0].sample.requests,
            p[0].sample.sources,
            p[0].sample.error_sources
        ),
        (2, 2, 1)
    );
    assert_eq!(p[1].sample.slot_at, t1);
    assert_eq!(
        (
            p[1].sample.requests,
            p[1].sample.sources,
            p[1].sample.error_sources
        ),
        (1, 1, 0)
    );

    // Once taken, the ended slot is gone; an idle deployment is dropped after its slot.
    m.acknowledge(&p);
    assert!(m.pending().is_empty());
    m.evict(t1 + SLOT + time::Duration::seconds(1));
    assert!(m.snapshot().is_empty());
}

#[test]
fn slots_the_core_never_takes_are_dropped_after_the_retention() {
    let m = DeploymentMetrics::new();
    let live = site(AppEnv::Live);
    let key = DeploymentMetrics::key(&live).unwrap();
    let t0 = ruum_core::now();
    m.add_at(key, Source::Anonymous, true, false, t0);
    m.add_at(key, Source::Anonymous, true, false, t0 + SLOT);
    assert_eq!(m.pending().len(), 2);
    m.evict(t0 + MAX_SLOT_AGE + SLOT + time::Duration::seconds(1));
    assert!(m.pending().is_empty());
    assert!(m.snapshot().is_empty());
}

/// Kimi round 3, finding 1: workspaces that fill the global visitor budget (with many partner
/// keys, say) never hide another workspace's visitors with a server error: each workspace has
/// its own budget, and a reserve that the global budget never takes.
#[test]
fn other_workspaces_never_use_up_a_workspaces_visitors() {
    let m = DeploymentMetrics::new();
    let t0 = ruum_core::now();
    let mut n: u128 = 0;
    let mut fresh = || {
        n += 1;
        Source::Named(n)
    };
    let per_deployment = MAX_VISITORS_PER_SLOT;
    let deployments = MAX_VISITOR_KEYS_PER_TENANT / per_deployment;
    let attackers = MAX_VISITOR_KEYS / MAX_VISITOR_KEYS_PER_TENANT;
    let mut first_attacker = None;
    for _ in 0..attackers {
        let tenant = TenantId::new();
        first_attacker.get_or_insert(tenant);
        for _ in 0..deployments {
            let key = key_of(tenant);
            for _ in 0..per_deployment {
                m.add_at(key, fresh(), false, false, t0);
            }
        }
    }
    // One workspace's budget: another deployment of the first attacker adds no good visitor
    // (only its own server errors, which harm no one else, take the error reserve).
    let extra = key_of(first_attacker.unwrap());
    m.add_at(extra, fresh(), false, false, t0);
    let sample = |key: Key| {
        m.snapshot()
            .into_iter()
            .find(|s| s.deployment_id == key.2)
            .unwrap()
    };
    assert_eq!((sample(extra).sources, sample(extra).error_sources), (0, 0));
    // The global budget is full, but a victim's five people with server errors still count.
    let victim = key_of(TenantId::new());
    for _ in 0..5 {
        m.add_at(victim, fresh(), true, false, t0);
    }
    let v = sample(victim);
    assert_eq!((v.sources, v.error_sources), (5, 5));
}

/// Fills the global visitor budget with other workspaces' visitors (as in
/// `other_workspaces_never_use_up_a_workspaces_visitors`).
fn fill_the_global_budget(
    m: &DeploymentMetrics,
    t0: OffsetDateTime,
    fresh: &mut impl FnMut() -> Source,
) {
    let deployments = MAX_VISITOR_KEYS_PER_TENANT / MAX_VISITORS_PER_SLOT;
    for _ in 0..MAX_VISITOR_KEYS / MAX_VISITOR_KEYS_PER_TENANT {
        let tenant = TenantId::new();
        for _ in 0..deployments {
            let key = key_of(tenant);
            for _ in 0..MAX_VISITORS_PER_SLOT {
                m.add_at(key, fresh(), false, false, t0);
            }
        }
    }
}

fn sample_of(m: &DeploymentMetrics, key: Key) -> GatewayMetricSample {
    m.snapshot()
        .into_iter()
        .find(|s| s.deployment_id == key.2)
        .unwrap()
}

/// Kimi round 4, finding 1: with the global budget full, a workspace whose earlier good
/// visitors (of its older deployments and other apps) used up a reserve per workspace still
/// counts the people of a new deployment: the reserve is per slot.
#[test]
fn a_workspaces_earlier_good_visitors_never_hide_a_new_deployments_errors() {
    let m = DeploymentMetrics::new();
    let t0 = ruum_core::now();
    let mut n: u128 = 0;
    let mut fresh = || {
        n += 1;
        Source::Named(n)
    };
    fill_the_global_budget(&m, t0, &mut fresh);
    // The victim's busy older deployments: 100 good visitors on each of three.
    let victim = TenantId::new();
    for _ in 0..3 {
        let older = key_of(victim);
        for _ in 0..RESERVED_VISITOR_KEYS_PER_SLOT {
            m.add_at(older, fresh(), false, false, t0);
        }
        let o = sample_of(&m, older);
        assert_eq!((o.sources, o.error_sources), (100, 0));
    }
    // The new deployment: five people get server errors.
    let new = key_of(victim);
    for _ in 0..5 {
        m.add_at(new, fresh(), true, false, t0);
    }
    let v = sample_of(&m, new);
    assert_eq!((v.sources, v.error_sources), (5, 5));
}

/// Kimi round 4, finding 1: a new deployment whose own first visitors were good (its reserve
/// is used up) still counts the people who then get server errors, up to the error reserve.
#[test]
fn a_new_deployments_own_good_visitors_never_hide_its_errors() {
    let m = DeploymentMetrics::new();
    let t0 = ruum_core::now();
    let mut n: u128 = 0;
    let mut fresh = || {
        n += 1;
        Source::Named(n)
    };
    fill_the_global_budget(&m, t0, &mut fresh);
    let new = key_of(TenantId::new());
    for _ in 0..RESERVED_VISITOR_KEYS_PER_SLOT + 50 {
        m.add_at(new, fresh(), false, false, t0);
    }
    let v = sample_of(&m, new);
    assert_eq!(
        (v.sources, v.error_sources),
        (RESERVED_VISITOR_KEYS_PER_SLOT as u64, 0),
        "good visitors past the reserve are not counted"
    );
    for _ in 0..5 {
        m.add_at(new, fresh(), true, false, t0);
    }
    let v = sample_of(&m, new);
    assert_eq!((v.sources, v.error_sources), (105, 5));
    // The error reserve is bounded.
    for _ in 0..100 {
        m.add_at(new, fresh(), false, true, t0);
    }
    let v = sample_of(&m, new);
    assert_eq!(
        v.error_sources, RESERVED_ERROR_VISITORS_PER_SLOT,
        "the error reserve has a bound"
    );
    assert_eq!(
        v.sources,
        RESERVED_VISITOR_KEYS_PER_SLOT as u64 + RESERVED_ERROR_VISITORS_PER_SLOT
    );
}

/// A core that answers a metrics report as the real `/metrics` endpoint does to its size:
/// `413` above `limit` bytes of JSON and `400` above the sample limit. It keeps what it took.
struct SizedCore {
    limit: usize,
    took: Mutex<Vec<GatewayMetricSample>>,
    too_large: std::sync::atomic::AtomicUsize,
}

impl SizedCore {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            took: Mutex::new(Vec::new()),
            too_large: std::sync::atomic::AtomicUsize::new(0),
        })
    }
}

#[async_trait::async_trait]
impl crate::core_api::CoreApi for SizedCore {
    async fn deployment(
        &self,
        _: &ruum_core::identity::app_sign_in::wire::DeploymentQuery,
    ) -> crate::core_api::CoreResult<Option<DeploymentInfo>> {
        Ok(None)
    }
    async fn redeem(
        &self,
        _: &ruum_core::identity::app_sign_in::wire::RedeemRequest,
    ) -> crate::core_api::CoreResult<Option<ruum_core::identity::app_sign_in::wire::RedeemResponse>>
    {
        Ok(None)
    }
    async fn session(
        &self,
        _: &ruum_core::identity::app_sign_in::wire::SessionRequest,
    ) -> crate::core_api::CoreResult<Option<SessionInfo>> {
        Ok(None)
    }
    async fn end_session(
        &self,
        _: &ruum_core::identity::app_sign_in::wire::EndSessionRequest,
    ) -> crate::core_api::CoreResult<()> {
        Ok(())
    }
    async fn agent(
        &self,
        _: &ruum_core::identity::app_sign_in::wire::AgentRequest,
    ) -> crate::core_api::CoreResult<ruum_core::identity::app_sign_in::wire::AgentAnswer> {
        Err(crate::core_api::CoreError("not in this test".into()))
    }
    async fn partner_key(
        &self,
        _: &ruum_core::identity::app_sign_in::wire::PartnerKeyQuery,
    ) -> crate::core_api::CoreResult<Option<ruum_core::identity::app_sign_in::wire::PartnerKeyInfo>>
    {
        Ok(None)
    }
    async fn report_metrics(
        &self,
        report: &ruum_core::identity::app_sign_in::wire::GatewayMetricsReport,
    ) -> crate::core_api::CoreResult<crate::core_api::MetricsAnswer> {
        let len = serde_json::to_vec(report).unwrap().len();
        if len > self.limit {
            self.too_large
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(crate::core_api::MetricsAnswer::TooLarge);
        }
        if report.samples.len() > MAX_FLUSH_BATCH {
            return Ok(crate::core_api::MetricsAnswer::Refused);
        }
        self.took.lock().unwrap().extend(report.samples.clone());
        Ok(crate::core_api::MetricsAnswer::Stored)
    }
}

fn gateway_with(core: Arc<SizedCore>) -> crate::Gateway {
    crate::Gateway::new(
        crate::Config {
            apps_domain: "ruumapps.localhost".into(),
            platform_url: "https://ruum.localhost".into(),
            ui_origin: "https://ruum.localhost".into(),
        },
        Arc::new(crate::host::MemoryHostLookup::default()),
        core,
        crate::token::UserTokenSigner::generate("https://ruum.localhost"),
        Arc::new(crate::static_files::NoSiteFiles),
    )
}

/// Counts of `n` deployments of many workspaces, with large numbers (the longest JSON).
fn fill_deployments(m: &DeploymentMetrics, n: usize) {
    let t0 = ruum_core::now();
    for i in 0..n {
        let key = key_of(TenantId::new());
        for j in 0..3u128 {
            m.add_at(key, Source::Named(i as u128 * 3 + j), true, true, t0);
        }
        m.add_at(key, Source::Anonymous, true, false, t0);
    }
}

/// Kimi round 7, finding 1: a report of 500 samples is larger than the core's 128 KiB, which
/// the core refused (`413`) and the gateway then dropped. The gateway cuts its reports by size:
/// every sample reaches the core, and no report is too large.
#[tokio::test]
async fn a_full_flush_fits_the_cores_limit_and_loses_nothing() {
    let full = (0..MAX_FLUSH_BATCH)
        .map(|_| {
            let m = DeploymentMetrics::new();
            fill_deployments(&m, 1);
            only(&m)
        })
        .collect::<Vec<_>>();
    let report = ruum_core::identity::app_sign_in::wire::GatewayMetricsReport {
        gateway_id: Uuid::now_v7(),
        samples: full,
    };
    assert!(
        serde_json::to_vec(&report).unwrap().len()
            > ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_BYTES,
        "a full batch is larger than the core takes"
    );

    let core = SizedCore::new(ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_BYTES);
    let gw = gateway_with(core.clone());
    fill_deployments(&gw.metrics, 1_200);
    assert_eq!(gw.flush_metrics().await.unwrap(), 1_200);
    assert_eq!(
        core.too_large.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a report was too large for the core"
    );
    let took = core.took.lock().unwrap().clone();
    let distinct: std::collections::HashSet<Uuid> = took.iter().map(|s| s.deployment_id).collect();
    assert_eq!((took.len(), distinct.len()), (1_200, 1_200));
    assert!(gw.metrics.pending().is_empty());
}

/// Kimi round 7, finding 1: a core with a smaller limit (`413`) gets the samples again in
/// smaller reports; only a single sample that it never takes is dropped, and the flush ends.
#[tokio::test]
async fn a_report_the_core_finds_too_large_is_split_not_dropped() {
    let core = SizedCore::new(16 * 1024);
    let gw = gateway_with(core.clone());
    fill_deployments(&gw.metrics, 300);
    assert_eq!(gw.flush_metrics().await.unwrap(), 300);
    assert!(core.too_large.load(std::sync::atomic::Ordering::SeqCst) > 0);
    assert_eq!(core.took.lock().unwrap().len(), 300);
    assert!(gw.metrics.pending().is_empty());

    // A core that takes no sample at all: everything is dropped, and the flush ends.
    let core = SizedCore::new(64);
    let gw = gateway_with(core.clone());
    fill_deployments(&gw.metrics, 40);
    assert_eq!(gw.flush_metrics().await.unwrap(), 0);
    assert!(core.took.lock().unwrap().is_empty());
    assert!(gw.metrics.pending().is_empty());
}

#[test]
fn report_batches_keep_the_order_and_both_limits() {
    let m = DeploymentMetrics::new();
    fill_deployments(&m, 1_300);
    let samples: Vec<GatewayMetricSample> = m.pending().into_iter().map(|p| p.sample).collect();
    let batches = report_batches(&samples);
    let mut next = 0;
    for b in &batches {
        assert_eq!(b.start, next);
        assert!(!b.is_empty() && b.len() <= MAX_FLUSH_BATCH);
        let report = ruum_core::identity::app_sign_in::wire::GatewayMetricsReport {
            gateway_id: Uuid::now_v7(),
            samples: samples[b.clone()].to_vec(),
        };
        assert!(
            serde_json::to_vec(&report).unwrap().len()
                <= ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_BYTES
        );
        next = b.end;
    }
    assert_eq!(next, samples.len());
    assert!(report_batches(&[]).is_empty());
}

/// A slot has the time of its requests, also after the wall clock went back, and ends after
/// [`SLOT`] on the clock that only goes forward.
#[test]
fn a_slot_follows_the_clock_when_it_goes_back() {
    let m = DeploymentMetrics::new();
    let key = DeploymentMetrics::key(&site(AppEnv::Live)).unwrap();
    let (t, mono) = (ruum_core::now(), std::time::Instant::now());
    let add = |at, mono, failed| m.add_at_clock(key, Source::Anonymous, failed, false, at, mono);
    let ahead = t + time::Duration::minutes(10);
    add(ahead, mono, false);
    // Two requests that read the clock at the same time stay in one slot.
    add(ahead - time::Duration::milliseconds(20), mono, false);
    assert_eq!(m.pending().len(), 1);
    add(t, mono, true);
    let of = |at| {
        let all = m.pending();
        let p = all.iter().find(|p| p.sample.slot_at == at).expect("slot");
        (p.sample.requests, p.sample.upstream_5xx)
    };
    assert_eq!((of(ahead), of(t)), ((2, 0), (1, 1)));

    m.acknowledge(&m.pending());
    let slot = std::time::Duration::try_from(SLOT).unwrap();
    add(t, mono + slot - std::time::Duration::from_secs(1), true);
    assert_eq!(of(t), (2, 2));
    m.acknowledge(&m.pending());
    add(t, mono + slot, true);
    assert_eq!(of(t), (1, 1));
}

/// Card W-3e: `people` and `error_people` name people only, and only errors of the app itself. An
/// ended slot keeps both numbers.
#[test]
fn people_and_errors_of_the_app_are_counted_apart() {
    let m = DeploymentMetrics::new();
    let live = site(AppEnv::Live);
    let failed = StatusCode::INTERNAL_SERVER_ERROR;
    for i in 0..5 {
        m.record_upstream(&live, &partner(), failed);
        let agent = Visitor::Agent {
            sub: format!("agent-{i}"),
            on_behalf_of: "ann".into(),
        };
        m.record_upstream(&live, &agent, failed);
        let app = Visitor::App {
            caller_principal: Uuid::now_v7(),
            caller_app_id: NodeId::new(),
            api: "orders".into(),
            scopes: Vec::new(),
            on_behalf_of: Some("ann".into()),
            chain: Vec::new(),
        };
        m.record_upstream(&live, &app, failed);
    }
    m.record_upstream(&live, &anonymous(), failed);
    let counts = |s: &GatewayMetricSample| (s.sources, s.error_sources, s.people, s.error_people);
    assert_eq!(counts(&only(&m)), (15, 15, 0, 0));
    // Five people meet a crashed app: errors, and not of the app.
    let people: Vec<_> = (0..5).map(|i| user(&format!("person-{i}"))).collect();
    for p in &people {
        m.record_gateway_5xx(&live, p);
        m.record_upstream(&live, p, StatusCode::NOT_FOUND);
    }
    assert_eq!(counts(&only(&m)), (20, 20, 5, 0));
    // Two of them get an error of the app too, one of them twice.
    for p in [&people[0], &people[0], &people[1]] {
        m.record_upstream(&live, p, failed);
    }
    assert_eq!(counts(&only(&m)), (20, 20, 5, 2));

    let key = DeploymentMetrics::key(&live).unwrap();
    let later = ruum_core::now() + SLOT + time::Duration::seconds(1);
    m.add_at(key, m.source_of(&people[0]), false, false, later);
    let mut both: Vec<_> = m.pending().iter().map(|p| counts(&p.sample)).collect();
    both.sort_unstable();
    assert_eq!(both, [(1, 0, 1, 0), (20, 20, 5, 2)]);
}

/// A workspace whose visitor budget is full of its partner keys with errors still counts the people
/// whom the app answers with errors.
#[test]
fn partner_keys_with_errors_never_hide_people() {
    let m = DeploymentMetrics::new();
    let tenant = TenantId::new();
    let t0 = ruum_core::now();
    let good = |n| (tenant, NodeId::new(), Uuid::from_u128(n));
    let mut id = 0u128;
    let mut next = || {
        id += 1;
        id
    };
    for n in 0..(MAX_VISITOR_KEYS_PER_TENANT / MAX_VISITORS_PER_SLOT) as u128 {
        let key = good(n);
        for _ in 0..MAX_VISITORS_PER_SLOT {
            m.add_at(key, Source::Named(next()), false, false, t0);
        }
    }
    let key = good(1_000);
    for _ in 0..RESERVED_ERROR_VISITORS_PER_SLOT * 2 {
        m.add_at(key, Source::Named(next()), true, false, t0);
    }
    for _ in 0..5 {
        m.add_at(key, Source::Person(next()), true, false, t0);
    }
    let s = sample_of(&m, key);
    assert_eq!((s.sources, s.people, s.error_people), (25, 5, 5));
}

/// A slot that is full of partner keys still counts the people whom the app answers with errors, up
/// to their reserve, and nobody else.
#[test]
fn a_full_slot_never_hides_people_with_errors_of_the_app() {
    let m = DeploymentMetrics::new();
    let t0 = ruum_core::now();
    let key = (TenantId::new(), NodeId::new(), Uuid::from_u128(1));
    let mut id = 0u128;
    let mut next = || {
        id += 1;
        id
    };
    let full = MAX_VISITORS_PER_SLOT as u64;
    for _ in 0..full {
        m.add_at(key, Source::Named(next()), false, false, t0);
    }
    // No room for a partner key with an error, a person without one, or one with an error of the
    // gateway.
    m.add_at(key, Source::Named(next()), true, false, t0);
    m.add_at(key, Source::Person(next()), false, false, t0);
    m.add_at(key, Source::Person(next()), false, true, t0);
    let counts = |s: GatewayMetricSample| (s.sources, s.error_sources, s.people, s.error_people);
    assert_eq!(counts(sample_of(&m, key)), (full, 0, 0, 0));
    for _ in 0..5 {
        m.add_at(key, Source::Person(next()), true, false, t0);
    }
    assert_eq!(counts(sample_of(&m, key)), (full + 5, 5, 5, 5));
    for _ in 0..RESERVED_ERROR_VISITORS_PER_SLOT * 2 {
        m.add_at(key, Source::Person(next()), true, false, t0);
    }
    let most = RESERVED_ERROR_VISITORS_PER_SLOT;
    assert_eq!(
        counts(sample_of(&m, key)),
        (full + most, most, most, most),
        "the reserve has a bound"
    );
}

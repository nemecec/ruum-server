//! Host names of app origins and the host lookup (`docs/STEP3.md` "Host names and slugs" and
//! "System lookups"; decision 0006-16).
//!
//! An app is `<app>.<tenant>.<apps domain>`, a preview `<short_id>--<app>.<tenant>.<apps
//! domain>`. [`parse`] reads only the labels: it never guesses a tenant from a name (decision
//! 0008-1: personal workspaces have random slugs). Every label follows the slug rules of
//! `apps::slugs` (reserved slugs, `--`, `xn--`, a `-` at an end, lengths); a short ID is 8
//! characters of `[a-z0-9]`. Host names are case-insensitive: the host is lower-cased, a port and
//! one trailing dot are dropped.
//!
//! [`HostLookup`] is the narrow system lookup: the SQL function `ruum_app_host_lookup` (migration
//! 0013, the gateway's database role may execute it and nothing else) returns only `(tenant_id,
//! app_id, deployment_id)`. [`HostCache`] keeps answers for at most [`HOST_TTL`]; a change of
//! the live deployment, of the settings or the trash drops them sooner
//! ([`HostCache::drop_changed`], [`crate::invalidations`]).
//!
//! [`HostLookup::moved`] is the second narrow lookup (card ADDR-1, migration 0029:
//! `ruum_app_moved_lookup`): for a live host that serves no app, the app slug of the "moved"
//! page that the tenant shows at that former address, if any. It returns a slug only, never an
//! ID or a name; the gateway builds the link from it and the host's own tenant slug. Its
//! answers are cached for [`HOST_TTL`] too.

use crate::cache::LruTtlMap;
use crate::invalidations::Changes;
use async_trait::async_trait;
use ruum_core::apps::slugs::{self, SlugKind};
use ruum_core::{NodeId, TenantId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// How long the cache keeps an answer of the host lookup (at most 5 s, card G-1a).
pub const HOST_TTL: Duration = Duration::from_secs(3);
/// Provisional (backlog G1A-3): the most host answers the cache keeps before dropping the oldest
/// entries.
pub const HOST_CACHE_MAX: usize = 50_000;

/// The labels of an app host.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AppHost {
    pub tenant_slug: String,
    pub app_slug: String,
    /// The preview's short ID; `None` for the live app.
    pub short_id: Option<String>,
}

impl AppHost {
    /// The host name (lower case, no port).
    pub fn name(&self, apps_domain: &str) -> String {
        match &self.short_id {
            Some(s) => format!("{s}--{}.{}.{apps_domain}", self.app_slug, self.tenant_slug),
            None => format!("{}.{}.{apps_domain}", self.app_slug, self.tenant_slug),
        }
    }
}

/// The host of a request: lower case, without a port and one trailing dot. `None` for a value
/// that cannot be a host name.
pub fn normalize(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with('[') {
        return None;
    }
    let host = match raw.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return None,
        None => raw,
    };
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    if host.is_empty()
        || host.len() > 253
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return None;
    }
    Some(host)
}

fn short_id_ok(s: &str) -> bool {
    s.len() == 8
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Parses an app host of `apps_domain`. `None` for anything else: another domain, the apps domain
/// itself, a label count other than two in front of it, a label that breaks the slug rules (a
/// reserved slug, `--` in a slug, an `xn--` prefix, a `-` at an end, a wrong length), or a bad
/// short ID.
pub fn parse(raw_host: &str, apps_domain: &str) -> Option<AppHost> {
    let host = normalize(raw_host)?;
    let domain = apps_domain.trim_matches('.').to_ascii_lowercase();
    let front = host.strip_suffix(&domain)?.strip_suffix('.')?;
    let (first, tenant) = front.split_once('.')?;
    if tenant.contains('.') {
        return None;
    }
    if !slugs::is_valid(tenant, SlugKind::Tenant) {
        return None;
    }
    let (short_id, app) = match first.split_once("--") {
        Some((s, a)) => {
            if !short_id_ok(s) {
                return None;
            }
            (Some(s.to_string()), a)
        }
        None => (None, first),
    };
    if !slugs::is_valid(app, SlugKind::App) {
        return None;
    }
    Some(AppHost {
        tenant_slug: tenant.to_string(),
        app_slug: app.to_string(),
        short_id,
    })
}

/// What a host resolves to: the only values the system lookup returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub tenant_id: TenantId,
    pub app_id: NodeId,
    pub deployment_id: Uuid,
}

/// The narrow system lookup "host to app and deployment".
#[async_trait]
pub trait HostLookup: Send + Sync {
    /// The live deployment of the app (no short ID) or that ready preview; `None` for every
    /// other host.
    async fn lookup(&self, host: &AppHost) -> ruum_core::Result<Option<Resolved>>;

    /// The app slug that the "moved" page of the former address `host` links to (card
    /// ADDR-1); `None` for a preview host and every host without such a page.
    async fn moved(&self, host: &AppHost) -> ruum_core::Result<Option<String>> {
        let _ = host;
        Ok(None)
    }
}

/// The lookup through the SQL function `ruum_app_host_lookup`, as the gateway's database role.
pub struct PgHostLookup {
    pool: sqlx::PgPool,
}

impl PgHostLookup {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl HostLookup for PgHostLookup {
    async fn lookup(&self, host: &AppHost) -> ruum_core::Result<Option<Resolved>> {
        let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "select tenant_id, app_id, deployment_id from ruum_app_host_lookup($1, $2, $3)",
        )
        .bind(&host.tenant_slug)
        .bind(&host.app_slug)
        .bind(host.short_id.as_deref())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(t, a, d)| Resolved {
            tenant_id: TenantId(t),
            app_id: NodeId(a),
            deployment_id: d,
        }))
    }

    async fn moved(&self, host: &AppHost) -> ruum_core::Result<Option<String>> {
        if host.short_id.is_some() {
            return Ok(None);
        }
        let slug: Option<String> =
            sqlx::query_scalar("select app_slug from ruum_app_moved_lookup($1, $2)")
                .bind(&host.tenant_slug)
                .bind(&host.app_slug)
                .fetch_optional(&self.pool)
                .await?;
        // The answer becomes a host label: only a valid app slug is used.
        Ok(slug.filter(|s| slugs::is_valid(s, SlugKind::App)))
    }
}

/// A lookup over a map (tests and the T-6 world, which seed hosts as the core's stores would).
#[derive(Default)]
pub struct MemoryHostLookup {
    hosts: Mutex<HashMap<AppHost, Resolved>>,
    /// The "moved" pages: a former live host and the app slug its page links to (ADDR-1).
    moved: Mutex<HashMap<AppHost, String>>,
    lookups: AtomicUsize,
}

impl MemoryHostLookup {
    /// How many host lookups reached this store (tests: rate-limited floods must not reach it).
    pub fn lookups(&self) -> usize {
        self.lookups.load(Ordering::SeqCst)
    }

    pub fn set(&self, host: AppHost, to: Resolved) {
        self.hosts.lock().expect("hosts lock").insert(host, to);
    }

    pub fn remove(&self, host: &AppHost) {
        self.hosts.lock().expect("hosts lock").remove(host);
    }

    /// Shows a "moved" page at the live host `from` that links to `to_app_slug`.
    pub fn set_moved(&self, from: AppHost, to_app_slug: &str) {
        self.moved
            .lock()
            .expect("moved lock")
            .insert(from, to_app_slug.to_string());
    }

    /// Ends the "moved" page of `from`.
    pub fn remove_moved(&self, from: &AppHost) {
        self.moved.lock().expect("moved lock").remove(from);
    }

    /// Removes every host of `app`.
    pub fn remove_app(&self, app: NodeId) {
        self.hosts
            .lock()
            .expect("hosts lock")
            .retain(|_, r| r.app_id != app);
    }
}

#[async_trait]
impl HostLookup for MemoryHostLookup {
    async fn lookup(&self, host: &AppHost) -> ruum_core::Result<Option<Resolved>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(self.hosts.lock().expect("hosts lock").get(host).copied())
    }

    async fn moved(&self, host: &AppHost) -> ruum_core::Result<Option<String>> {
        if host.short_id.is_some() {
            return Ok(None);
        }
        Ok(self.moved.lock().expect("moved lock").get(host).cloned())
    }
}

/// The host lookup with a short bounded LRU cache (see the module docs; backlog G1A-3: a full
/// cache drops its oldest entries and is never emptied at once).
pub struct HostCache {
    inner: std::sync::Arc<dyn HostLookup>,
    ttl: Duration,
    entries: LruTtlMap<AppHost, Option<Resolved>>,
    /// The answers of [`HostLookup::moved`] (card ADDR-1).
    moved: LruTtlMap<AppHost, Option<String>>,
}

impl HostCache {
    pub fn new(inner: std::sync::Arc<dyn HostLookup>) -> Self {
        Self::with_ttl(inner, HOST_TTL)
    }

    pub fn with_ttl(inner: std::sync::Arc<dyn HostLookup>, ttl: Duration) -> Self {
        Self::with_ttl_and_max(inner, ttl, HOST_CACHE_MAX)
    }

    pub fn with_ttl_and_max(
        inner: std::sync::Arc<dyn HostLookup>,
        ttl: Duration,
        max: usize,
    ) -> Self {
        Self {
            inner,
            ttl: ttl.min(Duration::from_secs(5)),
            entries: LruTtlMap::new(max),
            moved: LruTtlMap::new(max),
        }
    }

    /// Returns a live cached host lookup answer without hitting the database.
    pub fn get_cached(&self, host: &AppHost) -> Option<Option<Resolved>> {
        self.entries.get(host)
    }

    /// Returns a live cached "moved" answer without hitting the database.
    pub fn get_cached_moved(&self, host: &AppHost) -> Option<Option<String>> {
        self.moved.get(host)
    }

    /// The app slug of the "moved" page of `host`, cached like [`HostCache::lookup`].
    pub async fn moved(&self, host: &AppHost) -> ruum_core::Result<Option<String>> {
        if let Some(r) = self.moved.get(host) {
            return Ok(r);
        }
        let asked = std::time::Instant::now();
        let epoch = self.moved.epoch();
        let r = self.inner.moved(host).await?;
        self.moved
            .put_checked(host.clone(), r.clone(), self.ttl, asked, epoch);
        Ok(r)
    }

    pub async fn lookup(&self, host: &AppHost) -> ruum_core::Result<Option<Resolved>> {
        if let Some(r) = self.entries.get(host) {
            return Ok(r);
        }
        let asked = std::time::Instant::now();
        let epoch = self.entries.epoch();
        let r = self.inner.lookup(host).await?;
        self.entries
            .put_checked(host.clone(), r, self.ttl, asked, epoch);
        Ok(r)
    }

    /// Forgets the answers that `changes` make wrong. "No such app" names no tenant, so those
    /// answers go by the tenant's part of the host name.
    pub(crate) fn drop_changed(&self, changes: &Arc<Changes>) {
        let c = changes.clone();
        self.entries.drop_where(move |h, r| match r {
            Some(r) => c.has_app(r.tenant_id, r.app_id),
            None => c.has_slug(&h.tenant_slug),
        });
        let c = changes.clone();
        self.moved
            .drop_where(move |h, _| c.has_slug(&h.tenant_slug));
    }

    /// Forgets every answer that names `app`.
    pub fn invalidate_app(&self, tenant: TenantId, app: NodeId) {
        self.entries
            .drop_where(move |_, r| r.is_some_and(|r| r.tenant_id == tenant && r.app_id == app));
    }

    /// Forgets every answer of `tenant_slug` (also "no such app" answers).
    pub fn invalidate_tenant_slug(&self, tenant_slug: &str) {
        let slug = tenant_slug.to_owned();
        self.entries.drop_where(move |h, _| h.tenant_slug == slug);
        let slug = tenant_slug.to_owned();
        self.moved.drop_where(move |h, _| h.tenant_slug == slug);
    }

    /// Forgets every answer.
    pub fn invalidate_all(&self) {
        self.entries.clear();
        self.moved.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "ruumapps.localhost";

    fn live(app: &str, tenant: &str) -> Option<AppHost> {
        Some(AppHost {
            tenant_slug: tenant.into(),
            app_slug: app.into(),
            short_id: None,
        })
    }

    #[test]
    fn live_and_preview_hosts_parse() {
        assert_eq!(
            parse("garden.acme.ruumapps.localhost", D),
            live("garden", "acme")
        );
        assert_eq!(
            parse("k3m9q2xa--garden.acme.ruumapps.localhost", D),
            Some(AppHost {
                tenant_slug: "acme".into(),
                app_slug: "garden".into(),
                short_id: Some("k3m9q2xa".into()),
            })
        );
        // Random workspace slugs are plain labels (decision 0008-1).
        assert_eq!(
            parse("garden.ws-7k2m9q.ruumapps.localhost", D),
            live("garden", "ws-7k2m9q")
        );
    }

    #[test]
    fn case_port_and_trailing_dot_do_not_matter() {
        for h in [
            "GARDEN.Acme.RuumApps.Localhost",
            "garden.acme.ruumapps.localhost:443",
            "garden.acme.ruumapps.localhost.",
            "garden.acme.ruumapps.localhost.:8443",
        ] {
            assert_eq!(parse(h, D), live("garden", "acme"), "{h}");
        }
        assert_eq!(
            parse("garden.acme.ruumapps.localhost", ".RuumApps.localhost."),
            live("garden", "acme")
        );
    }

    #[test]
    fn other_hosts_are_refused() {
        for h in [
            "",
            "ruumapps.localhost",
            "acme.ruumapps.localhost",
            "x.garden.acme.ruumapps.localhost",
            "garden.acme.example.com",
            "garden.acme.ruumapps.localhost.example.com",
            "garden.acmeruumapps.localhost",
            "garden.acme.ruumapps.localhost:",
            "garden.acme.ruumapps.localhost:x",
            "[::1]:443",
            "gar_den.acme.ruumapps.localhost",
            "garden.acme.ruumapps.localhost..",
            "garden..ruumapps.localhost",
        ] {
            assert_eq!(parse(h, D), None, "{h}");
        }
    }

    #[test]
    fn slug_rules_apply_to_both_labels() {
        for h in [
            // reserved slugs, as tenant and as app
            "garden.content.ruumapps.localhost",
            "garden.www.ruumapps.localhost",
            "admin.acme.ruumapps.localhost",
            "api.acme.ruumapps.localhost",
            "mta-sts.acme.ruumapps.localhost",
            // shorter than 3
            "zi.acme.ruumapps.localhost",
            "garden.ac.ruumapps.localhost",
            // `--` in a slug, `xn--`, a dash at an end
            "zinnia--app.acme.ruumapps.localhost",
            "xn--garden.acme.ruumapps.localhost",
            "garden.xn--acme.ruumapps.localhost",
            "-garden.acme.ruumapps.localhost",
            "garden-.acme.ruumapps.localhost",
            "garden.-acme.ruumapps.localhost",
            // too long: app 54, tenant 41
            &format!("{}.acme.ruumapps.localhost", "a".repeat(54)),
            &format!("garden.{}.ruumapps.localhost", "a".repeat(41)),
        ] {
            assert_eq!(parse(h, D), None, "{h}");
        }
        assert!(parse(&format!("{}.acme.ruumapps.localhost", "a".repeat(53)), D).is_some());
        assert!(parse(&format!("garden.{}.ruumapps.localhost", "a".repeat(40)), D).is_some());
    }

    #[test]
    fn short_ids_are_eight_lower_case_characters() {
        for h in [
            "k3m9q2x--garden.acme.ruumapps.localhost",
            "k3m9q2xab--garden.acme.ruumapps.localhost",
            "k3m9-2xa--garden.acme.ruumapps.localhost",
            "--garden.acme.ruumapps.localhost",
            "k3m9q2xa--.acme.ruumapps.localhost",
            "k3m9q2xa--xn--garden.acme.ruumapps.localhost",
            "k3m9q2xa--gar--den.acme.ruumapps.localhost",
            "k3m9q2xa--admin.acme.ruumapps.localhost",
        ] {
            assert_eq!(parse(h, D), None, "{h}");
        }
        // An upper-case short ID is the same host (host names ignore case).
        assert_eq!(
            parse("K3M9Q2XA--garden.acme.ruumapps.localhost", D).and_then(|h| h.short_id),
            Some("k3m9q2xa".into())
        );
    }

    #[tokio::test]
    async fn the_cache_keeps_answers_briefly_and_forgets_on_invalidation() {
        let mem = std::sync::Arc::new(MemoryHostLookup::default());
        let cache = HostCache::with_ttl(mem.clone(), Duration::from_millis(200));
        let host = parse("garden.acme.ruumapps.localhost", D).unwrap();
        let r = Resolved {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: Uuid::now_v7(),
        };
        assert_eq!(cache.lookup(&host).await.unwrap(), None);
        mem.set(host.clone(), r);
        // The cached "no" holds for the TTL ...
        assert_eq!(cache.lookup(&host).await.unwrap(), None);
        cache.invalidate_tenant_slug("acme");
        assert_eq!(cache.lookup(&host).await.unwrap(), Some(r));
        mem.remove(&host);
        assert_eq!(cache.lookup(&host).await.unwrap(), Some(r));
        cache.invalidate_app(r.tenant_id, r.app_id);
        assert_eq!(cache.lookup(&host).await.unwrap(), None);
        mem.set(host.clone(), r);
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(cache.lookup(&host).await.unwrap(), Some(r));
        // The TTL is never above 5 s.
        let long = HostCache::with_ttl(mem, Duration::from_secs(60));
        assert!(long.ttl <= Duration::from_secs(5));
    }

    #[tokio::test]
    async fn moved_answers_are_for_live_hosts_and_cached_briefly() {
        let mem = std::sync::Arc::new(MemoryHostLookup::default());
        let cache = HostCache::with_ttl(mem.clone(), Duration::from_millis(200));
        let host = parse("orchard.acme.ruumapps.localhost", D).unwrap();
        assert_eq!(cache.moved(&host).await.unwrap(), None);
        mem.set_moved(host.clone(), "grove");
        assert_eq!(cache.moved(&host).await.unwrap(), None);
        cache.invalidate_tenant_slug("acme");
        assert_eq!(cache.moved(&host).await.unwrap().as_deref(), Some("grove"));
        // A preview host of the same name never has a page.
        let preview = parse("k3m9q2xa--orchard.acme.ruumapps.localhost", D).unwrap();
        mem.set_moved(preview.clone(), "grove");
        assert_eq!(cache.moved(&preview).await.unwrap(), None);
        mem.remove_moved(&host);
        cache.invalidate_all();
        assert_eq!(cache.moved(&host).await.unwrap(), None);
    }

    /// Backlog G1A-3: a full host cache drops old entries and is never emptied at once, so a
    /// hot app host stays cached across a burst of unknown host names.
    #[tokio::test]
    async fn a_full_host_cache_drops_old_entries_and_never_clears_at_once() {
        let mem = std::sync::Arc::new(MemoryHostLookup::default());
        let cache = HostCache::with_ttl_and_max(mem.clone(), Duration::from_secs(3), 4);
        let hot = parse("garden.acme.ruumapps.localhost", D).unwrap();
        let r = Resolved {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: Uuid::now_v7(),
        };
        mem.set(hot.clone(), r);
        assert_eq!(cache.lookup(&hot).await.unwrap(), Some(r));
        assert_eq!(mem.lookups(), 1);

        // Insert 20 distinct cold hosts while keeping the hot host active.
        for i in 0..20 {
            let cold = parse(&format!("cold{i}.beta.ruumapps.localhost"), D).unwrap();
            assert_eq!(cache.lookup(&cold).await.unwrap(), None);
            assert_eq!(cache.lookup(&hot).await.unwrap(), Some(r));
        }
        // 1 for hot + 20 for cold = 21; hot was never evicted by a clear-all.
        assert_eq!(mem.lookups(), 21);
        assert_eq!(cache.entries.len(), 4);
    }

    /// Rule 4: a late host lookup started before an invalidation must not repopulate the cache.
    #[tokio::test]
    async fn late_host_lookup_from_before_invalidation_is_not_stored() {
        use tokio::sync::Notify;

        struct GatedLookup {
            entered: Notify,
            release: Notify,
            value: Mutex<Option<Resolved>>,
            calls: AtomicUsize,
        }

        #[async_trait]
        impl HostLookup for GatedLookup {
            async fn lookup(&self, _host: &AppHost) -> ruum_core::Result<Option<Resolved>> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                let v = *self.value.lock().unwrap();
                if n == 0 {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                Ok(v)
            }
        }

        let r1 = Resolved {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: Uuid::now_v7(),
        };
        let r2 = Resolved {
            deployment_id: Uuid::now_v7(),
            ..r1
        };
        let lookup = Arc::new(GatedLookup {
            entered: Notify::new(),
            release: Notify::new(),
            value: Mutex::new(Some(r1)),
            calls: AtomicUsize::new(0),
        });
        let cache = Arc::new(HostCache::new(lookup.clone()));
        let host = parse("garden.acme.ruumapps.localhost", D).unwrap();

        let cache_bg = cache.clone();
        let host_bg = host.clone();
        let inflight = tokio::spawn(async move { cache_bg.lookup(&host_bg).await.unwrap() });
        lookup.entered.notified().await;

        // A deployment switches live to r2 and invalidation arrives before inflight finishes.
        *lookup.value.lock().unwrap() = Some(r2);
        cache.invalidate_app(r1.tenant_id, r1.app_id);

        lookup.release.notify_one();
        assert_eq!(inflight.await.unwrap(), Some(r1));

        // Cache was NOT poisoned with r1; next lookup fetches r2.
        assert_eq!(cache.get_cached(&host), None);
        assert_eq!(cache.lookup(&host).await.unwrap(), Some(r2));
        assert_eq!(lookup.calls.load(Ordering::SeqCst), 2);
    }
}

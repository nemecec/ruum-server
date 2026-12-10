//! Monitoring consumes classified logs only. Fingerprint v1 hashes length-delimited
//! components (BLAKE3): classified exception type, normalized template and the first
//! three application frames in stack order. The first nibble identifies the group
//! kind (0 = error, e = publish, f = browser overflow). Deployment, environment,
//! browser, user, time, trace and substituted field values are never hash inputs.

use super::*;
use crate::issues::errors::{
    Counts, Group, MAX_NEW_GROUPS_PER_BATCH, MAX_ROUTED_PER_BATCH, Target,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use tokio::sync::{Mutex, mpsc, oneshot};

mod maps;
use maps::Maps;

pub(super) const GROUP: &str = "ruum.issue.fingerprint";
pub(super) const PUBLISH: &str = "ruum.issue.publish";
const EVENT: &str = "ruum.issue.event";
const FRAMES: &str = "ruum.issue.frames";
const USER: &str = "ruum.issue.user";
const VERSION: &str = "ruum.issue.version";
const KIND: &str = "ruum.issue.type";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Frame {
    file: String,
    line: u32,
    column: u32,
    function: Option<String>,
}

fn clean_function(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches("async ");
    (!s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.$<>[] ".contains(&b)))
    .then(|| s.into())
}

fn clean_file(s: &str) -> Option<String> {
    let path = s
        .split(['?', '#'])
        .next()?
        .trim_start_matches("webpack://")
        .trim_start_matches("file://");
    let path = if let Some((_, rest)) = path.split_once("://") {
        rest.split_once('/')?.1
    } else {
        path
    };
    let path = path.trim_start_matches('/').trim_start_matches("./");
    if path.len() > 300
        || path.is_empty()
        || path.contains(':')
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|s| matches!(s, ".." | "node_modules" | "node:internal" | "internal"))
    {
        return None;
    }
    Some(path.into())
}

fn parse_frame(s: &str, host: Option<&str>) -> Option<Frame> {
    let s = s.trim().trim_start_matches("at ").trim_end_matches(')');
    let (function, location) = s
        .rsplit_once(" (")
        .or_else(|| s.rsplit_once('@'))
        .unwrap_or(("", s));
    let (location, col) = location.rsplit_once(':')?;
    let (file, line) = location.rsplit_once(':')?;
    if let Some(authority) = file
        .strip_prefix("https://")
        .or_else(|| file.strip_prefix("http://"))
        && let Some(host) = host
        && !authority
            .split(['/', '?', '#'])
            .next()?
            .split(':')
            .next()?
            .eq_ignore_ascii_case(host)
    {
        return None;
    }
    Some(Frame {
        file: clean_file(file)?,
        line: line.parse().ok()?,
        column: col.parse().ok()?,
        function: clean_function(function),
    })
}

fn field<'a>(r: &'a StoredLog, key: &str) -> Option<&'a StoredValue> {
    attr(&r.attributes, key).or_else(|| attr(&r.fields, key))
}

fn text<'a>(r: &'a StoredLog, key: &str) -> Option<&'a str> {
    field(r, key).and_then(StoredValue::as_text)
}

fn standard_exception(s: &str) -> Option<&'static str> {
    let (name, _) = s.lines().next()?.split_once(':')?;
    [
        "Error",
        "TypeError",
        "RangeError",
        "SyntaxError",
        "ReferenceError",
        "URIError",
        "EvalError",
        "AggregateError",
    ]
    .into_iter()
    .find(|n| *n == name.trim())
}

pub(super) enum Visitor<'a> {
    Workload(Option<&'a str>),
    Browser(&'a BrowserMeta),
}

fn eligible(r: &StoredLog) -> bool {
    r.severity >= Severity::Error
        && (r.severity == Severity::Fatal
            || is_browser_log(r)
            || r.text.as_deref().and_then(standard_exception).is_some()
            || [
                "exception.type",
                "exception.stacktrace",
                "exception.message",
                "process.exit.code",
            ]
            .iter()
            .any(|k| field(r, k).is_some()))
}

// In explicit templates the field names and values are replaceable. Free text has no
// reliable boundary between prose and names: retain common diagnostic words only.
fn template(r: &StoredLog) -> String {
    let explicit = r.template.is_some();
    let input = r
        .template
        .as_deref()
        .or_else(|| text(r, "exception.message"))
        .or(r.text.as_deref())
        .unwrap_or_default();
    let mut result = Vec::new();
    let mut quote = None;
    for word in input.split_whitespace().take(128) {
        let marker = word.chars().find(|c| matches!(c, '\'' | '"' | '`'));
        let in_quote = quote.is_some() || marker.is_some();
        if let Some(q) = quote.or(marker)
            && word.chars().filter(|c| *c == q).count() % 2 == 1
        {
            quote = if quote.is_none() { Some(q) } else { None };
        }
        let literal = word.trim_matches(['.', ':', ',', '!', ';']);
        let known = matches!(
            literal.to_ascii_lowercase().as_str(),
            "a" | "an"
                | "at"
                | "cannot"
                | "could"
                | "connection"
                | "database"
                | "denied"
                | "error"
                | "expected"
                | "failed"
                | "fetch"
                | "file"
                | "find"
                | "for"
                | "found"
                | "in"
                | "invalid"
                | "is"
                | "load"
                | "missing"
                | "network"
                | "not"
                | "null"
                | "of"
                | "on"
                | "open"
                | "out"
                | "permission"
                | "property"
                | "read"
                | "reading"
                | "refused"
                | "request"
                | "resource"
                | "save"
                | "the"
                | "timed"
                | "timeout"
                | "to"
                | "token"
                | "undefined"
                | "unexpected"
                | "value"
                | "was"
                | "write"
        );
        let word = if !in_quote
            && (known
                || (explicit
                    && !literal.is_empty()
                    && literal.len() <= 64
                    && literal.bytes().all(|b| b.is_ascii_alphabetic())))
        {
            literal
        } else {
            "{}"
        };
        if word != "{}" || result.last() != Some(&"{}") {
            result.push(word);
        }
    }
    result.join(" ").chars().take(1000).collect()
}

fn fingerprint(kind: &str, template: &str, frames: &[Frame]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"ruum.issue.v1");
    let mut part = |s: &str| {
        hash.update(&(s.len() as u64).to_be_bytes());
        hash.update(s.as_bytes());
    };
    part(kind);
    part(template);
    for f in frames.iter().take(3) {
        part(&f.file);
        part(&f.line.to_string());
        part(&f.column.to_string());
        part(f.function.as_deref().unwrap_or(""));
    }
    format!("0{}", &hash.finalize().to_hex().as_str()[..31])
}

/// Metadata cached only for immutable deployment IDs. Loading an archive is serialized
/// and at most [`DEPLOYMENT_CACHE`] decoded map sets are kept across tenants (each at most
/// 2 MiB of map text and 64,000 segments).
const DEPLOYMENT_CACHE: usize = 32;
/// The most cached deployments of one tenant.
const TENANT_CACHE: usize = 4;
/// The longest wait for the archive slot; then the batch goes on with unmapped frames.
const ARCHIVE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// One archive read per tenant per interval (on one replica).
const ARCHIVE_READ_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
/// How long a failed source map read is remembered before the next batch tries again.
const FAILED_MAP_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
struct Deployment {
    maps: Maps,
    published: Option<OffsetDateTime>,
    version: Option<Uuid>,
}
/// Cached deployments, oldest first; a failed map read has an expiry.
type DeploymentCache = VecDeque<(SourceIdentity, Arc<Deployment>, Option<std::time::Instant>)>;
/// Queue length of one counter worker (messages).
const COUNTER_QUEUE: usize = 64;
/// Counter worker shards (by tenant).
const COUNTER_WORKERS: usize = 8;
/// The most group and user entries one flush merges (and one request message holds).
const FLUSH_ENTRIES: usize = 1024;
/// The longest wait for counter queue space before a batch is stored.
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// The longest wait of an ingest for its counts to be flushed.
const ACK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
type Rows = HashMap<(TenantId, NodeId), Counts>;
struct Message(Rows, oneshot::Sender<bool>);

pub(super) struct Monitor {
    #[cfg(test)]
    pub(super) flushes: Arc<std::sync::atomic::AtomicUsize>,
    archive_slot: Arc<tokio::sync::Semaphore>,
    deployments: Mutex<DeploymentCache>,
    archive_reads: Mutex<HashMap<TenantId, std::time::Instant>>,
    /// Counter workers, one per tenant shard, so one tenant's flushes cannot hold every other
    /// tenant behind them (Kimi review 1, finding 2).
    senders: Vec<tokio::sync::OnceCell<mpsc::Sender<Message>>>,
}

impl Monitor {
    pub(super) fn new() -> Self {
        Self {
            #[cfg(test)]
            flushes: Default::default(),
            archive_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            deployments: Mutex::new(VecDeque::new()),
            archive_reads: Mutex::new(HashMap::new()),
            senders: (0..COUNTER_WORKERS).map(|_| Default::default()).collect(),
        }
    }

    fn cached(cache: &DeploymentCache, id: &SourceIdentity) -> Option<Arc<Deployment>> {
        cache
            .iter()
            .find(|(s, _, until)| s == id && until.is_none_or(|u| std::time::Instant::now() < u))
            .map(|(_, d, _)| d.clone())
    }

    async fn deployment(
        &self,
        services: &crate::Services,
        id: &SourceIdentity,
    ) -> Result<Arc<Deployment>> {
        // The cache lock is never held across a store or archive read, so one slow archive
        // does not stall the error path of apps whose maps are cached.
        if let Some(d) = Self::cached(&*self.deployments.lock().await, id) {
            return Ok(d);
        }
        let Some(d) = services
            .apps
            .store()
            .get_deployment(id.tenant, id.app, id.deployment)
            .await?
        else {
            let data = Deployment {
                maps: Maps::default(),
                published: None,
                version: None,
            };
            return Ok(self.remember(id, data, None).await);
        };
        let plain = |maps| Deployment {
            maps,
            published: d.published_at,
            version: d.version_id.map(|v| v.0),
        };
        let declares_maps = d
            .manifest
            .as_ref()
            .is_some_and(|m| m.pointer("/telemetry/source_maps").is_some());
        if !declares_maps {
            return Ok(self.remember(id, plain(Maps::default()), None).await);
        }
        // One archive read at a time; a waiter checks the cache again after it gets the slot,
        // so concurrent cold batches of one deployment read its archive once (Kimi review 1,
        // finding 3). The wait is bounded and each tenant reads at most one archive per
        // ARCHIVE_READ_INTERVAL, so a tenant cycling deployments cannot keep the slot from
        // others (Kimi re-check 2, finding 4); a skipped read leaves the frames unmapped and
        // is not cached.
        let slot = tokio::time::timeout(ARCHIVE_WAIT, self.archive_slot.clone().acquire_owned())
            .await
            .ok()
            .and_then(Result::ok);
        if let Some(d) = Self::cached(&*self.deployments.lock().await, id) {
            return Ok(d);
        }
        let slot = match slot {
            Some(slot) if self.may_read_archive(id.tenant).await => slot,
            _ => {
                tracing::debug!(tenant = %id.tenant, app = %id.app,
                    "source map read skipped (busy or rate limited)");
                return Ok(Arc::new(plain(Maps::default())));
            }
        };
        // A map that cannot be read leaves the frames as they are: the errors are still stored
        // and counted (never dropped for a map). The failure is cached for FAILED_MAP_RETRY, so
        // a broken archive or blob store is not read per batch.
        let (maps, until) = match Maps::load(services, &d, slot).await {
            Ok(maps) => (maps, None),
            Err(e) => {
                tracing::warn!(tenant = %id.tenant, app = %id.app, error = %e,
                    "source maps of a deployment could not be read");
                (
                    Maps::default(),
                    Some(std::time::Instant::now() + FAILED_MAP_RETRY),
                )
            }
        };
        Ok(self.remember(id, plain(maps), until).await)
    }

    /// Caches a deployment: at most [`TENANT_CACHE`] entries per tenant (its oldest goes
    /// first), so one tenant's turnover never evicts the others' maps or failure entries.
    async fn remember(
        &self,
        id: &SourceIdentity,
        data: Deployment,
        until: Option<std::time::Instant>,
    ) -> Arc<Deployment> {
        let data = Arc::new(data);
        let mut cache = self.deployments.lock().await;
        cache.retain(|(s, _, _)| s != id);
        if cache
            .iter()
            .filter(|(s, _, _)| s.tenant == id.tenant)
            .count()
            >= TENANT_CACHE
            && let Some(i) = cache.iter().position(|(s, _, _)| s.tenant == id.tenant)
        {
            cache.remove(i);
        }
        cache.push_back((*id, data.clone(), until));
        if cache.len() > DEPLOYMENT_CACHE {
            cache.pop_front();
        }
        data
    }

    async fn may_read_archive(&self, tenant: TenantId) -> bool {
        let now = std::time::Instant::now();
        let mut reads = self.archive_reads.lock().await;
        if reads.len() > 1024 {
            reads.retain(|_, at| now.duration_since(*at) < ARCHIVE_READ_INTERVAL);
        }
        match reads.get(&tenant) {
            Some(at) if now.duration_since(*at) < ARCHIVE_READ_INTERVAL => false,
            _ => {
                reads.insert(tenant, now);
                true
            }
        }
    }

    pub(super) async fn prepare(
        &self,
        services: &crate::Services,
        id: &SourceIdentity,
        logs: &mut [StoredLog],
        matcher: &secrets::SecretMatcher,
        privacy: &HmacPseudonymizer,
        visitor: Visitor<'_>,
    ) -> Result<Rows> {
        let mut rows = Rows::new();
        if !logs.iter().any(eligible) {
            return Ok(rows);
        }
        let (subject, app_host) = match visitor {
            Visitor::Workload(user) => (user, None),
            Visitor::Browser(meta) => (Some(meta.user.as_str()), meta.app_host.as_deref()),
        };
        let dep = self.deployment(services, id).await?;
        let mut targets: HashMap<String, Target> = HashMap::new();
        let received = crate::now();
        let mut guards = None;
        let mut created = 0;
        let mut parents = crate::issues::errors::Parents::new();
        let mut more: Option<Target> = None;
        for r in logs.iter_mut().filter(|r| eligible(r)) {
            // Error.name of a standard JS error often arrives only in the first stack line.
            let exception = text(r, "exception.stacktrace")
                .and_then(standard_exception)
                .or_else(|| r.text.as_deref().and_then(standard_exception));
            let mut mapped = false;
            let frames: Vec<_> = text(r, "exception.stacktrace")
                .unwrap_or("")
                .lines()
                .filter_map(|line| parse_frame(line, app_host))
                .take(16)
                .filter_map(|f| {
                    let mut f = match dep.maps.resolve(&f) {
                        Some(source) => {
                            mapped = true;
                            source
                        }
                        None => f,
                    };
                    if matcher.contains(&f.file) {
                        return None;
                    }
                    f.file = scrub::scrub(&f.file, privacy).0;
                    f.function = f
                        .function
                        .filter(|name| !matcher.contains(name))
                        .map(|name| scrub::scrub(&name, privacy).0);
                    if matcher.contains(&f.file)
                        || f.function.as_ref().is_some_and(|n| matcher.contains(n))
                    {
                        return None;
                    }
                    Some(f)
                })
                .collect();
            if mapped {
                let stack = frames
                    .iter()
                    .map(|f| {
                        format!(
                            "at {} ({}:{}:{})",
                            f.function.as_deref().unwrap_or("<anonymous>"),
                            f.file,
                            f.line,
                            f.column
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let stack = matcher.redact(&stack).unwrap_or(stack);
                for a in r.attributes.iter_mut().chain(&mut r.fields) {
                    if a.key == "exception.stacktrace" && a.value.as_text().is_some() {
                        a.value = StoredValue::Text(stack.clone());
                    }
                }
            }
            r.attributes.push(StoredAttribute::text(
                FRAMES,
                serde_json::to_string(&frames)
                    .map_err(|_| crate::Error::Internal("cannot encode error frames".into()))?,
            ));
            if id.environment != Environment::Live {
                continue;
            }
            let default = exception.or_else(|| text(r, ATTR_BROWSER_KIND)).unwrap_or(
                if r.severity == Severity::Fatal || field(r, "process.exit.code").is_some() {
                    "Crash"
                } else {
                    "Exception"
                },
            );
            let kind = field(r, "exception.type")
                .and_then(StoredValue::match_text)
                .unwrap_or_else(|| default.to_owned());
            let display: String = text(r, "exception.type")
                .unwrap_or(default)
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect();
            let display = if display.trim().is_empty() {
                "Exception"
            } else {
                display.trim()
            };
            let normalized = template(r);
            let normalized = matcher.redact(&normalized).unwrap_or(normalized);
            let display = matcher
                .redact(display)
                .unwrap_or_else(|| display.to_owned());
            let display = display.as_str();
            let fp = fingerprint(&kind, &normalized, &frames);
            if !targets.contains_key(&fp) {
                if guards.is_none() {
                    guards = Some(
                        services
                            .issues
                            .store()
                            .lock_error_groups(id.tenant, id.app)
                            .await?,
                    );
                }
                let title = if normalized.is_empty() || normalized == "{}" {
                    display.to_owned()
                } else {
                    format!(
                        "{display}: {}",
                        normalized.chars().take(150).collect::<String>()
                    )
                };
                let title = matcher.redact(&title).unwrap_or(title);
                let group = Group {
                    fp: &fp,
                    kind: display,
                    title: &title,
                    template: &normalized,
                    location: frames.first().map(|f| format!("{}:{}", f.file, f.line)),
                    browser: is_browser_log(r),
                };
                let target = if targets.len() >= MAX_ROUTED_PER_BATCH {
                    match &more {
                        Some(t) => Target {
                            node: t.node,
                            created: false,
                            fingerprint: t.fingerprint.clone(),
                            publish: None,
                        },
                        None => {
                            let t = services
                                .issues
                                .more_errors(services, id, received, &mut parents)
                                .await?;
                            more = Some(Target {
                                node: t.node,
                                created: false,
                                fingerprint: t.fingerprint.clone(),
                                publish: None,
                            });
                            t
                        }
                    }
                } else {
                    services
                        .issues
                        .route_error(
                            services,
                            id,
                            &group,
                            received,
                            dep.published,
                            created < MAX_NEW_GROUPS_PER_BATCH,
                            &mut parents,
                        )
                        .await?
                };
                created += usize::from(target.created);
                targets.insert(fp.clone(), target);
            }
            let target = &targets[&fp];
            let user = subject
                .or_else(|| text(r, ATTR_USER))
                .filter(|u| raw_copy::check_subject(u).is_ok() && !matcher.contains(u))
                .map(|u| privacy.pseudonym(&SqlValue::Text(u)).id().to_owned());
            r.attributes
                .push(StoredAttribute::text(KIND, display.to_owned()));
            if let Some(version) = dep.version {
                r.attributes
                    .push(StoredAttribute::text(VERSION, version.to_string()));
            }
            if let Some(user) = &user {
                r.attributes.push(StoredAttribute::text(USER, user.clone()));
            }
            r.attributes
                .push(StoredAttribute::text(GROUP, target.fingerprint.clone()));
            if let Some(group) = &target.publish {
                r.attributes
                    .push(StoredAttribute::text(PUBLISH, group.clone()));
            }
            r.attributes
                .push(StoredAttribute::text(EVENT, Uuid::now_v7().to_string()));
            let counts = Counts {
                n: 1,
                hours: BTreeMap::from([(r.time.unix_timestamp().div_euclid(3600), 1)]),
                first: r.time,
                last: r.time,
                version: dep.version,
                users: user.into_iter().collect::<BTreeSet<_>>(),
            };
            add(&mut rows, (id.tenant, target.node), counts);
        }
        Ok(rows)
    }

    async fn sender(&self, services: &crate::Services, tenant: TenantId) -> &mpsc::Sender<Message> {
        let shard = tenant.0.as_u128() as usize % self.senders.len();
        self.senders[shard]
            .get_or_init(|| async {
                let (tx, rx) = mpsc::channel(COUNTER_QUEUE);
                tokio::spawn(count_worker(
                    services.issues.store().clone(),
                    rx,
                    #[cfg(test)]
                    self.flushes.clone(),
                ));
                tx
            })
            .await
    }

    /// Stores the batch, then hands its counts to the tenant's counter worker.
    ///
    /// The counts are statistics next to the stored records, not records: once the records are
    /// stored, a count that cannot be written is logged and dropped, never retried through a
    /// failed ingest (a retried batch would count its other groups twice; Kimi re-check 2,
    /// finding 3). Every wait is bounded: queue space is reserved before storage (busy: `503`,
    /// nothing stored), and the caller waits at most [`ACK_WAIT`] for the flush.
    pub(super) async fn write(
        &self,
        services: &crate::Services,
        store: &dyn TelemetryStore,
        source: &SourceIdentity,
        batch: ClassifiedBatch,
        rows: Rows,
    ) -> Result<()> {
        if rows.is_empty() {
            return store.write(source, batch).await;
        }
        let mut chunks = chunk(rows);
        // At most 2 entries per record and 10,000 records per batch give 20 chunks; more are
        // merged into the last one rather than refused.
        while chunks.len() > COUNTER_QUEUE {
            let extra = chunks.pop().expect("more than one chunk");
            let last = chunks.last_mut().expect("one chunk");
            for (key, counts) in extra {
                add(last, key, counts);
            }
        }
        let sender = self.sender(services, source.tenant).await;
        // Queue space for every chunk before storage; once write succeeds, submitting the
        // counts has no cancellation point.
        let permits = tokio::time::timeout(QUEUE_WAIT, sender.reserve_many(chunks.len()))
            .await
            .map_err(|_| counts_busy())?
            .map_err(|_| worker_stopped())?;
        store.write(source, batch).await?;
        let mut acks = Vec::with_capacity(chunks.len());
        for (permit, rows) in permits.zip(chunks) {
            let (reply, result) = oneshot::channel();
            permit.send(Message(rows, reply));
            acks.push(result);
        }
        match tokio::time::timeout(ACK_WAIT, futures::future::join_all(acks)).await {
            Ok(results) if results.iter().all(|r| matches!(r, Ok(true))) => {}
            Ok(_) => tracing::warn!(tenant = %source.tenant, app = %source.app,
                "monitoring counts of a stored batch were not written"),
            Err(_) => tracing::warn!(tenant = %source.tenant, app = %source.app,
                "monitoring counts of a stored batch are still queued"),
        }
        Ok(())
    }
}

/// Splits counts into messages of at most [`FLUSH_ENTRIES`] group and user entries, so one
/// request never makes one flush larger than that (Kimi re-check 2, finding 2). A single group
/// with more users is split by users.
fn chunk(rows: Rows) -> Vec<Rows> {
    let mut out = vec![Rows::new()];
    let mut size = 0;
    for (key, mut counts) in rows {
        loop {
            let room = FLUSH_ENTRIES.saturating_sub(size);
            if room < 2 {
                out.push(Rows::new());
                size = 0;
                continue;
            }
            if counts.users.len() < room {
                size += 1 + counts.users.len();
                add(out.last_mut().expect("one chunk"), key, counts);
                break;
            }
            // The first part takes the occurrences and times; the rest carries users only.
            let rest: BTreeSet<String> = counts.users.split_off(
                &counts
                    .users
                    .iter()
                    .nth(room - 1)
                    .cloned()
                    .expect("more users than room"),
            );
            size += 1 + counts.users.len();
            let users_only = Counts {
                n: 0,
                first: counts.first,
                last: counts.last,
                version: counts.version,
                users: rest,
                hours: Default::default(),
            };
            add(out.last_mut().expect("one chunk"), key, counts);
            counts = users_only;
        }
    }
    out.retain(|r| !r.is_empty());
    out
}

fn counts_busy() -> crate::Error {
    crate::Error::api(
        crate::ErrorCode::Unavailable,
        "error monitoring is busy; try again",
    )
}

fn worker_stopped() -> crate::Error {
    crate::Error::Internal("monitoring counter worker stopped".into())
}

fn add(rows: &mut Rows, key: (TenantId, NodeId), count: Counts) {
    match rows.entry(key) {
        std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().merge(count),
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(count);
        }
    }
}

async fn count_worker(
    store: Arc<dyn crate::issues::store::IssueStore>,
    mut rx: mpsc::Receiver<Message>,
    #[cfg(test)] flushes: Arc<std::sync::atomic::AtomicUsize>,
) {
    let writer = Uuid::now_v7();
    let mut pending: Option<Message> = None;
    loop {
        let first = match pending.take() {
            Some(m) => m,
            None => match rx.recv().await {
                Some(m) => m,
                None => break,
            },
        };
        let mut rows = Rows::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut message = first;
        let mut replies = Vec::new();
        let mut size = 0;
        loop {
            let entries: usize = message.0.values().map(|b| 1 + b.users.len()).sum();
            if !replies.is_empty() && size + entries > FLUSH_ENTRIES {
                pending = Some(message);
                break;
            }
            let Message(batch, reply) = message;
            replies.push((reply, batch.keys().copied().collect::<Vec<_>>()));
            size += entries;
            for (key, b) in batch {
                add(&mut rows, key, b);
            }
            if size >= FLUSH_ENTRIES || tokio::time::Instant::now() >= deadline {
                break;
            }
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(m)) => message = m,
                _ => break,
            }
        }
        let mut failed = BTreeSet::new();
        tracing::debug!(
            counter_transactions = rows.len(),
            occurrences = rows.values().map(|b| b.n).sum::<i64>(),
            requests = replies.len(),
            "flushing monitoring counts"
        );
        for ((tenant, node), counts) in rows {
            let batch_id = Uuid::now_v7();
            for attempt in 1..=3 {
                #[cfg(test)]
                flushes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                match store
                    .count_errors(tenant, node, writer, batch_id, &counts)
                    .await
                {
                    Ok(()) => break,
                    Err(_) => {
                        tracing::warn!(%tenant, %node, "monitoring count flush failed");
                        if attempt == 3 {
                            failed.insert((tenant, node));
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
            }
        }
        for (reply, groups) in replies {
            let _ = reply.send(groups.iter().all(|key| !failed.contains(key)));
        }
    }
}

/// Only the classified telemetry store is available to this reader. The response is
/// projected field by field, so private record locators and envelopes cannot enter it.
pub struct EventReader {
    store: Arc<dyn TelemetryStore>,
}

impl EventReader {
    pub fn new(store: Arc<dyn TelemetryStore>) -> Self {
        Self { store }
    }
}

#[derive(Serialize, Deserialize)]
struct EventCursor {
    tenant: TenantId,
    app: NodeId,
    fp: String,
    nanos: i128,
    skip: usize,
}

#[async_trait]
impl crate::issues::events::IssueEvents for EventReader {
    async fn occurrences(
        &self,
        tenant: TenantId,
        app: NodeId,
        fp: &str,
        page: crate::paging::PageRequest,
    ) -> Result<crate::paging::Page<Value>> {
        let now = crate::now() + time::Duration::minutes(1);
        let since = now - query::DEFAULT_LOG_WINDOW;
        let invalid =
            || crate::Error::api(crate::ErrorCode::BadRequest, "invalid issue events cursor");
        let (to, skip) = match page.cursor.as_ref() {
            None => (now, 0),
            Some(c) => {
                let c: EventCursor = query::decode_json(c)?;
                if c.tenant != tenant || c.app != app || c.fp != fp || c.skip > lgtm::MAX_READ {
                    return Err(invalid());
                }
                let end = c.nanos.checked_add(1).ok_or_else(invalid)?;
                let to = OffsetDateTime::from_unix_timestamp_nanos(end).map_err(|_| invalid())?;
                (to.min(now), c.skip)
            }
        };
        if to <= since {
            return Ok(crate::paging::Page::empty());
        }
        let limit = page.limit() as usize;
        let key = if fp.starts_with('e') { PUBLISH } else { GROUP };
        let filter = TelemetryFilter {
            signal: Some(Signal::Logs),
            app: Some(app),
            environment: Some(Environment::Live),
            from: Some(since),
            to: Some(to),
            limit: Some((limit + 1 + skip).min(lgtm::MAX_READ)),
            fields: vec![FieldEquals {
                key: key.into(),
                value: fp.into(),
            }],
            newest: true,
            ..Default::default()
        };
        let mut read = self.store.read(tenant, &filter).await?.logs;
        // The store returns chronological order. Keep the extra identity check on both backends.
        read.reverse();
        let mut skipped = 0;
        read.retain(|r| {
            if r.source.tenant != tenant
                || r.source.app != app
                || r.source.environment != Environment::Live
                || text(r, key) != Some(fp)
                || text(r, EVENT)
                    .and_then(|v| Uuid::parse_str(v).ok())
                    .is_none()
            {
                return false;
            }
            if r.time.unix_timestamp_nanos() + 1 == to.unix_timestamp_nanos() && skipped < skip {
                skipped += 1;
                return false;
            }
            true
        });
        let more = read.len() > limit;
        read.truncate(limit);
        let next_cursor = read.last().filter(|_| more).map(|last| {
            let nanos = last.time.unix_timestamp_nanos();
            let skip = read.iter().filter(|r| r.time == last.time).count()
                + if nanos + 1 == to.unix_timestamp_nanos() {
                    skipped
                } else {
                    0
                };
            query::encode_json(&EventCursor {
                tenant,
                app,
                fp: fp.into(),
                nanos,
                skip,
            })
        });
        let items = read.iter().map(|r| {
            let view = query::log_view(r);
            let frames: Vec<Frame> = text(r, FRAMES).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
            json!({
                "id": text(r, EVENT), "at": r.time.format(&time::format_description::well_known::Rfc3339).ok(),
                "deployment_id": r.source.deployment, "app_version": text(r, VERSION),
                "route": view.route, "browser": text(r,"browser.name").or_else(|| text(r,"user_agent.original")),
                "user": text(r, USER).and_then(Pseudonym::parse), "trace_id": view.trace_id,
                "error": { "type": text(r,KIND).unwrap_or("Exception"), "message": view.message, "frames": frames }
            })
        }).collect();
        Ok(crate::paging::Page { items, next_cursor })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_uses_the_type_template_and_first_three_application_frames() {
        let mut frames = vec![parse_frame("at save (src/save.ts:9:3)", None).unwrap(); 4];
        let first = fingerprint("Error", "Cannot save {}", &frames);
        frames[3].line += 10;
        assert_eq!(fingerprint("Error", "Cannot save {}", &frames), first);
        assert_ne!(fingerprint("OtherError", "Cannot save {}", &frames), first);
        assert_ne!(fingerprint("Error", "Cannot read {}", &frames), first);
        frames[0].line += 1;
        assert_ne!(fingerprint("Error", "Cannot save {}", &frames), first);
        assert!(parse_frame("at callback (node:internal/task:3:2)", None).is_none());
        assert!(parse_frame("at read (/app/node_modules/vendor/lib.js:12:3)", None).is_none());
    }

    /// Kimi re-check 2, finding 2: a request's counts are split so no message passes
    /// FLUSH_ENTRIES, and the split keeps every occurrence and every user.
    #[test]
    fn counts_are_split_into_bounded_messages() {
        let tenant = TenantId::new();
        let now = crate::now();
        let mut rows = Rows::new();
        for g in 0..1500 {
            let users = if g == 0 { 3000 } else { 1 };
            rows.insert(
                (tenant, NodeId::new()),
                Counts {
                    n: 2,
                    first: now,
                    last: now,
                    version: None,
                    users: (0..users).map(|u| format!("p_{g}_{u}")).collect(),
                    hours: BTreeMap::from([(now.unix_timestamp().div_euclid(3600), 2)]),
                },
            );
        }
        let chunks = chunk(rows);
        let entries = |r: &Rows| r.values().map(|c| 1 + c.users.len()).sum::<usize>();
        assert!(chunks.iter().all(|c| entries(c) <= FLUSH_ENTRIES));
        let n: i64 = chunks.iter().flat_map(|c| c.values()).map(|c| c.n).sum();
        assert_eq!(n, 3000);
        let users: usize = chunks
            .iter()
            .flat_map(|c| c.values())
            .map(|c| c.users.len())
            .sum();
        assert_eq!(users, 3000 + 1499);
    }
}

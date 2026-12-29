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
/// Set on a record whose deployment declares source maps that were not read for this batch:
/// its frames may be minified, so its fingerprint is not used to open a group (review of
/// O-3a, finding 4).
pub(super) const UNMAPPED: &str = "ruum.issue.unmapped";
const VERSION: &str = "ruum.issue.version";
const KIND: &str = "ruum.issue.type";
/// The coarse browser family of a browser record: written by the core after classification,
/// only from the gateway's request envelope and only a value of [`BROWSER_FAMILIES`] (review
/// of O-3a, finding 5). A page cannot set it (`ruum.*` attributes of records are dropped).
pub(super) const BROWSER: &str = "ruum.browser.name";
/// The browser families the gateway derives from the User-Agent.
pub(super) const BROWSER_FAMILIES: [&str; 4] = ["Chrome", "Firefox", "Safari", "Edge"];

/// The allow-listed family, or `None`.
pub(super) fn browser_family(name: Option<&str>) -> Option<&'static str> {
    let name = name?;
    BROWSER_FAMILIES.into_iter().find(|f| *f == name)
}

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

/// The type of an error in one form for every field class: its pseudonym (the same key as
/// the classifier's), so a readable and a pseudonymized type give the same fingerprint.
fn canonical(v: &StoredValue, privacy: &HmacPseudonymizer) -> Option<String> {
    let p = match v {
        StoredValue::Text(s) => classify::person_pseudonym(privacy, &AttrValue::Str(s.clone())),
        StoredValue::Int(i) => classify::person_pseudonym(privacy, &AttrValue::Int(*i)),
        StoredValue::Float(f) => classify::person_pseudonym(privacy, &AttrValue::Float(*f)),
        StoredValue::Bool(b) => classify::person_pseudonym(privacy, &AttrValue::Bool(*b)),
        StoredValue::Pseudonym(p) => return Some(p.id().to_owned()),
        StoredValue::Hidden(_) => return None,
    };
    Some(p.id().to_owned())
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
/// The most cached deployments of one tenant in one environment: previews (frequent during
/// agent work) never evict the live maps of their tenant.
const TENANT_CACHE: usize = 4;
/// The longest wait for the archive slot; then the batch goes on with unmapped frames.
const ARCHIVE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// One archive read per tenant and environment per interval (on one replica).
const ARCHIVE_READ_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
/// How long a failed source map read is remembered before the next batch tries again.
const FAILED_MAP_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
struct Deployment {
    maps: Maps,
    /// The deployment declares source maps, but they were not read (busy slot, read rate or
    /// a failed read): frames may be minified.
    maps_missing: bool,
    published: Option<OffsetDateTime>,
    version: Option<Uuid>,
}
/// Cached deployments, oldest first; a failed map read has an expiry.
type DeploymentCache = VecDeque<(SourceIdentity, Arc<Deployment>, Option<std::time::Instant>)>;
/// Queue length of one tenant's counter worker (messages).
const COUNTER_QUEUE: usize = 64;
/// Counter transactions that run at once on one replica (all tenants; a fair FIFO queue).
const FLUSH_SLOTS: usize = 8;
/// A tenant's counter worker stops after this long without counts.
const WORKER_IDLE: std::time::Duration = std::time::Duration::from_secs(30);
/// The most group and user entries one flush merges (and one request message holds).
const FLUSH_ENTRIES: usize = 1024;
/// The longest wait for counter queue space before a batch is stored.
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// The longest wait of an ingest for its counts to be flushed.
const ACK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
type Rows = HashMap<(TenantId, NodeId), Counts>;
struct Message(Rows, oneshot::Sender<bool>);
/// The live counter worker of each tenant (its generation and queue).
type Workers = std::sync::Mutex<HashMap<TenantId, (u64, mpsc::Sender<Message>)>>;

/// Queue space of one batch, reserved before its errors are routed (see [`Monitor::reserve`]).
pub(super) struct Reserved(Vec<mpsc::OwnedPermit<Message>>);

/// Whether a batch may file under a group ([`Monitor::admit`]).
enum Admit {
    /// The lock is held, or the group is known and needs none.
    Held,
    TimedOut,
}

pub(super) struct Monitor {
    #[cfg(test)]
    pub(super) flushes: Arc<std::sync::atomic::AtomicUsize>,
    /// Batches that took an app's admission lock.
    #[cfg(test)]
    pub(super) admissions: std::sync::atomic::AtomicUsize,
    archive_slot: Arc<tokio::sync::Semaphore>,
    deployments: Mutex<DeploymentCache>,
    archive_reads: Mutex<HashMap<(TenantId, Environment), std::time::Instant>>,
    /// One counter worker and queue per tenant (started on demand, stopped when idle), so a
    /// tenant that fills its queue waits only for itself; the workers share [`FLUSH_SLOTS`]
    /// in FIFO order and each holds at most one (Kimi review 1, finding 2; Kimi re-check 4,
    /// finding 2).
    workers: Arc<Workers>,
    generation: std::sync::atomic::AtomicU64,
    flush_slots: Arc<tokio::sync::Semaphore>,
}

impl Monitor {
    pub(super) fn new() -> Self {
        Self {
            #[cfg(test)]
            flushes: Default::default(),
            #[cfg(test)]
            admissions: Default::default(),
            archive_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            deployments: Mutex::new(VecDeque::new()),
            archive_reads: Mutex::new(HashMap::new()),
            workers: Default::default(),
            generation: Default::default(),
            flush_slots: Arc::new(tokio::sync::Semaphore::new(FLUSH_SLOTS)),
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
                maps_missing: false,
                published: None,
                version: None,
            };
            return Ok(self.remember(id, data, None).await);
        };
        let plain = |maps, maps_missing| Deployment {
            maps,
            maps_missing,
            published: d.published_at,
            version: d.version_id.map(|v| v.0),
        };
        let declares_maps = d
            .manifest
            .as_ref()
            .is_some_and(|m| m.pointer("/telemetry/source_maps").is_some());
        if !declares_maps {
            return Ok(self.remember(id, plain(Maps::default(), false), None).await);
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
            Some(slot) if self.may_read_archive(id).await => slot,
            _ => {
                tracing::debug!(tenant = %id.tenant, app = %id.app,
                    "source map read skipped (busy or rate limited)");
                return Ok(Arc::new(plain(Maps::default(), true)));
            }
        };
        // A map that cannot be read leaves the frames as they are: the errors are still stored
        // and counted (never dropped for a map). The failure is cached for FAILED_MAP_RETRY, so
        // a broken archive or blob store is not read per batch.
        let (maps, missing, until) = match Maps::load(services, &d, slot).await {
            Ok(maps) => (maps, false, None),
            Err(e) => {
                tracing::warn!(tenant = %id.tenant, app = %id.app, error = %e,
                    "source maps of a deployment could not be read");
                (
                    Maps::default(),
                    true,
                    Some(std::time::Instant::now() + FAILED_MAP_RETRY),
                )
            }
        };
        Ok(self.remember(id, plain(maps, missing), until).await)
    }

    /// Caches a deployment: at most [`TENANT_CACHE`] entries per tenant and environment (its
    /// oldest goes first), so one tenant's turnover never evicts the others' maps or failure
    /// entries, and a tenant's previews never evict its live maps.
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
            .filter(|(s, _, _)| s.tenant == id.tenant && s.environment == id.environment)
            .count()
            >= TENANT_CACHE
            && let Some(i) = cache
                .iter()
                .position(|(s, _, _)| s.tenant == id.tenant && s.environment == id.environment)
        {
            cache.remove(i);
        }
        cache.push_back((*id, data.clone(), until));
        if cache.len() > DEPLOYMENT_CACHE {
            cache.pop_front();
        }
        data
    }

    async fn may_read_archive(&self, id: &SourceIdentity) -> bool {
        let key = (id.tenant, id.environment);
        let now = std::time::Instant::now();
        let mut reads = self.archive_reads.lock().await;
        if reads.len() > 1024 {
            reads.retain(|_, at| now.duration_since(*at) < ARCHIVE_READ_INTERVAL);
        }
        match reads.get(&key) {
            Some(at) if now.duration_since(*at) < ARCHIVE_READ_INTERVAL => false,
            _ => {
                reads.insert(key, now);
                true
            }
        }
    }

    /// Finds or makes the issue of each error of a batch and marks its records.
    ///
    /// It fails only before its first write. From the first try to make, reopen or move an issue (or
    /// to take a place for a browser error) on, a failure stops the routing instead (backlog T-589):
    /// that write may be stored, whatever its answer is. The errors that this batch did not route
    /// yet are stored with [`UNMAPPED`], as after an admission timeout. That includes the errors of
    /// an issue that exists already, and the issue does not count them. A later batch looks for the
    /// issues again. So the sender sees a success and does not send the batch again, and the batch
    /// is charged once.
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
        // Fingerprints without a group (unmapped frames, a timed-out admission, a failed routing), and
        // their records.
        let mut unrouted: BTreeSet<String> = BTreeSet::new();
        let mut skipped = 0usize;
        let mut admission_timed_out = false;
        let mut admission_skipped = 0usize;
        // The hour's overflow issue was looked for without success and cannot be made now.
        let mut no_overflow = false;
        // A write was tried and may be stored: from here on the batch is no longer refused.
        let mut wrote = false;
        // The routing failed after such a write: no other error of the batch looks for a group.
        let mut stopped = false;
        let mut stopped_skipped = 0usize;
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
            // One form for both classes of the type (Kimi re-check 4, finding 4): a readable type
            // hashes as its pseudonym, so confirming the field `normal` keeps its groups.
            let kind = field(r, "exception.type")
                .and_then(|v| canonical(v, privacy))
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
            // Maps declared but not read: the frames may be minified, so this fingerprint may
            // differ from the mapped one. It counts under a group that already has it, and
            // never opens one (review of O-3a, finding 4).
            let unmapped = dep.maps_missing && !frames.is_empty();
            if !targets.contains_key(&fp) && !unrouted.contains(&fp) {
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
                // Each fingerprint of the batch counts, also one that found no group: a batch
                // looks for at most this many, whatever the admission lock does. Only the first
                // new one is read twice (again under the lock).
                let routed: Result<Option<Target>> = async {
                    if stopped {
                        return Ok(None);
                    }
                    Ok(if targets.len() + unrouted.len() >= MAX_ROUTED_PER_BATCH {
                        if unmapped || no_overflow {
                            None
                        } else if let Some(t) = &more {
                            Some(Target {
                                node: t.node,
                                created: false,
                                fingerprint: t.fingerprint.clone(),
                                publish: None,
                            })
                        } else {
                            // The hour's overflow issue is a known group once it exists, and then
                            // needs no admission lock (backlog T-202).
                            let overflow = crate::issues::errors::more_fp(received);
                            if !parents.contains_key(&overflow)
                                && let Some(row) = self.known_group(services, id, &overflow).await?
                            {
                                parents.insert(overflow.clone(), row);
                            }
                            let admitted = if parents.contains_key(&overflow) {
                                Admit::Held
                            } else {
                                self.admit(services, id, &mut guards, &mut admission_timed_out)
                                    .await?
                            };
                            match admitted {
                                Admit::TimedOut => {
                                    no_overflow = true;
                                    None
                                }
                                Admit::Held => {
                                    let t = services
                                        .issues
                                        .more_errors(
                                            services,
                                            id,
                                            received,
                                            &mut parents,
                                            &mut wrote,
                                        )
                                        .await?;
                                    more = Some(Target {
                                        node: t.node,
                                        created: false,
                                        fingerprint: t.fingerprint.clone(),
                                        publish: None,
                                    });
                                    Some(t)
                                }
                            }
                        }
                    } else {
                        // A known group needs no admission lock (review of O-3a, finding 3): the
                        // lock is taken only for a fingerprint without a group, and route_error
                        // looks again under it.
                        let known = if guards.is_none() || unmapped {
                            self.known_group(services, id, &fp).await?
                        } else {
                            None
                        };
                        if unmapped && known.is_none() {
                            None
                        } else {
                            let admitted = if known.is_some() {
                                Admit::Held
                            } else {
                                self.admit(services, id, &mut guards, &mut admission_timed_out)
                                    .await?
                            };
                            match admitted {
                                Admit::TimedOut => None,
                                Admit::Held => Some(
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
                                            known,
                                            &mut wrote,
                                        )
                                        .await?,
                                ),
                            }
                        }
                    })
                }
                .await;
                let target = match routed {
                    Ok(target) => target,
                    // Nothing is written: the batch is refused, and the sender sends it again.
                    Err(e) if !wrote => return Err(e),
                    // A refusal would leave the issue without its records, and the batch would be
                    // charged again when the sender sends it again (backlog T-589).
                    Err(e) => {
                        tracing::warn!(tenant = %id.tenant, app = %id.app, error = %e,
                            "the routing of a batch failed after its first write; its errors that were not routed yet are stored without an issue and not counted");
                        stopped = true;
                        None
                    }
                };
                match target {
                    Some(target) => {
                        created += usize::from(target.created);
                        targets.insert(fp.clone(), target);
                    }
                    None => {
                        unrouted.insert(fp.clone());
                    }
                }
            }
            if unrouted.contains(&fp) {
                r.attributes.push(StoredAttribute::text(UNMAPPED, "true"));
                if stopped && !unmapped {
                    stopped_skipped += 1;
                } else if admission_timed_out && !unmapped {
                    admission_skipped += 1;
                } else {
                    skipped += 1;
                }
                continue;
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
        if skipped > 0 {
            tracing::info!(tenant = %id.tenant, app = %id.app, records = skipped,
                "errors with unmapped frames were stored without an issue (source maps not read)");
        }
        if admission_skipped > 0 {
            tracing::warn!(tenant = %id.tenant, app = %id.app, records = admission_skipped,
                "error group admission timed out; unrouted records were stored without an issue");
        }
        if stopped_skipped > 0 {
            tracing::warn!(tenant = %id.tenant, app = %id.app, records = stopped_skipped,
                "records after a failed routing were stored without an issue");
        }
        Ok(rows)
    }

    /// The group of a fingerprint, when the app has one.
    async fn known_group(
        &self,
        services: &crate::Services,
        id: &SourceIdentity,
        fp: &str,
    ) -> Result<Option<crate::issues::store::IssueRow>> {
        services
            .issues
            .store()
            .error_group(id.tenant, id.app, fp)
            .await
    }

    /// Takes the app's admission lock for the rest of the batch, once. When it is not free in time
    /// the ingest goes on (backlog T-202): the records without a group are stored with
    /// [`UNMAPPED`] and open no issue. The app's log shows them with their level and text
    /// (`searchAppLogs`, the Logs page), they count for the budgets and are charged like every
    /// record, and the next batch with the same error files the issue.
    async fn admit(
        &self,
        services: &crate::Services,
        id: &SourceIdentity,
        guards: &mut Option<Box<dyn Send>>,
        timed_out: &mut bool,
    ) -> Result<Admit> {
        if guards.is_some() {
            return Ok(Admit::Held);
        }
        if *timed_out {
            return Ok(Admit::TimedOut);
        }
        #[cfg(test)]
        self.admissions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match services
            .issues
            .store()
            .lock_error_groups(id.tenant, id.app)
            .await
        {
            Ok(guard) => {
                *guards = Some(guard);
                Ok(Admit::Held)
            }
            Err(crate::Error::Api(a)) if a.code == crate::ErrorCode::Unavailable => {
                *timed_out = true;
                Ok(Admit::TimedOut)
            }
            Err(e) => Err(e),
        }
    }

    /// The queue of the tenant's counter worker; starts the worker when it has none.
    fn sender(&self, services: &crate::Services, tenant: TenantId) -> mpsc::Sender<Message> {
        let mut workers = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, tx)) = workers.get(&tenant)
            && !tx.is_closed()
        {
            return tx.clone();
        }
        let generation = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(COUNTER_QUEUE);
        workers.insert(tenant, (generation, tx.clone()));
        tokio::spawn(count_worker(
            services.issues.store().clone(),
            Worker {
                tenant,
                generation,
                workers: self.workers.clone(),
                slots: self.flush_slots.clone(),
                #[cfg(test)]
                flushes: self.flushes.clone(),
            },
            rx,
        ));
        tx
    }

    /// Reserves queue space for the counts of a batch before its errors are routed to issues
    /// and before it is stored, so a busy queue (`503`) leaves no issue write behind (Kimi
    /// re-check 4, finding 1). The space is an upper bound of the messages [`chunk`] makes: at
    /// most 2 entries (a group and a user) per eligible record, at least `FLUSH_ENTRIES - 1`
    /// entries per message but the last. The queue is the tenant's own, so only the tenant's
    /// own batches can keep it full.
    pub(super) async fn reserve(
        &self,
        services: &crate::Services,
        source: &SourceIdentity,
        logs: &[StoredLog],
    ) -> Result<Option<Reserved>> {
        let eligible = logs.iter().filter(|r| eligible(r)).count();
        if eligible == 0 || source.environment != Environment::Live {
            return Ok(None);
        }
        let n = (2 * eligible / (FLUSH_ENTRIES - 24) + 2).min(COUNTER_QUEUE);
        let reserve = async {
            for _ in 0..2 {
                // A worker that stopped as idle closes its queue: take the new one.
                let sender = self.sender(services, source.tenant);
                let mut permits = Vec::with_capacity(n);
                for _ in 0..n {
                    match sender.clone().reserve_owned().await {
                        Ok(p) => permits.push(p),
                        Err(_) => break,
                    }
                }
                if permits.len() == n {
                    return Ok(Reserved(permits));
                }
            }
            Err(worker_stopped())
        };
        tokio::time::timeout(QUEUE_WAIT, reserve)
            .await
            .map_err(|_| counts_busy())?
            .map(Some)
    }

    /// Stores the batch, then hands its counts to the tenant's counter worker through the
    /// space of [`Self::reserve`].
    ///
    /// The counts are statistics next to the stored records, not records: once the records are
    /// stored, a count that cannot be written is logged and dropped, never retried through a
    /// failed ingest (a retried batch would count its other groups twice; Kimi re-check 2,
    /// finding 3). The caller waits at most [`ACK_WAIT`] for the flush.
    pub(super) async fn write(
        &self,
        store: &dyn TelemetryStore,
        source: &SourceIdentity,
        batch: ClassifiedBatch,
        rows: Rows,
        reserved: Option<Reserved>,
    ) -> Result<()> {
        let Some(Reserved(permits)) = reserved.filter(|_| !rows.is_empty()) else {
            if !rows.is_empty() {
                tracing::warn!(tenant = %source.tenant, app = %source.app,
                    "monitoring counts without queue space were not written");
            }
            return store.write(source, batch).await;
        };
        let mut chunks = chunk(rows);
        // More messages than reserved (not expected: the reservation is an upper bound) are
        // merged into the last one rather than refused.
        while chunks.len() > permits.len() {
            let extra = chunks.pop().expect("more than one chunk");
            let last = chunks.last_mut().expect("one chunk");
            for (key, counts) in extra {
                add(last, key, counts);
            }
        }
        store.write(source, batch).await?;
        // Submitting the counts has no cancellation point once the batch is stored.
        let mut acks = Vec::with_capacity(chunks.len());
        for (permit, rows) in permits.into_iter().zip(chunks) {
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

/// What a tenant's counter worker needs besides its store and queue.
struct Worker {
    tenant: TenantId,
    generation: u64,
    workers: Arc<Workers>,
    slots: Arc<tokio::sync::Semaphore>,
    #[cfg(test)]
    flushes: Arc<std::sync::atomic::AtomicUsize>,
}

async fn count_worker(
    store: Arc<dyn crate::issues::store::IssueStore>,
    w: Worker,
    mut rx: mpsc::Receiver<Message>,
) {
    let writer = Uuid::now_v7();
    let mut pending: Option<Message> = None;
    let mut closing = false;
    loop {
        let first = match pending.take() {
            Some(m) => m,
            None if closing => match rx.recv().await {
                Some(m) => m,
                None => break,
            },
            None => match tokio::time::timeout(WORKER_IDLE, rx.recv()).await {
                Ok(Some(m)) => m,
                Ok(None) => break,
                Err(_) => {
                    // Idle: leave the map, then close the queue and drain what was reserved
                    // before (a new batch starts a new worker).
                    let mut workers = w.workers.lock().unwrap_or_else(|e| e.into_inner());
                    if workers
                        .get(&w.tenant)
                        .is_some_and(|(g, _)| *g == w.generation)
                    {
                        workers.remove(&w.tenant);
                    }
                    drop(workers);
                    rx.close();
                    closing = true;
                    continue;
                }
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
                w.flushes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // One slot per transaction: tenants take turns (FIFO), each holds one at most.
                let result = match w.slots.acquire().await {
                    Ok(_slot) => {
                        store
                            .count_errors(tenant, node, writer, batch_id, &counts)
                            .await
                    }
                    Err(_) => Err(worker_stopped()),
                };
                match result {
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
    if let Err(e) = store.retire_counter_writer(w.tenant, writer).await {
        tracing::debug!(tenant = %w.tenant, error = %e, "counter worker row not deleted");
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
        // Never past the days of a plan ([`retention`]).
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
                "route": view.route, "browser": browser_family(attr(&r.attributes, BROWSER).and_then(StoredValue::as_text)),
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

    /// Card PRIV-2: a readable type and its stored stand-in give one form, also when the value is
    /// an address written another way, so confirming a field keeps its error groups.
    #[test]
    fn a_readable_type_has_the_form_of_its_stand_in() {
        let p = HmacPseudonymizer::new(crate::privacy::PseudonymKey::from_bytes([5; 32]));
        for (written, stored) in [
            ("Mari@Acme.EE", "mari@acme.ee"),
            ("5123 4567", "+37251234567"),
            ("TypeError", "TypeError"),
        ] {
            let stand_in = classify::person_pseudonym(&p, &AttrValue::Str(stored.into()));
            assert_eq!(
                canonical(&StoredValue::Text(written.into()), &p),
                canonical(&StoredValue::Pseudonym(stand_in), &p),
                "{written}"
            );
        }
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

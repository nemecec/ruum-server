//! The `EgressPolicy` module border (design 18.1): who a connection belongs to and whether it
//! may go where it asks. [`MemoryPolicy`] holds the registrations in memory; the binary uses it
//! too (the registrations come from the control listener and live as long as the process).

use std::collections::HashMap;
use std::net::IpAddr;
#[cfg(feature = "test-hooks")]
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use uuid::Uuid;

use crate::addr::{Cidr, DenyList, Host, canonical, is_public};
use crate::allow::{host_allowed, valid_entry};
use crate::api::{
    DenyReason, MAX_ALLOW_ENTRIES, MAX_LEASE_SECS, NetworkRegistration, WorkloadIdentity,
};
use crate::limits::{Door, LimitConfig, LimitState, TenantLimits, TenantState};

/// A connection whose source address is inside a registered network.
#[derive(Clone, Debug)]
pub struct Identified {
    /// The id of the network registration.
    pub network: Arc<str>,
    pub identity: WorkloadIdentity,
    /// The limits of the identity, lowered by the registration.
    pub limits: LimitConfig,
    /// The tunnel and rate counters of the identity.
    pub limit_state: Arc<LimitState>,
    /// What the tenant holds over all its networks.
    pub tenant: Arc<TenantState>,
    /// The SHA-256 of the credential the request must carry. The address alone is not the app
    /// then: before the proxy saw the credential it opens nothing for `identity`, takes nothing of
    /// its limits or its tenant's, and neither counts nor logs a refusal for it.
    pub credential: Option<[u8; 32]>,
    /// With a credential: what a connection uses until it has shown it.
    pub door: Option<Arc<Door>>,
    /// Closed when the registration ends (removed, replaced by another pod's, or its lease
    /// ran out). `None` for a network without a credential, whose open tunnels stay.
    pub gone: Option<watch::Receiver<()>>,
}

/// The answer of [`EgressPolicy::decide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Connect to exactly this (checked, canonical) address.
    Allow(IpAddr),
    Deny(DenyReason),
}

/// Why a registration was not taken.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegisterError {
    #[error("{0}")]
    Invalid(String),
    #[error("the subnet overlaps the subnet of network `{0}`")]
    Overlap(String),
    #[error("the proxy holds the most networks it may ({0})")]
    TooMany(usize),
    /// The id holds a registration of another tenant (backlog S-102).
    #[error("the network `{0}` belongs to another tenant")]
    WrongTenant(String),
}

pub trait EgressPolicy: Send + Sync {
    /// The registration whose subnet holds the source address, never anything the app sends.
    fn identify(&self, source: IpAddr) -> Option<Identified>;

    /// The checks before resolution: the port and the allow-list. A host that fails them is
    /// never resolved (no DNS query leaves for a name the app may not reach).
    fn precheck(&self, who: &Identified, host: &Host, port: u16) -> Result<(), DenyReason>;

    /// The decision after resolution: the prechecks again, then the address rules on **every**
    /// answer. Any refused answer refuses the request, so a mixed answer cannot be raced.
    fn decide(&self, who: &Identified, host: &Host, port: u16, resolved: &[IpAddr]) -> Decision;

    /// Adds or replaces the registration `id`.
    fn register(&self, id: &str, reg: &NetworkRegistration) -> Result<(), RegisterError>;

    /// Removes the registration `id` (nothing when it does not exist). With a `tenant`, only a
    /// registration of that tenant (backlog S-102).
    fn unregister(&self, id: &str, tenant: Option<Uuid>) -> Result<(), RegisterError>;

    /// The registrations whose lease has not run out.
    fn registered(&self) -> usize;
}

/// Names that only the cluster, the platform or the proxy's own host answers. They are refused
/// before the lookup, as an address: a lookup would tell an app which internal names exist
/// (RUNTIME-6).
fn internal_name(name: &str) -> bool {
    let bare = name.trim_end_matches('.').to_ascii_lowercase();
    match bare.rsplit_once('.') {
        None => true,
        Some((_, last)) => matches!(last, "svc" | "local" | "localhost" | "internal"),
    }
}

struct Entry {
    id: Arc<str>,
    subnet: Cidr,
    identity: WorkloadIdentity,
    allow: Option<Vec<String>>,
    limits: LimitConfig,
    state: Arc<LimitState>,
    tenant: Arc<TenantState>,
    credential: Option<[u8; 32]>,
    expires: Option<Instant>,
    /// Shared by the renewals of one registration; its receivers see it close with the last.
    life: Arc<watch::Sender<()>>,
    /// Kept by renewals, never given to another pod's registration.
    door: Option<Arc<Door>>,
}

impl Entry {
    fn live(&self, now: Instant) -> bool {
        self.expires.is_none_or(|t| now < t)
    }

    /// The address when the registration is one pod's: a single address with a credential.
    fn pod_address(&self) -> Option<Cidr> {
        self.credential
            .is_some()
            .then_some(self.subnet)
            .filter(Cidr::is_single)
    }
}

/// The policy with its registrations in memory.
pub struct MemoryPolicy {
    entries: RwLock<Vec<Arc<Entry>>>,
    deny: DenyList,
    ports: Vec<u16>,
    limits: LimitConfig,
    max_networks: usize,
    tenant_limits: TenantLimits,
    /// The state of every tenant that has a network or an open connection.
    tenants: Mutex<HashMap<Uuid, Weak<TenantState>>>,
    #[cfg(feature = "test-hooks")]
    test_public: RwLock<Option<SocketAddr>>,
}

impl MemoryPolicy {
    pub fn new(
        deny: DenyList,
        ports: Vec<u16>,
        limits: LimitConfig,
        max_networks: usize,
    ) -> MemoryPolicy {
        MemoryPolicy {
            entries: RwLock::new(Vec::new()),
            deny,
            ports,
            limits,
            max_networks,
            tenant_limits: TenantLimits::default(),
            tenants: Mutex::default(),
            #[cfg(feature = "test-hooks")]
            test_public: RwLock::new(None),
        }
    }

    pub fn with_tenant_limits(mut self, limits: TenantLimits) -> MemoryPolicy {
        self.tenant_limits = limits;
        self
    }

    fn tenant_state(&self, tenant: Uuid) -> Arc<TenantState> {
        let mut g = self.tenants.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = g.get(&tenant).and_then(Weak::upgrade) {
            return s;
        }
        let s = TenantState::new(&self.tenant_limits);
        g.insert(tenant, Arc::downgrade(&s));
        s
    }

    /// Drops the registrations whose lease ran out (their tunnels close) and the state of
    /// tenants that hold nothing. An expired registration identifies nobody also before this.
    pub fn purge(&self) {
        let now = Instant::now();
        let mut gone = Vec::new();
        self.entries
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|e| {
                let live = e.live(now);
                if !live {
                    gone.push(e.id.clone());
                }
                live
            });
        for id in gone {
            tracing::info!(network = %id, "an egress registration ended with its lease");
        }
        self.tenants
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, s| s.strong_count() > 0);
    }

    /// Test builds only: treat this one loopback socket address as public, so the suite has a
    /// "public" upstream on 127.0.0.1. No configuration of the binary reaches it, and a release
    /// build does not contain it.
    #[cfg(feature = "test-hooks")]
    pub fn set_test_public(&self, addr: SocketAddr) {
        assert!(
            addr.ip().is_loopback(),
            "the test upstream is a loopback address"
        );
        *self.test_public.write().unwrap_or_else(|p| p.into_inner()) = Some(addr);
    }

    #[cfg(feature = "test-hooks")]
    fn is_test_public(&self, ip: IpAddr, port: u16) -> bool {
        *self.test_public.read().unwrap_or_else(|p| p.into_inner())
            == Some(SocketAddr::new(ip, port))
    }

    #[cfg(not(feature = "test-hooks"))]
    fn is_test_public(&self, _ip: IpAddr, _port: u16) -> bool {
        false
    }

    /// Whether one resolved address may be a destination: its canonical form is in no
    /// registered app subnet, public and on no deny entry.
    fn address_allowed(&self, ip: IpAddr, port: u16) -> bool {
        let c = canonical(ip);
        // The proxy is attached to every app network, so it is the only hop between them
        // (decision 0006 G): an address of any registered network is never a destination, also
        // when the network's subnet is in a public range. Checked first, also before the test
        // switch, and against the registrations as they are now.
        if self.in_registered_subnet(c) {
            return false;
        }
        if self.is_test_public(c, port) {
            return true;
        }
        is_public(c) && !self.deny.contains(c)
    }

    fn in_registered_subnet(&self, ip: IpAddr) -> bool {
        let g = self.entries.read().unwrap_or_else(|p| p.into_inner());
        g.iter().any(|e| e.subnet.contains(ip))
    }

    fn current(&self, network: &str) -> Option<Arc<Entry>> {
        let g = self.entries.read().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        g.iter().find(|e| &*e.id == network && e.live(now)).cloned()
    }
}

impl EgressPolicy for MemoryPolicy {
    fn identify(&self, source: IpAddr) -> Option<Identified> {
        let source = canonical(source);
        let g = self.entries.read().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let e = g
            .iter()
            .find(|e| e.live(now) && e.subnet.contains(source))?;
        Some(Identified {
            network: e.id.clone(),
            identity: e.identity,
            limits: e.limits,
            limit_state: e.state.clone(),
            tenant: e.tenant.clone(),
            credential: e.credential,
            door: e.door.clone(),
            gone: e.credential.map(|_| e.life.subscribe()),
        })
    }

    fn precheck(&self, who: &Identified, host: &Host, port: u16) -> Result<(), DenyReason> {
        if !self.ports.contains(&port) {
            return Err(DenyReason::Port);
        }
        // `ruum.internal` and `*.ruum.internal` belong strictly to the runtime API / internal
        // gateway, never to the egress proxy (card B-3b + G-3).
        if let Host::Name(name) = host {
            let bare = name.trim_end_matches('.');
            if bare.eq_ignore_ascii_case("ruum.internal")
                || bare.to_ascii_lowercase().ends_with(".ruum.internal")
            {
                return Err(DenyReason::Address);
            }
            if internal_name(name) {
                return Err(DenyReason::Address);
            }
        }
        // The registration as it is now: a DELETE or a new allow-list applies at once.
        let Some(entry) = self.current(&who.network) else {
            return Err(DenyReason::UnknownSource);
        };
        // The same id with another credential is another registration.
        if entry.credential != who.credential {
            return Err(DenyReason::Credential);
        }
        if let Some(list) = &entry.allow {
            let allowed = match host {
                Host::Name(name) => host_allowed(list, name),
                // Allow entries are names; an IP literal never matches one.
                Host::Ip(_) => false,
            };
            if !allowed {
                return Err(DenyReason::Allow);
            }
        }
        Ok(())
    }

    fn decide(&self, who: &Identified, host: &Host, port: u16, resolved: &[IpAddr]) -> Decision {
        if let Err(reason) = self.precheck(who, host, port) {
            return Decision::Deny(reason);
        }
        let Some(first) = resolved.first() else {
            return Decision::Deny(DenyReason::Address);
        };
        if resolved.iter().any(|ip| !self.address_allowed(*ip, port)) {
            return Decision::Deny(DenyReason::Address);
        }
        Decision::Allow(canonical(*first))
    }

    fn register(&self, id: &str, reg: &NetworkRegistration) -> Result<(), RegisterError> {
        let subnet = Cidr::parse(&reg.subnet).map_err(RegisterError::Invalid)?;
        let min = if subnet.is_ipv4() { 8 } else { 32 };
        if subnet.prefix_len() < min {
            return Err(RegisterError::Invalid(format!(
                "the subnet {subnet} is wider than /{min}"
            )));
        }
        let allow = match &reg.allow {
            None => None,
            Some(list) => {
                if list.len() > MAX_ALLOW_ENTRIES {
                    return Err(RegisterError::Invalid(format!(
                        "allow has {} entries; at most {MAX_ALLOW_ENTRIES}",
                        list.len()
                    )));
                }
                let mut out = Vec::with_capacity(list.len());
                for e in list {
                    let e = e.to_ascii_lowercase();
                    if !valid_entry(&e) {
                        return Err(RegisterError::Invalid(format!(
                            "allow entry `{e}` is not a host name or `*.` wildcard"
                        )));
                    }
                    out.push(e);
                }
                Some(out)
            }
        };
        let credential = match &reg.credential_sha256 {
            None => None,
            Some(h) => Some(parse_digest(h).ok_or_else(|| {
                RegisterError::Invalid("credential_sha256 is not 64 hex characters".into())
            })?),
        };
        let expires = match reg.lease_secs {
            None => None,
            Some(s) if (1..=MAX_LEASE_SECS).contains(&s) => {
                Some(Instant::now() + Duration::from_secs(s))
            }
            Some(_) => {
                return Err(RegisterError::Invalid(format!(
                    "lease_secs must be from 1 to {MAX_LEASE_SECS}"
                )));
            }
        };
        let limits = self.limits.lowered_by(reg.limits.as_ref());
        if limits.max_tunnels == 0
            || limits.burst == 0
            || limits.idle_timeout.is_zero()
            || limits.max_lifetime.is_zero()
        {
            return Err(RegisterError::Invalid(
                "limits: max_tunnels, burst, idle_timeout_secs and max_lifetime_secs must be at least 1"
                    .into(),
            ));
        }
        let tenant = self.tenant_state(reg.identity.tenant);
        let mut g = self.entries.write().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        g.retain(|e| e.live(now));
        if g.iter()
            .any(|e| &*e.id == id && e.identity.tenant != reg.identity.tenant)
        {
            return Err(RegisterError::WrongTenant(id.to_string()));
        }
        // An address holds one pod at a time: the registration of the pod that has it now ends
        // the one of the pod that had it. (Neither pod has the other's credential.)
        let of_a_pod = credential.is_some() && subnet.is_single();
        if let Some(other) = g.iter().find(|e| {
            &*e.id != id
                && e.subnet.overlaps(&subnet)
                && !(of_a_pod && e.pod_address() == Some(subnet))
        }) {
            return Err(RegisterError::Overlap(other.id.to_string()));
        }
        g.retain(|e| &*e.id == id || !e.subnet.overlaps(&subnet));
        let replaces = g.iter().position(|e| &*e.id == id);
        if replaces.is_none() && g.len() >= self.max_networks {
            return Err(RegisterError::TooMany(self.max_networks));
        }
        // One counter per identity: share it with a registration of the same identity.
        let state = g
            .iter()
            .find(|e| e.identity == reg.identity)
            .map_or_else(|| LimitState::new(&limits), |e| e.state.clone());
        // A renewal keeps the open tunnels: the same id, address and credential.
        let renewed = replaces
            .map(|i| &g[i])
            .filter(|e| e.subnet == subnet && e.credential == credential);
        let life = renewed.map_or_else(|| Arc::new(watch::channel(()).0), |e| e.life.clone());
        let door = renewed
            .and_then(|e| e.door.clone())
            .or_else(|| credential.map(|_| Door::new(&limits)));
        let entry = Arc::new(Entry {
            id: Arc::from(id),
            subnet,
            identity: reg.identity,
            allow,
            limits,
            state,
            tenant,
            credential,
            expires,
            life,
            door,
        });
        match replaces {
            Some(i) => g[i] = entry,
            None => g.push(entry),
        }
        Ok(())
    }

    fn unregister(&self, id: &str, tenant: Option<Uuid>) -> Result<(), RegisterError> {
        let mut g = self.entries.write().unwrap_or_else(|p| p.into_inner());
        if let Some(t) = tenant
            && g.iter().any(|e| &*e.id == id && e.identity.tenant != t)
        {
            return Err(RegisterError::WrongTenant(id.to_string()));
        }
        g.retain(|e| &*e.id != id);
        Ok(())
    }

    fn registered(&self) -> usize {
        let now = Instant::now();
        let g = self.entries.read().unwrap_or_else(|p| p.into_inner());
        g.iter().filter(|e| e.live(now)).count()
    }
}

/// 64 hex characters as 32 bytes.
fn parse_digest(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Environment;
    use std::net::Ipv4Addr;
    use uuid::Uuid;

    fn identity() -> WorkloadIdentity {
        WorkloadIdentity {
            tenant: Uuid::now_v7(),
            app: Uuid::now_v7(),
            deployment: Uuid::now_v7(),
            environment: Environment::Live,
        }
    }

    /// Card B-3b + G-3: a calling app cannot reach a called app's subnet or any
    /// `ruum.internal` / `*.ruum.internal` name directly through `ruum-egress`.
    #[test]
    fn apps_cannot_reach_other_apps_or_internal_gateway_through_egress() {
        let policy = MemoryPolicy::new(
            DenyList::default(),
            vec![80, 443],
            LimitConfig::default(),
            16,
        );
        policy
            .register(
                "app-a",
                &NetworkRegistration {
                    subnet: "172.30.1.0/24".into(),
                    identity: identity(),
                    allow: None,
                    limits: None,
                    credential_sha256: None,
                    lease_secs: None,
                },
            )
            .unwrap();
        policy
            .register(
                "app-b",
                &NetworkRegistration {
                    subnet: "172.30.2.0/24".into(),
                    identity: identity(),
                    allow: None,
                    limits: None,
                    credential_sha256: None,
                    lease_secs: None,
                },
            )
            .unwrap();

        let caller = policy
            .identify(IpAddr::V4(Ipv4Addr::new(172, 30, 1, 5)))
            .expect("app-a identified");

        // Direct IP of app-b is refused.
        assert_eq!(
            policy.decide(
                &caller,
                &Host::Ip(IpAddr::V4(Ipv4Addr::new(172, 30, 2, 10))),
                80,
                &[IpAddr::V4(Ipv4Addr::new(172, 30, 2, 10))],
            ),
            Decision::Deny(DenyReason::Address)
        );
        // `ruum.internal` and `<binding>.<api>.ruum.internal` are refused before DNS.
        for host in [
            "ruum.internal",
            "orders.api.ruum.internal",
            "ORDERS.API.RUUM.INTERNAL.",
        ] {
            assert_eq!(
                policy.precheck(&caller, &Host::Name(host.into()), 80),
                Err(DenyReason::Address),
                "{host} must be refused by egress precheck"
            );
        }
        // Positive control: a normal public host and IP pass.
        let public = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
        assert_eq!(
            policy.decide(&caller, &Host::Name("example.com".into()), 443, &[public]),
            Decision::Allow(public)
        );
    }
}

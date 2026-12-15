//! Which sandbox an address belongs to (card RT-GATE, backlog T-252; `docs/STEP3.md` "How an
//! app runs", rule 2, and "Apps calling apps").
//!
//! The runtime API at `ruum.internal` authenticates an app by its workload (or delegated) token
//! **and** by the network identity of the sandbox the request comes from: a token copied out of
//! one sandbox must not work from another one. The runtime API sees only the TCP peer address of
//! a request; the runtime driver is the one that knows which sandbox has that address, because
//! it gave the sandbox its place on the network. [`PeerBook`] is that border: the driver's own
//! record of the address of each running sandbox, read by the core's internal route
//! `POST /internal/runtime/v1/peer` (`crate::apps::runtime_api`).
//!
//! The rules every implementation keeps:
//!
//! - **Only the driver's record counts.** The answer comes from what the driver did (the address
//!   the engine gave the container on its app network, the address of the pod that the driver
//!   made), never from anything the request says: no header, no `X-Forwarded-For`.
//! - **Fail closed.** An address the book does not know is [`PeerLookup::Unknown`]; an address
//!   that more than one live sandbox could have is [`PeerLookup::Ambiguous`]; the runtime API
//!   refuses both. A book that cannot answer (its backend is down) returns an error, and the
//!   runtime API refuses the request.
//! - **An ended sandbox leaves the book first.** When a sandbox stops, scales to zero, is
//!   replaced or ends by itself, its entry is removed before its address can be given to
//!   another sandbox (Docker: before the container stops and its network can go; Kubernetes:
//!   a pod being deleted, or not running, has no entry).
//!
//! [`MemoryPeerBook`] is the in-memory book for tests; the Docker driver's and the Kubernetes
//! driver's books are in `ruum-runtime`.

use super::{InstanceId, RuntimeError, WorkloadIdentity};
use async_trait::async_trait;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

/// The sandbox at an address: who it belongs to and which instance (replica) it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxPeer {
    pub identity: WorkloadIdentity,
    pub instance: InstanceId,
}

/// The answer of a [`PeerBook`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerLookup {
    /// Exactly one running sandbox has the address.
    Sandbox(SandboxPeer),
    /// No running sandbox has the address (also: a sandbox that stopped or was replaced).
    Unknown,
    /// More than one sandbox could have the address: refused, never guessed.
    Ambiguous,
}

/// The driver's record of the address of each running sandbox (see the module docs).
#[async_trait]
pub trait PeerBook: Send + Sync {
    /// The sandbox at `peer` (an IPv4 address mapped into IPv6 is its IPv4 address).
    async fn peer(&self, peer: IpAddr) -> Result<PeerLookup, RuntimeError>;
}

/// `::ffff:a.b.c.d` as `a.b.c.d`: one form per address, so a book never misses an entry for
/// the other form of the same address.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        IpAddr::V4(_) => ip,
    }
}

/// A book of addresses and the instances that hold them, kept by a driver (the Docker driver)
/// or set by a test. An address that two instances hold is [`PeerLookup::Ambiguous`] until one
/// of them is forgotten.
#[derive(Default)]
pub struct MemoryPeerBook {
    map: Mutex<HashMap<IpAddr, Vec<SandboxPeer>>>,
}

impl MemoryPeerBook {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, Vec<SandboxPeer>>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records that `instance` of `identity` has the address `ip` (again: no change).
    pub fn record(&self, ip: IpAddr, identity: WorkloadIdentity, instance: InstanceId) {
        let entry = SandboxPeer { identity, instance };
        let mut m = self.lock();
        let holders = m.entry(canonical(ip)).or_default();
        if !holders.contains(&entry) {
            holders.push(entry);
        }
    }

    /// Removes every address of `instance` (an ended run). Returns how many were removed.
    pub fn forget(&self, instance: InstanceId) -> usize {
        let mut m = self.lock();
        let mut removed = 0;
        m.retain(|_, holders| {
            let before = holders.len();
            holders.retain(|p| p.instance != instance);
            removed += before - holders.len();
            !holders.is_empty()
        });
        removed
    }

    /// The entry of `peer`, as the book holds it now.
    pub fn lookup(&self, peer: IpAddr) -> PeerLookup {
        match self.lock().get(&canonical(peer)).map(Vec::as_slice) {
            None | Some([]) => PeerLookup::Unknown,
            Some([one]) => PeerLookup::Sandbox(*one),
            Some(_) => PeerLookup::Ambiguous,
        }
    }

    /// How many addresses the book holds (tests).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl PeerBook for MemoryPeerBook {
    async fn peer(&self, peer: IpAddr) -> Result<PeerLookup, RuntimeError> {
        Ok(self.lookup(peer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{NodeId, TenantId};
    use crate::runtime::Environment;
    use uuid::Uuid;

    fn identity() -> WorkloadIdentity {
        WorkloadIdentity {
            tenant: TenantId(Uuid::now_v7()),
            app: NodeId(Uuid::now_v7()),
            deployment: Uuid::now_v7(),
            environment: Environment::Live,
        }
    }

    #[test]
    fn an_address_has_one_sandbox_or_none() {
        let book = MemoryPeerBook::new();
        let ip: IpAddr = "10.1.0.5".parse().unwrap();
        assert_eq!(book.lookup(ip), PeerLookup::Unknown);
        let (a, ia) = (identity(), InstanceId(Uuid::now_v7()));
        book.record(ip, a, ia);
        assert_eq!(
            book.lookup(ip),
            PeerLookup::Sandbox(SandboxPeer {
                identity: a,
                instance: ia
            })
        );
        // The mapped IPv6 form is the same address.
        let mapped: IpAddr = "::ffff:10.1.0.5".parse().unwrap();
        assert!(matches!(book.lookup(mapped), PeerLookup::Sandbox(_)));
        // A second holder of the address: refused until one goes.
        let (b, ib) = (identity(), InstanceId(Uuid::now_v7()));
        book.record(ip, b, ib);
        assert_eq!(book.lookup(ip), PeerLookup::Ambiguous);
        assert_eq!(book.forget(ia), 1);
        assert_eq!(
            book.lookup(ip),
            PeerLookup::Sandbox(SandboxPeer {
                identity: b,
                instance: ib
            })
        );
        assert_eq!(book.forget(ib), 1);
        assert_eq!(book.lookup(ip), PeerLookup::Unknown);
        assert!(book.is_empty());
    }
}

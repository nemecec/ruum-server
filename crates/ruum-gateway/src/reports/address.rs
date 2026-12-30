//! The client address of a report request and its buckets (card REPORT-LIM, backlog T-233).
//!
//! An anonymous visitor's own allowance is an allowance per page: a client makes the code of its
//! page itself, and a request without a page has no allowance of its own, so a
//! client that names a fresh page each time got a fresh allowance and could use up the public
//! app's report budget alone. A client cannot choose its address so freely. So an anonymous
//! visitor of an app also counts in the buckets of its address:
//!
//! - an IPv4 address alone (an IPv4-mapped IPv6 address is the IPv4 address), or an IPv6 address
//!   by its `/64` prefix (one host or one home network);
//! - for IPv6 also its `/48` prefix with a larger allowance, because a home or a small office
//!   often gets a `/56` or a `/48` (256 or 65,536 `/64` prefixes).
//!
//! The client address is the peer of the connection. When the peer is a local proxy (a loopback
//! or private address: Caddy in front of the gateway), it is the last address of
//! `X-Forwarded-For`, the one that proxy added (the rule of `ruum_api::limits::client_ip`).
//!
//! Privacy (design 9.6 "no IP addresses stored", 21.2): the store never gets the address. A
//! bucket is a BLAKE3 hash keyed with a key derived from the gateway's user-token key (so nobody
//! without that key can find an address by trying all of them), in its own domain, bound to the
//! tenant (so two tenants' buckets of one address cannot be linked) and to the prefix length. A
//! bucket lives one window (an hour) and the sweep deletes it.

use crate::connections::monotonic_secs;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;
use ruum_core::TenantId;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether `ip` is a local proxy in front of the gateway (loopback or private).
fn is_proxy(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Where the client address of a request came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The connection's peer, a public address: the client itself.
    Peer,
    /// The last `X-Forwarded-For` address that a local proxy added.
    Forwarded,
    /// A local proxy sent no usable `X-Forwarded-For`, so the proxy's own address counts. On
    /// the laptop stack (no proxy) that is right; behind the edge it means every anonymous
    /// client of a tenant shares one bucket (review of REPORT-LIM, change 1).
    ProxyItself,
}

/// The answer header of [`mark`].
pub const SOURCE_HEADER: &str = "ruum-report-address";

impl Source {
    /// The value of [`SOURCE_HEADER`].
    fn name(self) -> &'static str {
        match self {
            Source::Peer => "peer",
            Source::Forwarded => "forwarded",
            Source::ProxyItself => "proxy",
        }
    }
}

/// Says in the answer to a report request where the client address of that same request came
/// from ([`SOURCE_HEADER`], never the address), whatever the answer is: also a `429`. So the
/// staging check (`deploy/staging/ops/report-edge-check.sh`) proves the edge's
/// `X-Forwarded-For` without a free place in a limit and without a complete log (Kimi review of
/// REPORT-6). Nothing when the gateway does not know the peer.
pub fn mark(r: &mut Response, client: Option<(IpAddr, Source)>) {
    if let Some((_, source)) = client {
        r.headers_mut()
            .insert(SOURCE_HEADER, HeaderValue::from_static(source.name()));
    }
}

/// The client address of a request whose connection peer is `peer` and where it came from
/// (`None` when the gateway does not know the peer: a router without connection info).
pub fn client(peer: Option<IpAddr>, headers: &HeaderMap) -> Option<(IpAddr, Source)> {
    let peer = peer?;
    if !is_proxy(peer) {
        return Some((peer.to_canonical(), Source::Peer));
    }
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .next_back();
    Some(match forwarded {
        Some(addr) => (addr.to_canonical(), Source::Forwarded),
        None => (peer.to_canonical(), Source::ProxyItself),
    })
}

/// The second ([`monotonic_secs`]) of the last warning of [`Source::ProxyItself`].
static LAST_PROXY_WARNING: AtomicU64 = AtomicU64::new(0);

/// How often [`client_or_warn`] warns of [`Source::ProxyItself`] at most.
pub const PROXY_WARNING_EVERY: u64 = 60;

/// Whether a warning is due at `now` (seconds) when the last one was at `*last`: at most one
/// each [`PROXY_WARNING_EVERY`] seconds, also with many threads.
fn warning_due(last: &AtomicU64, now: u64) -> bool {
    let before = last.load(Ordering::Relaxed);
    (before == 0 || now >= before.saturating_add(PROXY_WARNING_EVERY))
        && last
            .compare_exchange(before, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// The text of the warning of [`Source::ProxyItself`] (no address). The staging checks look for
/// it in the gateway's log (`panel/review-reportlim-fix.md`).
pub const PROXY_WARNING: &str = "a report request came from a local proxy without a usable \
    X-Forwarded-For: anonymous clients share the proxy's address buckets";

/// [`client`] that logs [`PROXY_WARNING`] (at most once a minute, no address) when a local
/// proxy sent no usable `X-Forwarded-For`.
pub fn client_or_warn(peer: Option<IpAddr>, headers: &HeaderMap) -> Option<(IpAddr, Source)> {
    let (addr, source) = client(peer, headers)?;
    if source == Source::ProxyItself && warning_due(&LAST_PROXY_WARNING, monotonic_secs()) {
        tracing::warn!(target: "ruum::gateway", "{PROXY_WARNING}");
    }
    Some((addr, source))
}

/// A prefix of an address that a bucket counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prefix {
    /// An IPv4 address or an IPv6 `/64`.
    Host,
    /// An IPv6 `/48` (none for IPv4).
    Network,
}

fn masked(v6: Ipv6Addr, bits: u32) -> [u8; 16] {
    let mask = if bits == 0 {
        0
    } else {
        u128::MAX << (128 - bits)
    };
    (u128::from(v6) & mask).to_be_bytes()
}

/// A keyed hash of the whole address for `tenant`, in a domain of its own: what an anonymous
/// visitor's page reference is bound to (`super::page_ref`).
pub(super) fn exact_key(key: &[u8; 32], tenant: TenantId, addr: IpAddr) -> [u8; 32] {
    let text = format!(
        "ruum-gateway report page address v1\0{tenant}\0{}",
        addr.to_canonical()
    );
    *blake3::keyed_hash(key, text.as_bytes()).as_bytes()
}

/// The key of `addr`'s bucket of `prefix` for `tenant`: a keyed hash, never the address.
/// `None` for [`Prefix::Network`] of an IPv4 address.
pub fn bucket_key(
    key: &[u8; 32],
    tenant: TenantId,
    addr: IpAddr,
    prefix: Prefix,
) -> Option<[u8; 32]> {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(b"ruum-gateway report address v1\0");
    h.update(tenant.0.as_bytes());
    match (addr.to_canonical(), prefix) {
        (IpAddr::V4(v4), Prefix::Host) => {
            h.update(&[4, 32]);
            h.update(&v4.octets());
        }
        (IpAddr::V4(_), Prefix::Network) => return None,
        (IpAddr::V6(v6), Prefix::Host) => {
            h.update(&[6, 64]);
            h.update(&masked(v6, 64));
        }
        (IpAddr::V6(v6), Prefix::Network) => {
            h.update(&[6, 48]);
            h.update(&masked(v6, 48));
        }
    }
    Some(*h.finalize().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client_addr(peer: Option<IpAddr>, headers: &HeaderMap) -> Option<IpAddr> {
        client_or_warn(peer, headers).map(|(addr, _)| addr)
    }

    fn xff(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
        h
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_client_is_the_peer_or_what_a_local_proxy_added() {
        // A public peer is the client; its X-Forwarded-For is a client value and ignored.
        assert_eq!(
            client_addr(Some(ip("203.0.113.9")), &xff("198.51.100.1")),
            Some(ip("203.0.113.9"))
        );
        // A local proxy (Caddy): the last address, the one the proxy added.
        for proxy in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.5",
            "192.168.1.1",
            "::1",
            "fd00::5",
        ] {
            assert_eq!(
                client_addr(Some(ip(proxy)), &xff("198.51.100.1, 203.0.113.7")),
                Some(ip("203.0.113.7")),
                "{proxy}"
            );
        }
        // Two headers: the last one counts.
        let mut h = xff("198.51.100.1");
        h.append("x-forwarded-for", HeaderValue::from_static("2001:db8::9"));
        assert_eq!(
            client_addr(Some(ip("10.0.0.1")), &h),
            Some(ip("2001:db8::9"))
        );
        // A proxy without the header, or with garbage: the proxy itself.
        assert_eq!(
            client_addr(Some(ip("10.0.0.1")), &HeaderMap::new()),
            Some(ip("10.0.0.1"))
        );
        assert_eq!(
            client_addr(Some(ip("10.0.0.1")), &xff("not-an-address")),
            Some(ip("10.0.0.1"))
        );
        // An IPv4-mapped address is the IPv4 address.
        assert_eq!(
            client_addr(Some(ip("10.0.0.1")), &xff("::ffff:203.0.113.7")),
            Some(ip("203.0.113.7"))
        );
        assert_eq!(client_addr(None, &xff("203.0.113.7")), None);
    }

    /// Review of REPORT-LIM, change 1: which path gives the address. Only a local proxy
    /// without a usable header falls back to the proxy itself (and warns).
    #[test]
    fn the_source_of_the_address_is_known() {
        assert_eq!(
            client(Some(ip("203.0.113.9")), &xff("198.51.100.1")),
            Some((ip("203.0.113.9"), Source::Peer))
        );
        assert_eq!(
            client(Some(ip("203.0.113.9")), &HeaderMap::new()),
            Some((ip("203.0.113.9"), Source::Peer))
        );
        assert_eq!(
            client(Some(ip("10.0.0.1")), &xff("203.0.113.7")),
            Some((ip("203.0.113.7"), Source::Forwarded))
        );
        // A client's garbage before the proxy's entry: still the proxy's entry.
        assert_eq!(
            client(Some(ip("10.0.0.1")), &xff("unknown, 203.0.113.7")),
            Some((ip("203.0.113.7"), Source::Forwarded))
        );
        for headers in [HeaderMap::new(), xff("not-an-address"), xff("")] {
            assert_eq!(
                client(Some(ip("10.0.0.1")), &headers),
                Some((ip("10.0.0.1"), Source::ProxyItself))
            );
        }
        assert_eq!(
            client(Some(ip("::1")), &HeaderMap::new()),
            Some((ip("::1"), Source::ProxyItself))
        );
        assert_eq!(client(None, &HeaderMap::new()), None);
    }

    /// Card REPORT-6: the answer names the source of the address, never the address.
    #[test]
    fn an_answer_names_the_source_of_the_address() {
        for (peer, headers, want) in [
            ("203.0.113.9", xff("198.51.100.1"), "peer"),
            ("10.0.0.1", xff("203.0.113.7"), "forwarded"),
            ("10.0.0.1", HeaderMap::new(), "proxy"),
            ("10.0.0.1", xff("not-an-address"), "proxy"),
        ] {
            let mut r = Response::new(axum::body::Body::empty());
            mark(&mut r, client(Some(ip(peer)), &headers));
            assert_eq!(r.headers().len(), 1);
            assert_eq!(r.headers()[SOURCE_HEADER], want);
        }
        let mut r = Response::new(axum::body::Body::empty());
        mark(&mut r, None);
        assert!(r.headers().is_empty());
    }

    #[test]
    fn the_proxy_warning_comes_at_most_once_a_minute() {
        let last = AtomicU64::new(0);
        assert!(warning_due(&last, 1_000));
        assert!(!warning_due(&last, 1_000));
        assert!(!warning_due(&last, 1_000 + PROXY_WARNING_EVERY - 1));
        assert!(warning_due(&last, 1_000 + PROXY_WARNING_EVERY));
        assert!(!warning_due(&last, 1_000 + PROXY_WARNING_EVERY + 1));
        // It counts the time of this process, not the wall clock (decades since the epoch).
        let local = Some(IpAddr::from([127, 0, 0, 1]));
        assert!(client_or_warn(local, &HeaderMap::new()).is_some());
        assert!((1..100_000_000).contains(&LAST_PROXY_WARNING.load(Ordering::Relaxed)));
        // The message names no address.
        assert!(!PROXY_WARNING.chars().any(|c| c.is_ascii_digit()));
    }

    #[test]
    fn buckets_group_prefixes_and_hide_the_address() {
        let k = [7u8; 32];
        let t = TenantId::new();
        let b = |a: &str, p| bucket_key(&k, t, ip(a), p);
        // IPv4: the address alone; no network bucket.
        assert_ne!(
            b("203.0.113.7", Prefix::Host),
            b("203.0.113.8", Prefix::Host)
        );
        assert_eq!(
            b("203.0.113.7", Prefix::Host),
            b("::ffff:203.0.113.7", Prefix::Host)
        );
        assert_eq!(b("203.0.113.7", Prefix::Network), None);
        // IPv6: one bucket per /64, one network bucket per /48.
        assert_eq!(
            b("2001:db8:1:2::1", Prefix::Host),
            b("2001:db8:1:2:ffff::9", Prefix::Host)
        );
        assert_ne!(
            b("2001:db8:1:2::1", Prefix::Host),
            b("2001:db8:1:3::1", Prefix::Host)
        );
        assert_eq!(
            b("2001:db8:1:2::1", Prefix::Network),
            b("2001:db8:1:ff00::1", Prefix::Network)
        );
        assert_ne!(
            b("2001:db8:1:2::1", Prefix::Network),
            b("2001:db8:2:2::1", Prefix::Network)
        );
        // A /64 bucket is not the /48 bucket of the same prefix.
        assert_ne!(
            b("2001:db8:1::", Prefix::Host),
            b("2001:db8:1::", Prefix::Network)
        );
        // Bound to the tenant and to the key.
        let other = TenantId::new();
        assert_ne!(
            b("203.0.113.7", Prefix::Host),
            bucket_key(&k, other, ip("203.0.113.7"), Prefix::Host)
        );
        assert_ne!(
            b("203.0.113.7", Prefix::Host),
            bucket_key(&[8u8; 32], t, ip("203.0.113.7"), Prefix::Host)
        );
        // Not the plain hash of the address in any form.
        let key = b("203.0.113.7", Prefix::Host).unwrap();
        for plain in [&b"203.0.113.7"[..], &[203, 0, 113, 7][..]] {
            assert_ne!(key, *blake3::hash(plain).as_bytes());
        }
    }
}

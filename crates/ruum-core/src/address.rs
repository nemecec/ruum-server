//! Shared client-address normalization and prefix bucketing for rate limits.
//!
//! - IPv4-mapped IPv6 addresses are normalized to IPv4 via [`IpAddr::to_canonical`].
//! - Local proxies are loopback or private addresses (IPv4 RFC 1918 / loopback, IPv6 ULA /
//!   loopback).
//! - Address buckets group IPv4 by `/32` (`Prefix::Host`), IPv6 by `/64` (`Prefix::Host`), and
//!   IPv6 by `/48` (`Prefix::Network`; IPv4 has no network bucket).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Whether `ip` is a local proxy (loopback or private).
pub fn is_proxy(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// A prefix level of an address that a rate-limit bucket counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Prefix {
    /// An IPv4 address (`/32`) or an IPv6 `/64`.
    Host,
    /// An IPv6 `/48` (none for IPv4).
    Network,
}

/// Masks `v6` to its leading `bits` bits (in network byte order).
pub fn mask_v6(v6: Ipv6Addr, bits: u32) -> [u8; 16] {
    let mask = if bits == 0 {
        0
    } else if bits >= 128 {
        u128::MAX
    } else {
        u128::MAX << (128 - bits)
    };
    (u128::from(v6) & mask).to_be_bytes()
}

/// Normalized address bucket for in-memory rate-limit counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddressBucket {
    /// An IPv4 `/32` address.
    V4(Ipv4Addr),
    /// An IPv6 `/64` prefix.
    V6Slash64([u8; 16]),
    /// An IPv6 `/48` prefix.
    V6Slash48([u8; 16]),
}

/// Returns the bucket for `addr` at `prefix`, or `None` for [`Prefix::Network`] on IPv4.
pub fn bucket(addr: IpAddr, prefix: Prefix) -> Option<AddressBucket> {
    match (addr.to_canonical(), prefix) {
        (IpAddr::V4(v4), Prefix::Host) => Some(AddressBucket::V4(v4)),
        (IpAddr::V4(_), Prefix::Network) => None,
        (IpAddr::V6(v6), Prefix::Host) => Some(AddressBucket::V6Slash64(mask_v6(v6, 64))),
        (IpAddr::V6(v6), Prefix::Network) => Some(AddressBucket::V6Slash48(mask_v6(v6, 48))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn proxy_detection_handles_v4_v6_and_mapped() {
        for p in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
        ] {
            assert!(is_proxy(ip(p)), "{p}");
        }
        for pub_ip in ["203.0.113.7", "2001:db8::1", "::ffff:203.0.113.7"] {
            assert!(!is_proxy(ip(pub_ip)), "{pub_ip}");
        }
    }

    #[test]
    fn buckets_normalize_ipv4_mapped_and_ipv6_prefixes() {
        assert_eq!(
            bucket(ip("203.0.113.7"), Prefix::Host),
            bucket(ip("::ffff:203.0.113.7"), Prefix::Host)
        );
        assert_eq!(bucket(ip("203.0.113.7"), Prefix::Network), None);
        assert_eq!(
            bucket(ip("2001:db8:1:2::1"), Prefix::Host),
            bucket(ip("2001:db8:1:2:ffff::9"), Prefix::Host)
        );
        assert_ne!(
            bucket(ip("2001:db8:1:2::1"), Prefix::Host),
            bucket(ip("2001:db8:1:3::1"), Prefix::Host)
        );
        assert_eq!(
            bucket(ip("2001:db8:1:2::1"), Prefix::Network),
            bucket(ip("2001:db8:1:ff00::1"), Prefix::Network)
        );
        assert_ne!(
            bucket(ip("2001:db8:1:2::1"), Prefix::Network),
            bucket(ip("2001:db8:2:2::1"), Prefix::Network)
        );
        assert_ne!(
            bucket(ip("2001:db8:1::"), Prefix::Host),
            bucket(ip("2001:db8:1::"), Prefix::Network)
        );
    }
}

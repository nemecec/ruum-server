//! DNS resolution for custom domain verification (card W-5).
//!
//! [`DomainResolver`] is the module border: [`MemoryDomainResolver`] answers from an in-memory map
//! in tests, and [`DnsDomainResolver`] sends real RFC 1035 `TXT` and `CNAME` queries over UDP
//! (falling back to TCP when truncated) with a strict per-query timeout, never on the request path.

use crate::error::{Error, Result};
use async_trait::async_trait;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

/// Default timeout per DNS query.
pub const DNS_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of compression pointer hops when decoding a DNS name (guards against loops).
const MAX_NAME_JUMPS: usize = 32;
/// Maximum DNS UDP packet buffer size (EDNS0 / RFC 1035).
const MAX_UDP_PACKET: usize = 4096;
/// Maximum DNS TCP message length we accept.
const MAX_TCP_PACKET: usize = 65_535;

/// DNS record type codes (RFC 1035).
const QTYPE_CNAME: u16 = 5;
const QTYPE_TXT: u16 = 16;
const QCLASS_IN: u16 = 1;

/// Resolves the DNS records needed to prove ownership and routing of a custom domain.
#[async_trait]
pub trait DomainResolver: Send + Sync {
    /// Returns all `TXT` record values for `name` (for example `_ruum-challenge.plants.example.ee`).
    /// An `NXDOMAIN` or empty answer returns `Ok(Vec::new())`.
    async fn lookup_txt(&self, name: &str) -> Result<Vec<String>>;

    /// Returns all `CNAME` target host names (lower-case, without a trailing dot) for `name`
    /// (for example `plants.example.ee`). An `NXDOMAIN` or empty answer returns `Ok(Vec::new())`.
    async fn lookup_cname(&self, name: &str) -> Result<Vec<String>>;
}

// ---------------------------------------------------------------------------- in-memory fake

#[derive(Default)]
struct MemoryRecords {
    txt: HashMap<String, Vec<String>>,
    cname: HashMap<String, Vec<String>>,
    /// Optional forced error per lower-cased name (simulates a DNS timeout or unreachable server).
    errors: HashMap<String, String>,
}

/// An in-memory [`DomainResolver`] for unit and integration tests.
#[derive(Default)]
pub struct MemoryDomainResolver {
    state: Mutex<MemoryRecords>,
}

impl MemoryDomainResolver {
    pub fn new() -> Self {
        Self::default()
    }

    fn key(name: &str) -> String {
        name.trim().trim_end_matches('.').to_ascii_lowercase()
    }

    /// Sets the `TXT` values returned for `name`.
    pub fn set_txt(&self, name: &str, values: Vec<String>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let k = Self::key(name);
        s.errors.remove(&k);
        s.txt.insert(k, values);
    }

    /// Removes all `TXT` values for `name`.
    pub fn clear_txt(&self, name: &str) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.txt.remove(&Self::key(name));
    }

    /// Sets the `CNAME` targets returned for `name`.
    pub fn set_cname(&self, name: &str, targets: Vec<String>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let k = Self::key(name);
        s.errors.remove(&k);
        let normalized = targets.into_iter().map(|t| Self::key(&t)).collect();
        s.cname.insert(k, normalized);
    }

    /// Removes all `CNAME` targets for `name`.
    pub fn clear_cname(&self, name: &str) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.cname.remove(&Self::key(name));
    }

    /// Makes lookups for `name` fail with an internal error.
    pub fn set_error(&self, name: &str, message: impl Into<String>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.errors.insert(Self::key(name), message.into());
    }

    /// Clears a forced error for `name`.
    pub fn clear_error(&self, name: &str) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.errors.remove(&Self::key(name));
    }
}

#[async_trait]
impl DomainResolver for MemoryDomainResolver {
    async fn lookup_txt(&self, name: &str) -> Result<Vec<String>> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let k = Self::key(name);
        if let Some(msg) = s.errors.get(&k) {
            return Err(Error::Internal(msg.clone()));
        }
        Ok(s.txt.get(&k).cloned().unwrap_or_default())
    }

    async fn lookup_cname(&self, name: &str) -> Result<Vec<String>> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let k = Self::key(name);
        if let Some(msg) = s.errors.get(&k) {
            return Err(Error::Internal(msg.clone()));
        }
        Ok(s.cname.get(&k).cloned().unwrap_or_default())
    }
}

// ---------------------------------------------------------------------------- real DNS resolver

/// Real RFC 1035 DNS resolver for `TXT` and `CNAME` queries over UDP (with TCP fallback when
/// truncated), bounded by [`Self::timeout`].
#[derive(Clone, Debug)]
pub struct DnsDomainResolver {
    servers: Vec<SocketAddr>,
    timeout: Duration,
}

impl DnsDomainResolver {
    /// Creates a resolver using the given DNS server addresses and per-query timeout.
    pub fn new(servers: Vec<SocketAddr>, timeout: Duration) -> Self {
        Self { servers, timeout }
    }

    /// Builds a resolver from `RUUM_DNS_SERVERS` (comma-separated `ip` or `ip:port`), or else
    /// from `/etc/resolv.conf`. Falls back to an empty server list if neither yields one (queries
    /// then fail cleanly with an error rather than panicking).
    pub fn from_env() -> Self {
        let servers = std::env::var("RUUM_DNS_SERVERS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| parse_server_list(&v))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(read_resolv_conf);
        Self {
            servers,
            timeout: DNS_TIMEOUT,
        }
    }

    async fn query(&self, name: &str, qtype: u16) -> Result<Vec<u8>> {
        if self.servers.is_empty() {
            return Err(Error::Internal(
                "no DNS servers configured (set RUUM_DNS_SERVERS or /etc/resolv.conf)".into(),
            ));
        }
        let tx_id: u16 = rand::random();
        let packet = encode_query(tx_id, name, qtype)?;
        let mut last_err: Option<Error> = None;
        for &server in &self.servers {
            match tokio::time::timeout(self.timeout, exchange(server, tx_id, &packet)).await {
                Ok(Ok(resp)) => return Ok(resp),
                Ok(Err(e)) => last_err = Some(e),
                Err(_) => {
                    last_err = Some(Error::Internal(format!(
                        "DNS query timed out after {}ms",
                        self.timeout.as_millis()
                    )));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| Error::Internal("DNS query failed".into())))
    }
}

#[async_trait]
impl DomainResolver for DnsDomainResolver {
    async fn lookup_txt(&self, name: &str) -> Result<Vec<String>> {
        let resp = self.query(name, QTYPE_TXT).await?;
        parse_txt_response(&resp, name)
    }

    async fn lookup_cname(&self, name: &str) -> Result<Vec<String>> {
        let resp = self.query(name, QTYPE_CNAME).await?;
        parse_cname_response(&resp, name)
    }
}

/// Parses a comma- or whitespace-separated list of DNS server addresses (`ip` or `ip:port`).
pub fn parse_server_list(raw: &str) -> Vec<SocketAddr> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .filter_map(|entry| {
            if let Ok(addr) = entry.parse::<SocketAddr>() {
                Some(addr)
            } else if let Ok(ip) = entry.parse::<IpAddr>() {
                Some(SocketAddr::new(ip, 53))
            } else {
                None
            }
        })
        .collect()
}

/// Reads `nameserver` entries from `/etc/resolv.conf`.
pub fn read_resolv_conf() -> Vec<SocketAddr> {
    let Ok(text) = std::fs::read_to_string("/etc/resolv.conf") else {
        return Vec::new();
    };
    parse_resolv_conf(&text)
}

fn parse_resolv_conf(text: &str) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let mut parts = line.split_whitespace();
        if parts.next() == Some("nameserver")
            && let Some(raw_ip) = parts.next()
        {
            // Strip any IPv6 zone identifier (e.g. `fe80::1%eth0`).
            let ip_str = raw_ip.split('%').next().unwrap_or(raw_ip);
            if let Ok(ip) = ip_str.parse::<IpAddr>() {
                out.push(SocketAddr::new(ip, 53));
            }
        }
    }
    out
}

async fn exchange(server: SocketAddr, tx_id: u16, packet: &[u8]) -> Result<Vec<u8>> {
    let bind_addr = match server {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let sock = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| Error::Internal(format!("DNS UDP bind failed: {e}")))?;
    sock.connect(server)
        .await
        .map_err(|e| Error::Internal(format!("DNS UDP connect failed: {e}")))?;
    sock.send(packet)
        .await
        .map_err(|e| Error::Internal(format!("DNS UDP send failed: {e}")))?;
    let mut buf = vec![0u8; MAX_UDP_PACKET];
    let n = sock
        .recv(&mut buf)
        .await
        .map_err(|e| Error::Internal(format!("DNS UDP recv failed: {e}")))?;
    buf.truncate(n);
    if buf.len() < 12 {
        return Err(Error::Internal("DNS response too short".into()));
    }
    let resp_id = u16::from_be_bytes([buf[0], buf[1]]);
    if resp_id != tx_id {
        return Err(Error::Internal("DNS transaction ID mismatch".into()));
    }
    // TC (truncation) bit: retry over TCP.
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    if (flags & 0x0200) != 0 {
        return exchange_tcp(server, tx_id, packet).await;
    }
    Ok(buf)
}

async fn exchange_tcp(server: SocketAddr, tx_id: u16, packet: &[u8]) -> Result<Vec<u8>> {
    let len = u16::try_from(packet.len())
        .map_err(|_| Error::Internal("DNS query packet too large".into()))?;
    let mut stream = TcpStream::connect(server)
        .await
        .map_err(|e| Error::Internal(format!("DNS TCP connect failed: {e}")))?;
    stream
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|e| Error::Internal(format!("DNS TCP write failed: {e}")))?;
    stream
        .write_all(packet)
        .await
        .map_err(|e| Error::Internal(format!("DNS TCP write failed: {e}")))?;
    let mut hdr = [0u8; 2];
    stream
        .read_exact(&mut hdr)
        .await
        .map_err(|e| Error::Internal(format!("DNS TCP read failed: {e}")))?;
    let resp_len = usize::from(u16::from_be_bytes(hdr));
    if !(12..=MAX_TCP_PACKET).contains(&resp_len) {
        return Err(Error::Internal("DNS TCP response length invalid".into()));
    }
    let mut buf = vec![0u8; resp_len];
    stream
        .read_exact(&mut buf)
        .await
        .map_err(|e| Error::Internal(format!("DNS TCP read failed: {e}")))?;
    let resp_id = u16::from_be_bytes([buf[0], buf[1]]);
    if resp_id != tx_id {
        return Err(Error::Internal("DNS TCP transaction ID mismatch".into()));
    }
    Ok(buf)
}

/// Encodes a standard recursive RFC 1035 DNS query packet (with EDNS0 OPT record for 4096-byte
/// UDP responses).
pub(crate) fn encode_query(tx_id: u16, name: &str, qtype: u16) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&tx_id.to_be_bytes());
    out.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1 (recursion desired)
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    out.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    out.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    out.extend_from_slice(&1u16.to_be_bytes()); // ARCOUNT=1 (EDNS0 OPT)

    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(Error::Internal("DNS name is empty or too long".into()));
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return Err(Error::Internal("DNS label is invalid".into()));
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0); // root label
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&QCLASS_IN.to_be_bytes());

    // EDNS0 OPT pseudo-RR (RFC 6891): root name, type=41, UDP payload=4096, ext RCODE/flags=0, RDLEN=0.
    out.push(0);
    out.extend_from_slice(&41u16.to_be_bytes());
    out.extend_from_slice(&(MAX_UDP_PACKET as u16).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    Ok(out)
}

/// Decodes a DNS name starting at `offset`, returning `(lower_cased_name, next_offset)`.
fn decode_name(msg: &[u8], start: usize) -> Result<(String, usize)> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut next_offset: Option<usize> = None;
    let mut jumps = 0usize;

    loop {
        if pos >= msg.len() {
            return Err(Error::Internal("DNS name truncated".into()));
        }
        let len = msg[pos];
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= msg.len() {
                return Err(Error::Internal("DNS compression pointer truncated".into()));
            }
            let ptr = usize::from(u16::from_be_bytes([len & 0x3F, msg[pos + 1]]));
            if ptr >= msg.len() {
                return Err(Error::Internal(
                    "DNS compression pointer out of bounds".into(),
                ));
            }
            if next_offset.is_none() {
                next_offset = Some(pos + 2);
            }
            jumps += 1;
            if jumps > MAX_NAME_JUMPS {
                return Err(Error::Internal("DNS compression pointer loop".into()));
            }
            pos = ptr;
        } else if (len & 0xC0) != 0 {
            return Err(Error::Internal("DNS unknown label type".into()));
        } else if len == 0 {
            let end = next_offset.unwrap_or(pos + 1);
            return Ok((labels.join("."), end));
        } else {
            let l = usize::from(len);
            pos += 1;
            if pos + l > msg.len() {
                return Err(Error::Internal("DNS label extends past packet".into()));
            }
            let s = std::str::from_utf8(&msg[pos..pos + l])
                .map_err(|_| Error::Internal("DNS label is not valid UTF-8".into()))?;
            labels.push(s.to_ascii_lowercase());
            pos += l;
        }
    }
}

struct AnswerRecord<'a> {
    name: String,
    rtype: u16,
    rclass: u16,
    rdata: &'a [u8],
    rdata_offset: usize,
}

fn parse_answers(msg: &[u8]) -> Result<Vec<AnswerRecord<'_>>> {
    if msg.len() < 12 {
        return Err(Error::Internal("DNS response header truncated".into()));
    }
    let flags = u16::from_be_bytes([msg[2], msg[3]]);
    if (flags & 0x8000) == 0 {
        return Err(Error::Internal("DNS packet is not a response".into()));
    }
    let rcode = flags & 0x000F;
    // RCODE 3 (NXDOMAIN): no records.
    if rcode == 3 {
        return Ok(Vec::new());
    }
    if rcode != 0 {
        return Err(Error::Internal(format!(
            "DNS server returned RCODE {rcode}"
        )));
    }
    let qdcount = usize::from(u16::from_be_bytes([msg[4], msg[5]]));
    let ancount = usize::from(u16::from_be_bytes([msg[6], msg[7]]));

    let mut pos = 12usize;
    for _ in 0..qdcount {
        let (_, next) = decode_name(msg, pos)?;
        if next + 4 > msg.len() {
            return Err(Error::Internal("DNS question truncated".into()));
        }
        pos = next + 4;
    }

    let mut answers = Vec::with_capacity(ancount.min(64));
    for _ in 0..ancount {
        let (name, next) = decode_name(msg, pos)?;
        if next + 10 > msg.len() {
            return Err(Error::Internal("DNS answer header truncated".into()));
        }
        let rtype = u16::from_be_bytes([msg[next], msg[next + 1]]);
        let rclass = u16::from_be_bytes([msg[next + 2], msg[next + 3]]);
        let rdlen = usize::from(u16::from_be_bytes([msg[next + 8], msg[next + 9]]));
        let rdata_offset = next + 10;
        if rdata_offset + rdlen > msg.len() {
            return Err(Error::Internal("DNS answer RDATA truncated".into()));
        }
        answers.push(AnswerRecord {
            name,
            rtype,
            rclass,
            rdata: &msg[rdata_offset..rdata_offset + rdlen],
            rdata_offset,
        });
        pos = rdata_offset + rdlen;
    }
    Ok(answers)
}

pub(crate) fn parse_txt_response(msg: &[u8], wanted_name: &str) -> Result<Vec<String>> {
    let wanted = wanted_name
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let answers = parse_answers(msg)?;
    let mut out = Vec::new();
    for ans in answers {
        if ans.rclass != QCLASS_IN || ans.rtype != QTYPE_TXT {
            continue;
        }
        if ans.name != wanted {
            continue;
        }
        // RFC 1035 section 3.3.14: a TXT RDATA is one or more <character-string> chunks
        // (1-byte length prefix followed by that many bytes), concatenated.
        let mut p = 0usize;
        let mut text = String::new();
        while p < ans.rdata.len() {
            let chunk_len = usize::from(ans.rdata[p]);
            p += 1;
            if p + chunk_len > ans.rdata.len() {
                return Err(Error::Internal("DNS TXT chunk extends past RDATA".into()));
            }
            if let Ok(s) = std::str::from_utf8(&ans.rdata[p..p + chunk_len]) {
                text.push_str(s);
            }
            p += chunk_len;
        }
        out.push(text);
    }
    Ok(out)
}

pub(crate) fn parse_cname_response(msg: &[u8], wanted_name: &str) -> Result<Vec<String>> {
    let wanted = wanted_name
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let answers = parse_answers(msg)?;
    let mut out = Vec::new();
    for ans in answers {
        if ans.rclass != QCLASS_IN || ans.rtype != QTYPE_CNAME {
            continue;
        }
        if ans.name != wanted {
            continue;
        }
        let (target, _) = decode_name(msg, ans.rdata_offset)?;
        if !target.is_empty() {
            out.push(target);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_parse_txt_and_cname_responses() {
        let query = encode_query(0x1234, "_ruum-challenge.plants.example.ee", QTYPE_TXT).unwrap();
        assert_eq!(&query[0..2], &[0x12, 0x34]);

        // Build a synthetic TXT response with a compression pointer and two chunks.
        let mut resp = Vec::new();
        resp.extend_from_slice(&0x1234u16.to_be_bytes());
        resp.extend_from_slice(&0x8180u16.to_be_bytes()); // QR=1, RD=1, RA=1, RCODE=0
        resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
        resp.extend_from_slice(&1u16.to_be_bytes()); // ANCOUNT=1
        resp.extend_from_slice(&0u16.to_be_bytes());
        resp.extend_from_slice(&0u16.to_be_bytes());
        // Question at offset 12: _ruum-challenge.plants.example.ee
        for label in ["_ruum-challenge", "plants", "example", "ee"] {
            resp.push(label.len() as u8);
            resp.extend_from_slice(label.as_bytes());
        }
        resp.push(0);
        resp.extend_from_slice(&QTYPE_TXT.to_be_bytes());
        resp.extend_from_slice(&QCLASS_IN.to_be_bytes());
        // Answer: pointer to offset 12 (0xC00C)
        resp.extend_from_slice(&[0xC0, 0x0C]);
        resp.extend_from_slice(&QTYPE_TXT.to_be_bytes());
        resp.extend_from_slice(&QCLASS_IN.to_be_bytes());
        resp.extend_from_slice(&60u32.to_be_bytes()); // TTL
        let part1 = b"ruum-verify=";
        let part2 = b"abc123token";
        let rdlen = (1 + part1.len() + 1 + part2.len()) as u16;
        resp.extend_from_slice(&rdlen.to_be_bytes());
        resp.push(part1.len() as u8);
        resp.extend_from_slice(part1);
        resp.push(part2.len() as u8);
        resp.extend_from_slice(part2);

        let txts = parse_txt_response(&resp, "_ruum-challenge.plants.example.ee").unwrap();
        assert_eq!(txts, vec!["ruum-verify=abc123token"]);

        // CNAME response
        let mut cresp = Vec::new();
        cresp.extend_from_slice(&0x4321u16.to_be_bytes());
        cresp.extend_from_slice(&0x8180u16.to_be_bytes());
        cresp.extend_from_slice(&1u16.to_be_bytes());
        cresp.extend_from_slice(&1u16.to_be_bytes());
        cresp.extend_from_slice(&0u16.to_be_bytes());
        cresp.extend_from_slice(&0u16.to_be_bytes());
        for label in ["plants", "example", "ee"] {
            cresp.push(label.len() as u8);
            cresp.extend_from_slice(label.as_bytes());
        }
        cresp.push(0);
        cresp.extend_from_slice(&QTYPE_CNAME.to_be_bytes());
        cresp.extend_from_slice(&QCLASS_IN.to_be_bytes());
        cresp.extend_from_slice(&[0xC0, 0x0C]);
        cresp.extend_from_slice(&QTYPE_CNAME.to_be_bytes());
        cresp.extend_from_slice(&QCLASS_IN.to_be_bytes());
        cresp.extend_from_slice(&300u32.to_be_bytes());
        let mut target = Vec::new();
        for label in ["edge", "apps", "staging", "ruumapps", "net"] {
            target.push(label.len() as u8);
            target.extend_from_slice(label.as_bytes());
        }
        target.push(0);
        cresp.extend_from_slice(&(target.len() as u16).to_be_bytes());
        cresp.extend_from_slice(&target);

        let cnames = parse_cname_response(&cresp, "plants.example.ee").unwrap();
        assert_eq!(cnames, vec!["edge.apps.staging.ruumapps.net"]);
    }

    #[test]
    fn compression_pointer_loop_is_rejected() {
        // Packet with a self-referencing pointer at offset 12.
        let mut msg = vec![0u8; 14];
        msg[12] = 0xC0;
        msg[13] = 0x0C;
        assert!(decode_name(&msg, 12).is_err());
    }

    #[test]
    fn nxdomain_returns_empty() {
        let mut resp = vec![0u8; 12];
        resp[2] = 0x81;
        resp[3] = 0x83; // RCODE=3 (NXDOMAIN)
        assert!(
            parse_txt_response(&resp, "x.example.test")
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_cname_response(&resp, "x.example.test")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn resolv_conf_and_server_list_parse() {
        let conf = "# comment\nsearch example.local\nnameserver 1.1.1.1\nnameserver 2606:4700:4700::1111 # v6\nnameserver fe80::1%eth0\n";
        let addrs = parse_resolv_conf(conf);
        assert_eq!(addrs.len(), 3);
        assert_eq!(addrs[0], "1.1.1.1:53".parse::<SocketAddr>().unwrap());
        assert_eq!(
            addrs[1],
            "[2606:4700:4700::1111]:53".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(addrs[2], "[fe80::1]:53".parse::<SocketAddr>().unwrap());

        let list = parse_server_list("8.8.8.8, 127.0.0.1:5353");
        assert_eq!(
            list,
            vec![
                "8.8.8.8:53".parse::<SocketAddr>().unwrap(),
                "127.0.0.1:5353".parse::<SocketAddr>().unwrap(),
            ]
        );
    }
}

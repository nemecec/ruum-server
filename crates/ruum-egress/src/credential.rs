//! The credential of a pod's network (backlog I6-17): `Proxy-Authorization: Basic` with the
//! password that the runtime driver gave the pod at its start, for example through
//! `HTTPS_PROXY=http://ruum:<credential>@ruum-egress:3128`. The proxy holds only its SHA-256.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

/// Whether `given` hashes to `want`. Constant time: every byte of the digests is compared.
pub fn digest_matches(given: &[u8], want: &[u8; 32]) -> bool {
    let d: [u8; 32] = Sha256::digest(given).into();
    d.iter().zip(want).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Whether the request head carries exactly one `Proxy-Authorization` header, and it is the
/// credential with the digest `want`.
pub fn proxy_credential_ok(head: &str, want: &[u8; 32]) -> bool {
    let mut found = head.lines().skip(1).filter_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.eq_ignore_ascii_case("proxy-authorization")
            .then(|| value.trim())
    });
    let (Some(value), None) = (found.next(), found.next()) else {
        return false;
    };
    let Some((scheme, encoded)) = value.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return false;
    }
    let Ok(pair) = STANDARD.decode(encoded.trim()) else {
        return false;
    };
    let Some(colon) = pair.iter().position(|b| *b == b':') else {
        return false;
    };
    digest_matches(&pair[colon + 1..], want)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_credential_passes() {
        let want: [u8; 32] = Sha256::digest(b"secret").into();
        let head = |h: &str| format!("CONNECT a.example:443 HTTP/1.1\r\nHost: a\r\n{h}\r\n");
        let basic = |s: &str| STANDARD.encode(s);
        let good = basic("ruum:secret");
        for ok in [
            format!("Proxy-Authorization: Basic {good}\r\n"),
            format!("proxy-authorization:basic {good}\r\n"),
        ] {
            assert!(proxy_credential_ok(&head(&ok), &want), "{ok}");
        }
        for bad in [
            String::new(),
            format!("Authorization: Basic {good}\r\n"),
            format!("Proxy-Authorization: Bearer {good}\r\n"),
            format!("Proxy-Authorization: {good}\r\n"),
            "Proxy-Authorization: Basic secret\r\n".to_owned(),
            format!("Proxy-Authorization: Basic {}\r\n", basic("secret")),
            format!("Proxy-Authorization: Basic {}\r\n", basic("ruum:")),
            format!("Proxy-Authorization: Basic {}\r\n", basic("ruum:secret2")),
            // Two headers: which one counts is not the client's choice.
            format!("Proxy-Authorization: Basic {good}\r\nProxy-Authorization: Basic {good}\r\n"),
        ] {
            assert!(!proxy_credential_ok(&head(&bad), &want), "{bad}");
        }
        // Not from the request line.
        let line = format!("Proxy-Authorization: Basic {good}\r\n\r\n");
        assert!(!proxy_credential_ok(&line, &want));
    }
}

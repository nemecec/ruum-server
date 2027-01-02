//! The check of every setting before anything reads it ([`check`]).
//!
//! The rule: a setting that is not set has its documented default. A setting that is set but
//! empty, is no text, or has a value that its reader does not know, stops the start with its name
//! and never its value. It stands for a mistake (a Secret without its key, a variable that did not
//! expand, a typing error), so it must not count as "not set": that could open what the setting
//! closes, or put a memory store in place of a real one.
//!
//! Only a list may be empty ([`EMPTY_CLOSES`]), and an empty list closes: nobody can sign up,
//! nobody is a platform admin.
//!
//! The names are those of `env-names.txt`, so a new setting is under the rule from its first day.
//! The readers in the other crates keep their own lenient reading, which this check makes strict
//! for the server. The names of one kind stand together in one string: the staging test
//! `server-env.sh` reads each quoted name as "the server reads this", which only a reader may say.

use anyhow::Context as _;
use std::ffi::OsString;

/// Every name that the server reads (`<NAME> required|optional|test`).
const NAMES: &str = include_str!("../env-names.txt");

/// Lists that may be empty: then no address may sign up, and nobody is a platform admin.
const EMPTY_CLOSES: &str =
    "RUUM_SIGNUP_ALLOWED_EMAILS RUUM_SIGNUP_ALLOWED_UNVERIFIED_EMAILS RUUM_PLATFORM_ADMINS";

/// Settings with another name for the same value (the laptop stack): both are checked.
const ALSO: &str = "SPICEDB_PRESHARED_KEY S3_ENDPOINT S3_REGION S3_BUCKET S3_ACCESS_KEY_ID \
    S3_SECRET_ACCESS_KEY S3_FORCE_PATH_STYLE";

const SWITCHES: &str = "RUUM_APPS_ALWAYS_ON RUUM_APPS_CUSTOM_DOMAINS RUUM_APP_VERSION_RECLAIM \
    RUUM_APP_TOMBSTONE_ERASE RUUM_STATIC_DELETE_LEGACY RUUM_APP_EVENTS RUUM_APP_START_CHECK";
const TRUE_OR_FALSE: &str = "RUUM_APPS_END_OLD_PREVIEWS RUUM_PEER_TENANT_ALSO_INTERNAL";
/// Numbers above zero whose readers fall back to a default without a word.
const NUMBERS: &str = "RUUM_APP_DB_BRANCH_WAIT_SECS RUUM_DATA_APP_TENANT_SHARE \
    RUUM_DATABASE_RESTORE_POINT_CAP RUUM_DB_MAX_CONNECTIONS";
const PORTS: &str = "RUUM_DATA_APP_PORT";
const PATH_STYLE: &str = "RUUM_S3_FORCE_PATH_STYLE S3_FORCE_PATH_STYLE";
const SSL_MODES: &str = "RUUM_APP_DB_SSLMODE";
const HOSTS: &str = "RUUM_APPS_DOMAIN RUUM_APPS_CUSTOM_DOMAIN_CNAME";
const HOST_LISTS: &str = "RUUM_APPS_FORBIDDEN_DOMAINS";
const ADDRESS_LISTS: &str = "RUUM_DNS_SERVERS";

/// Names that count only together: one alone would leave a store in memory or a sign-in off.
/// `/`: the other name of the same setting.
const TOGETHER: [&str; 4] = [
    "RUUM_S3_BUCKET/S3_BUCKET RUUM_S3_ACCESS_KEY_ID/S3_ACCESS_KEY_ID \
     RUUM_S3_SECRET_ACCESS_KEY/S3_SECRET_ACCESS_KEY",
    "RUUM_OIDC_ISSUER RUUM_OIDC_CLIENT_ID",
    "RUUM_OPENBAO_ADDR RUUM_OPENBAO_TOKEN",
    "RUUM_LOKI_URL RUUM_MIMIR_URL RUUM_TEMPO_URL",
];
/// Settings that mean nothing without the first name of a group: `<name> <needs>`.
const NEEDS: [&str; 4] = [
    "RUUM_STATIC_S3_BUCKET RUUM_S3_BUCKET/S3_BUCKET",
    "RUUM_S3_ENDPOINT RUUM_S3_BUCKET/S3_BUCKET",
    "RUUM_OIDC_CLIENT_SECRET RUUM_OIDC_ISSUER",
    "RUUM_OPENBAO_TRANSIT_MOUNT RUUM_OPENBAO_ADDR",
];

fn is_host(v: &str) -> bool {
    let v = v.trim_matches('.');
    !v.is_empty()
        && v.len() <= 253
        && v.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
}

/// Whether `v` has at least one entry and `ok` holds for each.
fn each(v: &str, ok: impl Fn(&str) -> bool) -> bool {
    let mut entries = v
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|e| !e.is_empty())
        .peekable();
    entries.peek().is_some() && entries.all(ok)
}

fn one_of(v: &str, known: &[&str]) -> bool {
    known.contains(&v.to_ascii_lowercase().as_str())
}

/// Checks the settings of `get` against the rule of this module.
pub fn check(get: impl Fn(&str) -> Option<OsString>) -> anyhow::Result<()> {
    let set = |names: &str| names.split('/').any(|n| get(n).is_some());
    let listed = NAMES
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(' '))
        .filter(|(_, class)| *class != "test")
        .map(|(name, _)| name);
    for name in listed.chain(ALSO.split_whitespace()) {
        if EMPTY_CLOSES.split_whitespace().any(|n| n == name) {
            anyhow::ensure!(
                get(name).is_none_or(|v| v.to_str().is_some()),
                "{name} cannot be read: it is not UTF-8 text"
            );
        } else {
            ruum_core::process::setting_of(name, get(name)).map_err(anyhow::Error::msg)?;
        }
    }

    // Every value below is text now, and not empty.
    let known = |names: &str, what: &str, ok: &dyn Fn(&str) -> bool| -> anyhow::Result<()> {
        for name in names.split_whitespace() {
            if let Some(v) = get(name).and_then(|v| v.into_string().ok()) {
                anyhow::ensure!(ok(v.trim()), "{name} must be {what}");
            }
        }
        Ok(())
    };
    known(SWITCHES, "on or off", &|v| {
        one_of(v, &["on", "true", "1", "yes", "off", "false", "0", "no"])
    })?;
    known(TRUE_OR_FALSE, "true or false", &|v| {
        one_of(v, &["true", "false"])
    })?;
    // Its reader knows these spellings only, in lower case.
    known(PATH_STYLE, "true or false", &|v| {
        ["1", "true", "yes", "0", "false", "no"].contains(&v)
    })?;
    known(NUMBERS, "a number above zero", &|v| {
        v.parse::<u32>().is_ok_and(|n| n > 0)
    })?;
    known(PORTS, "a port", &|v| v.parse::<u16>().is_ok_and(|n| n > 0))?;
    known(SSL_MODES, "an sslmode of libpq", &|v| {
        [
            "disable",
            "allow",
            "prefer",
            "require",
            "verify-ca",
            "verify-full",
        ]
        .contains(&v)
    })?;
    known(HOSTS, "a host name", &is_host)?;
    known(HOST_LISTS, "a list of host names", &|v| each(v, is_host))?;
    known(
        ADDRESS_LISTS,
        "a list of <address> or <address>:<port>",
        &|v| {
            each(v, |e| {
                e.parse::<std::net::SocketAddr>().is_ok() || e.parse::<std::net::IpAddr>().is_ok()
            })
        },
    )?;

    for group in TOGETHER {
        let names: Vec<_> = group.split_whitespace().collect();
        if let Some(missing) = names.iter().find(|n| !set(n))
            && let Some(there) = names.iter().find(|n| set(n))
        {
            anyhow::bail!("{there} is set but {missing} is not: they are set together");
        }
    }
    for pair in NEEDS {
        let (name, needs) = pair.split_once(' ').context("a pair of names")?;
        anyhow::ensure!(!set(name) || set(needs), "{name} is set but {needs} is not");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(pairs: &[(&str, &str)]) -> Result<(), String> {
        check(|name| {
            pairs
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| OsString::from(v))
        })
        .map_err(|e| format!("{e:#}"))
    }

    fn names() -> Vec<&'static str> {
        NAMES
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.ends_with(" test"))
            .map(|l| l.split(' ').next().unwrap())
            .chain(ALSO.split_whitespace())
            .collect()
    }

    /// Every setting of the server, not a chosen few.
    #[test]
    fn a_setting_that_is_set_but_empty_stops_the_start() {
        assert!(names().len() > 100);
        assert_eq!(checked(&[]), Ok(()));
        for name in names() {
            for empty in ["", "  "] {
                let got = checked(&[(name, empty)]);
                if EMPTY_CLOSES.contains(name) {
                    assert_eq!(got, Ok(()), "{name}");
                } else {
                    let e = got.expect_err(name);
                    assert!(e.starts_with(&format!("{name} is set but empty")), "{e}");
                }
            }
        }
    }

    /// An empty list closes. (The names of the lists that may be empty, and no other list.)
    #[test]
    fn an_empty_list_opens_nothing() {
        for empty in ["", " , ", "none"] {
            let list = ruum_api::signup::EmailAllowList::from_settings(Some(empty), None);
            assert_eq!(list.expect("closed").len(), 0, "{empty:?}");
            let list = ruum_api::signup::EmailAllowList::from_settings(None, Some(empty));
            assert_eq!(list.expect("closed").len(), 0, "{empty:?}");
        }
        let admins = ruum_core::admin::PlatformAdmins::parse(Some("")).unwrap();
        assert!(admins.is_empty());
        for list in ["RUUM_APPS_FORBIDDEN_DOMAINS", "RUUM_DNS_SERVERS"] {
            assert!(checked(&[(list, ",")]).is_err(), "{list}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_setting_that_is_no_text_stops_the_start() {
        use std::os::unix::ffi::OsStringExt as _;
        for name in names() {
            let e = check(|n| (n == name).then(|| OsString::from_vec(b"hidden\xff".to_vec())))
                .expect_err(name)
                .to_string();
            assert!(e.starts_with(&format!("{name} cannot be read")), "{e}");
            assert!(!e.contains("hidden"), "{e}");
        }
    }

    #[test]
    fn a_value_that_no_reader_knows_stops_the_start_without_the_value() {
        for (names, good, bad) in [
            (
                SWITCHES,
                vec!["on", "OFF", "yes", "0"],
                vec!["enabled", "of"],
            ),
            (TRUE_OR_FALSE, vec!["true", "false"], vec!["on", "ture"]),
            (PATH_STYLE, vec!["true", "0"], vec!["on", "TRUE"]),
            (NUMBERS, vec!["1", "300"], vec!["0", "-1", "ten", "5s"]),
            (PORTS, vec!["6432"], vec!["0", "70000", "x"]),
            (
                SSL_MODES,
                vec!["require", "verify-full"],
                vec!["on", "full"],
            ),
            (
                HOSTS,
                vec!["ruumapps.space"],
                vec!["https://a.b", "a b", "-a"],
            ),
            (HOST_LISTS, vec!["a.b, c.d"], vec!["a.b,https://c.d", ","]),
            (
                ADDRESS_LISTS,
                vec!["10.0.0.1, [::1]:53 1.1.1.1:5353"],
                vec!["10.0.0.1 dns.local", "10.0.0"],
            ),
        ] {
            for name in names.split_whitespace() {
                for v in &good {
                    // `S3_*` alone is half a group; its value is what counts here.
                    assert_eq!(checked(&[(name, v)]), Ok(()), "{name}={v}");
                }
                for v in &bad {
                    let e = checked(&[(name, v)]).expect_err(name);
                    assert!(e.starts_with(&format!("{name} must be")), "{e}");
                    assert!(v.len() < 3 || !e.contains(v), "{e}");
                }
            }
        }
    }

    #[test]
    fn settings_that_go_together_are_set_together() {
        for group in TOGETHER {
            let names: Vec<_> = group
                .split_whitespace()
                .map(|n| n.split('/').next().unwrap())
                .collect();
            let all: Vec<_> = names.iter().map(|n| (*n, "x")).collect();
            assert_eq!(checked(&all), Ok(()), "{group}");
            for (n, name) in names.iter().enumerate() {
                let mut part = all.clone();
                part.remove(n);
                let e = checked(&part).expect_err(group);
                assert!(e.contains(name) && e.contains("set together"), "{e}");
            }
        }
        // One name of each kind makes a whole group.
        assert_eq!(
            checked(&[
                ("S3_BUCKET", "x"),
                ("RUUM_S3_ACCESS_KEY_ID", "x"),
                ("S3_SECRET_ACCESS_KEY", "x"),
                ("RUUM_STATIC_S3_BUCKET", "y"),
            ]),
            Ok(())
        );
        for alone in NEEDS {
            let name = alone.split(' ').next().unwrap();
            assert!(checked(&[(name, "x")]).is_err(), "{name}");
        }
    }
}

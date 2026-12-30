# Rule: WebDAV PUT writers enforce the tenant's remaining storage quota while spooling.
DESCRIPTION="WebDAV Writer::write skips the remaining storage quota check"
FILE="crates/ruum-webdav/src/file.rs"
PERL='s/if self\.max_quota\.is_some_and\(\|cap\| next > cap\) \{/if self.max_quota.is_some_and(|cap| next > cap) && false {/'
TESTS="-p ruum-webdav --lib file::tests::writer_enforces_quota_cap_on_unsized_put -- --exact"
PLACEHOLDER=0

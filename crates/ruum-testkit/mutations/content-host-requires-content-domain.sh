# Rule: GET /c/{token} requires the configured content base host suffix and refuses other hosts.
DESCRIPTION="serve_content_domain accepts hosts outside the configured content domain"
FILE="crates/ruum-api/src/routes/blobs.rs"
PERL='s/if !host\.ends_with\(&format!\("\.\{base\}"\)\) \{/if false {/; s/if host != format!\("\{\}\.\{base\}", claims\.tenant\) \{/if host != format!("{}.{base}", claims.tenant) \&\& host.ends_with(\&base) {/'
TESTS="-p ruum-api --lib routes::blobs::tests::content_urls_work_only_on_the_tenant_content_host -- --exact"
PLACEHOLDER=0

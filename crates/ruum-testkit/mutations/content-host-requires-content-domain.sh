# Rule: GET /c/{token} requires the configured content base host suffix and refuses other hosts.
DESCRIPTION="serve_content_domain accepts hosts outside the configured content domain"
FILE="crates/ruum-api/src/routes/blobs.rs"
PERL='s/let Some\(prefix\) = host\.strip_suffix\(&suffix\) else \{/let Some(prefix) = host.strip_suffix(\&suffix).or(Some("any")) else {/; s/if host != expected_host \{/if host != expected_host && host.ends_with(\&suffix) {/'
TESTS="-p ruum-api --lib routes::blobs::tests::content_urls_work_only_on_the_tenant_content_host -- --exact"
PLACEHOLDER=0

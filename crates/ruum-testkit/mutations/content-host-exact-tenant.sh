# Rule: GET /c/{token} serves content only on the exact content host of the token's tenant.
DESCRIPTION="serve_content_domain accepts another tenant's content host"
FILE="crates/ruum-api/src/routes/blobs.rs"
PERL='s/if host != format!\("\{\}\.\{base\}", claims\.tenant\) \{/if false {/'
TESTS="-p ruum-api --lib routes::blobs::tests::content_urls_work_only_on_the_tenant_content_host -- --exact"
PLACEHOLDER=0

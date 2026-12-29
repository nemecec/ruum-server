# A changed domain keeps the "no such domain" of the activation (backlog T-209) (card GW-FEED).
DESCRIPTION="CoreCache::drop_changed leaves the misses of activate_domain"
FILE="crates/ruum-gateway/src/core_api.rs"
PERL='s/\.drop_where\(move \|host, \(\)\| c\.has_host\(host\)\)/.drop_where(move |host, ()| c.has_host(host) \&\& false)/'
TESTS="-p ruum-gateway --lib invalidations::tests::a_new_domain_drops_the_miss_of_the_lookup_and_of_the_activation -- --exact"
PLACEHOLDER=0

# In a rollout two egress proxies run, each with its own counters (cards I-8 and EGRESS-1).
DESCRIPTION="only the first egress proxy is counted"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/proxies\.iter\(\)\.map\(\|p\| self\.count_proxy/proxies.iter().take(1).map(|p| self.count_proxy/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::every_egress_proxy_is_counted -- --exact"
PLACEHOLDER=0

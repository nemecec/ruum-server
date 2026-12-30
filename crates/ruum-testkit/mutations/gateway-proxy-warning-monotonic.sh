DESCRIPTION="the pause between two proxy warnings follows the wall clock"
FILE="crates/ruum-gateway/src/reports/address.rs"
PERL='s/warning_due\(&LAST_PROXY_WARNING, monotonic_secs\(\)\)/warning_due(\&LAST_PROXY_WARNING, std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs())/'
TESTS="-p ruum-gateway --lib reports::address::tests::the_proxy_warning_comes_at_most_once_a_minute"

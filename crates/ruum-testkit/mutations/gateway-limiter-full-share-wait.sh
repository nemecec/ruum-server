DESCRIPTION="a tenant with a full share is told the wait of another tenant's older window"
FILE="crates/ruum-gateway/src/shares.rs"
PERL='s/\(Some\(held\), _\) => held\.oldest/(Some(_), l) => l.map_or(now, |(_, oldest)| oldest)/'
TESTS="-p ruum-gateway --lib shares::tests::a_full_share_waits_for_the_tenants_own_oldest"

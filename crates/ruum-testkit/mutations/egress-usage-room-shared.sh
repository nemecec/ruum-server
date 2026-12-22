# The egress proxy has no reserved counters (card I-8; Kimi review 2 of I-8, finding 6): one
# tenant with many workloads takes the counters of all.
DESCRIPTION="a full counter table counts nothing of another tenant"
FILE="crates/ruum-egress/src/usage.rs"
PERL='s/map\.len\(\) >= self\.room\.shared && mine >= self\.room\.reserved/map.len() >= self.room.shared/'
TESTS="-p ruum-egress --lib usage::tests::a_tenant_has_a_share_of_the_counters -- --exact"
PLACEHOLDER=0

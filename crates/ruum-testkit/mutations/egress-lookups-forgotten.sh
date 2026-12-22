# A tenant that leaves the egress proxy and comes back has a fresh share of name lookups, while its old
# ones still hold their threads (card EGRESS-1, Kimi review 1, finding 4; RUNTIME-6).
DESCRIPTION="a tenant's stuck lookups are forgotten when it registers again"
FILE="crates/ruum-egress/src/limits.rs"
PERL='s/_tenant: self\.clone\(\),/_tenant: TenantState::new(\&TenantLimits::default()),/'
TESTS="-p ruum-egress stuck_lookups"
PLACEHOLDER=0

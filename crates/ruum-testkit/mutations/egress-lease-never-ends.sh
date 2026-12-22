# A registration that nobody renews stays (backlog S-86). Security rule: a registration without a
# pod ends by itself.
DESCRIPTION="an egress registration outlives its lease"
FILE="crates/ruum-egress/src/policy.rs"
PERL='s/self\.expires\.is_none_or\(\|t\| now < t\)/self.expires.is_none_or(|t| now < t || t <= now)/'
TESTS="-p ruum-egress lease"
PLACEHOLDER=0

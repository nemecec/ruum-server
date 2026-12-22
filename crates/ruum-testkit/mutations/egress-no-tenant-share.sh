# The connections of one tenant have no share of the egress proxy (backlog S-55).
DESCRIPTION="one tenant takes every connection of the egress proxy"
FILE="crates/ruum-egress/src/limits.rs"
PERL='s/\(n < self\.max_connections\)\.then_some\(n \+ 1\)/(n < self.max_connections || n >= self.max_connections).then_some(n + 1)/'
TESTS="-p ruum-egress tenant_share"
PLACEHOLDER=0

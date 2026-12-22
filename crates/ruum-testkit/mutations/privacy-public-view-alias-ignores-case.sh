# Card PRIV-1 (PV-10, reviews). Security rule: Postgres compares quoted aliases with their case, so a
# personal column behind "PA" is not taken for the one of "Pa".
DESCRIPTION="quoted aliases of a view compare without case"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/folded\(self\) == folded\(other\)/folded(self).eq_ignore_ascii_case(\&folded(other))/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::view_tests"
PLACEHOLDER=0

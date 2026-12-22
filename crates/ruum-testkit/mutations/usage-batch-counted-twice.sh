# A usage batch that is sent again after a lost answer is added again (card I-8). Rule: a
# delivery counts at most once, so a space never pays twice or meets its cap early.
DESCRIPTION="a usage batch that is sent again counts twice"
FILE="crates/ruum-core/src/usage/postgres.rs"
PERL='s/        if !new \{\n            return Ok\(false\);\n        \}/        let _ = new;/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::delivers_again -- --exact"
PLACEHOLDER=0

DESCRIPTION="the people of two slots before a publish are added up, so one person counts twice"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/out\.people = out\.people\.max\(v\.people\);/out.people += v.people;/'
TESTS="-p ruum-core --lib apps::rollback::tests::suggestions::errors_without_proof_suggest_and_a_proof_rolls_back -- --exact"
PLACEHOLDER=0

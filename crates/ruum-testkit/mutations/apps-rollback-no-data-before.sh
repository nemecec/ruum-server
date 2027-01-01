DESCRIPTION="an automatic rollback needs no people before the publish"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/factor, cfg\)\.filter\(\|_\| enough\)/factor, cfg)/'
TESTS="-p ruum-core --lib apps::rollback::tests::suggestions::errors_without_proof_suggest_and_a_proof_rolls_back -- --exact"
PLACEHOLDER=0

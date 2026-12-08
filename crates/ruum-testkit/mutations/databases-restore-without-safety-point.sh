DESCRIPTION="in-place restore omits its safety point"
FILE="crates/ruum-core/src/databases/backups.rs"
PERL='s/Some\(self\.prepare_in_place\(ctx, &row, &\*engine\)\.await\?\)/None/'
TESTS="-p ruum-core --lib databases::backups::tests::restores_preserve_the_branch_key_and_protect_only_the_latest_safety_point -- --exact"
PLACEHOLDER=0

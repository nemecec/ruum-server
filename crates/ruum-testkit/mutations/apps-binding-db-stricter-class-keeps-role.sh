# A class becomes stricter and the previews on the outdated branch go on reading it until the next
# repair (card MAIL-1, Kimi finding 2).
DESCRIPTION="a stricter class does not end the roles on its branches"
FILE="crates/ruum-core/src/databases/classes/kept.rs"
PERL='s/roles\.revoke_binding\(tenant, r\.binding_id\)\.await/Ok::<(), Error>(())/'
TESTS="-p ruum-core --lib apps::bindings::database_tests::an_outdated_branch_serves_no_preview -- --exact"
PLACEHOLDER=0

# Card PRIV-1 (PV-1). Security rule: a wildcard on a folder above gives nobody a right of their own on
# the node below it (fail closed).
DESCRIPTION="a wildcard above a published app shows the app to everybody"
FILE="crates/ruum-core/src/authz/mod.rs"
PERL='s/let open_above = having\(authz, &nobody\(\), "view_above", nodes, &above\)\.await\?;/let open_above: Vec<usize> = Vec::new();/'
TESTS="-p ruum-core --lib authz::tests_require::a_wildcard_on_an_app_shows_the_node_to_nobody -- --exact"
PLACEHOLDER=0

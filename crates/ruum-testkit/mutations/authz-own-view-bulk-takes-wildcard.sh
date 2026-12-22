# Card PRIV-1 (PV-1). Security rule: as authz-own-view-takes-wildcard, for lists and search.
DESCRIPTION="lists and search take the wildcard of a publication for a person's own view"
FILE="crates/ruum-core/src/authz/mod.rs"
PERL='s/let open = authz\.check_bulk\(&nobody\(\), "view", &seen\)\.await\?;/let open = vec![false; seen.len()];/'
TESTS="-p ruum-core --lib authz::tests_require::a_wildcard_on_an_app_shows_the_node_to_nobody -- --exact"
PLACEHOLDER=0

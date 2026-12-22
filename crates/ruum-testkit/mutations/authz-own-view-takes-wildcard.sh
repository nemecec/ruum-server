# Card PRIV-1 (PV-1). Security rule: the user:* of a signed_in publication lets people use an app;
# it never shows them the node (its grants, role grants, changes).
DESCRIPTION="the wildcard of a publication counts as a person's own view"
FILE="crates/ruum-core/src/authz/mod.rs"
PERL='s/let sees = own_view_bulk\(authz, subject, &\[ObjectRef::node\(node\)\]\)\.await\?;/let sees = authz.check_bulk(subject, "view", \&[ObjectRef::node(node)]).await?;/'
TESTS="-p ruum-core --lib authz::tests_require::a_wildcard_on_an_app_shows_the_node_to_nobody -- --exact"
PLACEHOLDER=0

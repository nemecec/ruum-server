# A user names an app that is open to everyone signed in, and that they cannot see, as the scope of
# an agent (card FILES-SAFE, AUTHZ-6; the rule of card PRIV-1). Rule: such a node gives the same 404
# as an unknown ID.
DESCRIPTION="the wildcard of a publication is enough for the scope root of an agent"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/crate::authz::own_view\(authz, &crate::authz::subject_of\(ctx\), node\)\.await/authz.check(\&crate::authz::subject_of(ctx), "view", \&crate::authz::ObjectRef::node(node), None).await/'
TESTS="-p ruum-core --lib agents::tests::memory_a_scope_root_must_be_visible -- --exact"
PLACEHOLDER=0

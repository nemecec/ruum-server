# Card V-1a mutation: a folder passes the real-type / no-children check in updateProjectPublication.
# Security rule: only childless web app nodes can be published in V-1a; folders are refused 422.
DESCRIPTION="a folder passes the no-children / node-type check in updateProjectPublication"
FILE="crates/ruum-core/src/publication/mod.rs"
PERL='s/if !is_webapp \{/if !is_webapp \&\& node.kind != NodeKind::Folder {/'
TESTS="-p ruum-core --lib publication::tests::unpublishable_items_are_refused_with_422_and_write_no_tuples -- --exact"
PLACEHOLDER=0

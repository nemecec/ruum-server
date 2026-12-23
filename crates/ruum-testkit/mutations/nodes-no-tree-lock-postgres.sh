# The changes of tree edges take no common lock (card TREE-1). Security rule: two links that go to
# the trash at once take the access of the folder's viewers with them (AUTHZ-2).
DESCRIPTION="the tree lock of a tenant locks nothing"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/select pg_advisory_xact_lock\(hashtextextended\(.ruum\.tree:. \|\| \$1::text, 0\)\)/select \$1::uuid/'
TESTS="-p ruum-core --lib nodes::conformance::races::twin_links_trashed_at_once_end_the_access -- --exact"
PLACEHOLDER=0

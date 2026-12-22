# The tuples of a removal leave out `admin` (card TREE-1, AUTHZ-3). Security rule: a person who
# left keeps no relation on the tenant, also none of an earlier role.
DESCRIPTION="a removal keeps the admin relation"
FILE="crates/ruum-core/src/tenants/relations.rs"
PERL='s/(MEMBER_RELATIONS\s+\.iter\(\))(\s+\.map\(\|r\| RelationshipUpdate::Delete)/$1.filter(|r| **r != "admin")$2/'
TESTS="-p ruum-core --lib tenants::tests::memory_impl::a_removed_person_keeps_no_role_in_the_graph -- --exact"
PLACEHOLDER=0

# removeMember reads the roles without the limit lock (card TREE-1, AUTHZ-3 and AUTH-4): a role
# change at the same moment leaves `tenant#admin` in the graph, and two owners can leave at once.
DESCRIPTION="the Postgres removeMember takes no lock"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/hold::lock_for_count\(&mut tx, t\)\.await\?;\n(\s+let caller_role = role_in)/$1/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_removed_person_keeps_no_role_in_the_graph -- --exact"
PLACEHOLDER=0

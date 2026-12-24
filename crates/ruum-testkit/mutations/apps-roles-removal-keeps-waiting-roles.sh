# The in-memory removeMember leaves the app role grants that wait for the person's verified address
# (card PEOPLE). Security rule: they must not let the person in again at a later sign-in.
DESCRIPTION="the in-memory removeMember keeps the app roles that wait for the address"
FILE="crates/ruum-core/src/apps/roles.rs"
PERL='s/self\.roles\.remove_email\(ctx, email\)\.await/self.roles.remove_email(ctx, "").await/'
TESTS="-p ruum-core --lib apps::roles::tests::a_removal_ends_what_waits_and_only_the_same_address_binds -- --exact"
PLACEHOLDER=0

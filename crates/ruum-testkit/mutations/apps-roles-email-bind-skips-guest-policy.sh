# The in-memory email app role bind skips the tenant's `allow_guests` check (backlog S-44).
# Security rule: binding an email app role grant makes a guest only while `allow_guests` is true;
# otherwise the grant stays an email grant.
DESCRIPTION="the in-memory email app role bind ignores allow_guests"
FILE="crates/ruum-core/src/apps/roles.rs"
PERL='s/if old\.is_none\(\) && !self\.tenants\.find\(t\)\.await\?\.policy\.allow_guests \{/if false {/'
TESTS="-p ruum-core --lib apps::roles::tests::email_app_role_grant_binds_at_first_sign_in_without_other_shares -- --exact"
PLACEHOLDER=0

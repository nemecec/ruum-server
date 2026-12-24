# The in-memory first sign-in binds email grants also for an unverified email (backlog S-44).
# Security rule: an email address gets rights only after the identity provider reports it as
# verified.
DESCRIPTION="the in-memory sign-in binds email grants for an unverified email"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/if user\.email_verified\n(\s+)&& login\.email_verified/if true\n${1}\&\& true/; s/let held = u\.email_verified/let held = true/; s/&& i\.email_verified\n/\&\& true\n/'
TESTS="-p ruum-core --lib apps::roles::tests::email_app_role_grant_binds_at_first_sign_in_without_other_shares -- --exact"
PLACEHOLDER=0

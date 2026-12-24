# OAuth consent for an existing agent skips the membership and disabled checks after locking
# (card PEOPLE, AUTHZ-3 / AUTH-4): a person removed meanwhile gets a live grant. Needs DATABASE_URL.
DESCRIPTION="the Postgres OAuth consent skips the disabled and membership checks"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/if still_member\.is_none\(\) \{\n(\s+)return Err\(Error::not_found\("tenant"\)\);\n(\s+)\}/if false {\n${1}return Err(Error::not_found("tenant"));\n${2}}/; s/if a\.disabled_at\.is_some\(\) \{\n(\s+)return Err\(agent_disabled\(\)\);\n(\s+)\}/if false {\n${1}return Err(agent_disabled());\n${2}}/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_removed_member_gets_no_oauth_grant_during_removal -- --exact"
PLACEHOLDER=0

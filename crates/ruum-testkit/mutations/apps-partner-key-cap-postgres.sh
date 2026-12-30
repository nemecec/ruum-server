DESCRIPTION="the postgres store takes any number of active partner keys of an app"
FILE="crates/ruum-core/src/apps/apis/postgres.rs"
PERL='s/if active >= MAX_ACTIVE_API_KEYS_PER_APP as i64 \{/if active >= i64::MAX {/'
TESTS="-p ruum-core --lib apps::apis::conformance::runners::postgres_api_key_store_conforms"

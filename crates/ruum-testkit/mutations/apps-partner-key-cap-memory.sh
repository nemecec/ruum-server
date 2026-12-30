DESCRIPTION="the memory store takes any number of active partner keys of an app"
FILE="crates/ruum-core/src/apps/apis/memory.rs"
PERL='s/if active >= MAX_ACTIVE_API_KEYS_PER_APP \{/if active >= usize::MAX {/'
TESTS="-p ruum-core --lib apps::apis::conformance::runners::memory_api_key_store_conforms"

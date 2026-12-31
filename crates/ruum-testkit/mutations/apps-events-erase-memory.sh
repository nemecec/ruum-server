# A server without Postgres takes a removed member out of the stored events (card R-6b3).
DESCRIPTION="a removed member stays in the stored events of a server without Postgres"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/events\.member_removed\(ctx, user\)\.await\?;/let _ = events;/'
TESTS="-p ruum-runtime-api --test t6_world events::a_delegated_token_names_the_person"
PLACEHOLDER=0

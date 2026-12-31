# A topic must be in the list `topics` of the live manifest; the name of the API is not enough (card R-6b3).
DESCRIPTION="a topic that is not in the list gets the first scope of its API"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/\.find_map\(\|\(_, api\)\| api\.get\("topics"\)\?\.get\(topic\)\?\.get\("scope"\)\?\.as_str\(\)\)/.find_map(|(_, api)| api.get("scopes")?.get(0)?.as_str())/'
TESTS="-p ruum-runtime-api --test t6_world events::"
PLACEHOLDER=0

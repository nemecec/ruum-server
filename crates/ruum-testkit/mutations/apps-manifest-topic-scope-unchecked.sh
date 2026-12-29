# A topic of an events API names a scope that the API does not declare (card EVT-A): nobody can grant it,
# and a scope that a later version adds would open the topic without a word.
DESCRIPTION="the manifest check takes a topic with an unknown scope"
FILE="crates/ruum-core/src/apps/manifest.rs"
PERL='s/(t\.get\("scope"\)\.and_then\(Value::as_str\)\s+&& )!scopes\.contains\(s\)/${1}s.is_empty()/'
TESTS="-p ruum-core --lib apps::manifest::tests::an_events_api_names_its_topics_and_their_scopes -- --exact"
PLACEHOLDER=0

# An agent's publish with new topics or event subscriptions gets a request that does not name them (card
# EVT-A): the person approves what the page does not show.
DESCRIPTION="an agent asks for a publish whose events the request does not show"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/refuse_unshown_events\(&manifest, live_manifest\.as_ref\(\)\)\?;/let _ = refuse_unshown_events(&manifest, live_manifest.as_ref());/'
TESTS="-p ruum-core --lib apps::approvals::tests::a_publish_with_new_topics_needs_a_person -- --exact"
PLACEHOLDER=0

# Card PRIV-1 (PV-5). Security rule: asking the reporter for values needs edit on the issue's app.
DESCRIPTION="an editor of the issue without a right on the app asks the reporter for values"
FILE="crates/ruum-core/src/issues/reveal.rs"
PERL='s/if !reads_app_records\(s, ctx, issue\.app_node_id\)\.await\? \{/if false {/'
TESTS="-p ruum-core --lib issues::tests::revealed_values_and_reveal_requests_need_edit_on_the_app -- --exact"
PLACEHOLDER=0

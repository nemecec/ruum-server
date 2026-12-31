# The one rule does not look at the usage caps (cards TRASHSTOP and I-8).
DESCRIPTION="an app may run in a space over its cap"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/if capped\(\) \{/if false \&\& capped() {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::a_cap_stops_a_restored_app_and_one_with_only_previews::in_memory -- --exact"
PLACEHOLDER=0

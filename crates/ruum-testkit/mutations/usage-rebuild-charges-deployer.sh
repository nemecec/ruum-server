# A rebuild of a lost image is charged like a build of a preview (cards I-8 and APP-HEAL; Kimi
# review of the integrated run 41, finding 2): one of a release that a rollback made counts for
# nobody.
DESCRIPTION="the rebuild of a live image looks for a deployer"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/if w\.environment != runtime::Environment::Live (\{\s+return self\.deployer)/if true $1/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::a_rebuild_is_charged_to_the_app -- --exact"
PLACEHOLDER=0

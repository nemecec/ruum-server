# Card PRIV-1 (PV-5). Security rule: revealed raw values need edit on the issue's app, as the masked
# error records do.
DESCRIPTION="an editor of the issue without a right on the app reads the revealed values"
FILE="crates/ruum-core/src/issues/service.rs"
PERL='s/if !reads \{/if false \&\& !reads {/'
TESTS="-p ruum-core --lib issues::tests::revealed_values_and_reveal_requests_need_edit_on_the_app -- --exact"
PLACEHOLDER=0

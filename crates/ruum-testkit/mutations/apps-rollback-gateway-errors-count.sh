DESCRIPTION="a crash that one visitor caused counts for everybody who meets it"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/\.saturating_sub\(after\.gateway_5xx\)\s*\.max\(after\.min_upstream_error_visitors\)\s*\.min\(after\.upstream_5xx\)//'
TESTS="-p ruum-core --lib apps::rollback::tests::gateway_errors_never_stand_for_errors_of_the_app -- --exact"
PLACEHOLDER=0

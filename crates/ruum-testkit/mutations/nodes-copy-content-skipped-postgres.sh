# The Postgres node store copies a folder without the content of its files (card LIMITS-3;
# review of LIMITS-3, required change 2; Kimi re-check of LIMITS-3, round 4). Rule: a folder
# copy that holds an app and a file with content goes through, and the copied file gets the
# head of its source (in the copy's own transaction, under the limit lock).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres node store copies files without their content"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/if src\.kind == NodeKind::File && src\.head_version\.is_some\(\) \{/if src.kind == NodeKind::File \&\& src.head_version.is_some() \&\& false {/'
TESTS="-p ruum-core --lib nodes::copy_limits_tests::postgres_impl::a_folder_copy_with_content_and_an_app -- --exact"
PLACEHOLDER=0

# A preview that waited while its app was in the trash writes its grants after the restore (card PUBLISH-2):
# nobody gave that access again.
DESCRIPTION="the stage bindings does not look at a trash since the preview began"
FILE="crates/ruum-core/src/apps/deployments/stages.rs"
PERL='s/me\.refuse_trashed\(ctx\.tenant, app, trash_seq\)\.await/me.refuse_trashed(ctx.tenant, app, trash_seq.max(i64::MAX)).await/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_preview_from_before_a_trash_gets_no_grant_after_the_restore -- --exact"
PLACEHOLDER=0

# A publish reads the last trash after the app (card PUBLISH-2): a trash and a restore in between count
# as part of what was asked for, and the publish gives the access again that the trash ended.
DESCRIPTION="publish_here reads the last trash after its first read of the app"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/(let released = self\s+\.go_live\(\s+ctx,\s+&row,\s+&dep,\s+kind,)/let seen = self.deps.typed.last_trash(ctx.tenant, app).await?;\n        $1$2/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_trash_right_after_the_first_read_ends_the_request -- --exact"
PLACEHOLDER=0

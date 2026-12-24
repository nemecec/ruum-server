# The same for a deploy: the preview gets grants that nobody asked for after the restore.
DESCRIPTION="create_deployment reads the last trash after its first read of the app"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/(let row = row\.ok_or_else\(\|\| \{)/let trash_seq = self.deps.typed.last_trash(ctx.tenant, app).await?;\n        $1/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_trash_right_after_the_first_read_ends_the_request -- --exact"
PLACEHOLDER=0

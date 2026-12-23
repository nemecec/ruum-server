# createNode does not run as a single write (card IDEMP-1, WEB-4). Rule: a failed answer after the commit
# never lets a retry make a second item.
DESCRIPTION="createNode leaves the mark of its commit out"
FILE="crates/ruum-api/src/routes/nodes.rs"
PERL='s/single_write\(state\.services\.nodes\.create\(&ctx, b\)\)/state.services.nodes.create(&ctx, b)/'
TESTS="-p ruum-api --lib auth::tests::single_writes_say_that_they_are_committed"
PLACEHOLDER=0

# An app that crashes at every start is started again at every request (card SANDBOX-2,
# RUNTIME-2). Rule: the restarts of a crash loop wait longer and longer, so an app that crashes
# (also on purpose) does not make a storm of pods on the shared nodes.
DESCRIPTION="a crash loop restarts without a backoff"
FILE="crates/ruum-core/src/apps/store/mod.rs"
PERL='s/        if since < wait \{/        if false \&\& since < wait {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_crash_loop_follows_the_backoff_on_every_replica -- --exact"
PLACEHOLDER=0

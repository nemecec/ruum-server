DESCRIPTION="the slot names the instance of a start check before it is healthy"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/inner\.note_run\(&row, false\);/inner.note_run(&row, false); let _ = inner.store.end_sandbox_start(key.0, key.1, record_env_of(key.2), claim.token, Some(claim.pending), rev).await;/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::a_start_is_kept_from_visitors_until_it_is_healthy -- --exact"
PLACEHOLDER=0

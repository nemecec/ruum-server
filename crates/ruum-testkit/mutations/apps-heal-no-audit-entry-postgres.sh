# The Postgres store moves a release to a rebuilt image without an entry in the tenant's audit log
# (card APP-HEAL). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a rebuilt image is not in the audit log (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/crate::audit::postgres::record_in\(&mut tx, &ctx, super::image_rebuilt_entry\(heal, new\)\)/std::future::ready({ let _ = \&ctx; Ok::<(), Error>(()) })/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_a_rebuilt_image_is_in_the_audit_log -- --exact"
PLACEHOLDER=0

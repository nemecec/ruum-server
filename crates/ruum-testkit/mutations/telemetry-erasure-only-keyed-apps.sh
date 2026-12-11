# The erasure job marks only apps where the person already has raw-copy keys (backlog T-183,
# card G-4). Security rule: design 9.6 erasure: a delayed batch of an erased person gets no new
# key in any app of the tenant.
DESCRIPTION="the erasure job skips apps without keys"
FILE="crates/ruum-core/src/telemetry/erasure.rs"
PERL='s/        if let Some\(directory\) = &self\.apps \{/        if let Some(directory) = None::<\&Arc<dyn crate::apps::store::AppStore>> {/'
TESTS="-p ruum-core --lib telemetry::tests::raw::removal_shreds_every_app_in_one_tenant -- --exact"
PLACEHOLDER=0

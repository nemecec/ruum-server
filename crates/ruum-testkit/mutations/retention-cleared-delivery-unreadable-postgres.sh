# The state of a delivery comes from its payload, which the retention clears (card REVIEW-46): a finished
# delivery of long ago does not read. Needs DATABASE_URL.
DESCRIPTION="a delivery whose payload was cleared does not read"
FILE="crates/ruum-core/src/providers/postgres.rs"
PERL='s/(let hook: String = r\.try_get\("hook"\)\?;)/$1\n    serde_json::from_value::<HookDelivery>(r.try_get("payload")?).map_err(|e| Error::Internal(e.to_string()))?;/; s/(select tenant_id, delivery_id, provider, )(hook::text as hook, node_id)/$1payload, $2/'
TESTS="-p ruum-core --lib retention::tests::a_cleared_delivery_still_reads -- --exact"
PLACEHOLDER=0

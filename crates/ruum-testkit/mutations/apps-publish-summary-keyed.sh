# The summary_hash is an open hash (card CHANGESUM): IDs of hidden nodes can be tried against it.
DESCRIPTION="the summary_hash has no key"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/blake3::Hasher::new_keyed\(&secrets\.summary_key\(tenant, app\)\.await\?\)/{ secrets.summary_key(tenant, app).await?; blake3::Hasher::new() }/'
TESTS="-p ruum-core --lib apps::changes::tests::summary_hash_recheck_memory -- --exact"
PLACEHOLDER=0

# A report keeps the instance of a version that no longer serves awake (card LR-2).
DESCRIPTION="a report counts for a deployment that does not serve"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if self\.record\(q\)\.await\?\.is_none\(\) \{/if self.record(q).await?.is_none() \&\& false {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_active_connection_keeps_its_app_awake_in_memory -- --exact"
PLACEHOLDER=0

# The first check of a replica reads the stored suspensions and does not use them (card I-8; Kimi
# review 2 of I-8, finding 1).
DESCRIPTION="a replica that starts after a failed read serves a suspended space"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/(async fn first_check.*?)self\.adopt_suspensions\(\)\.await\?;/${1}self.parts.store.suspensions().await?;/s'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::caps_stop_previews_first -- --exact"
PLACEHOLDER=0

# A usage batch is sent for ever (card I-8; Kimi review of I-8, finding 7). Rule: a batch is given
# up before the store forgets it, so a late retry never counts twice.
DESCRIPTION="a usage batch is sent again after the store forgot it"
FILE="crates/ruum-core/src/usage/store.rs"
PERL='s/now - self\.made_at >= BATCH_LIFE/now - self.made_at >= BATCH_LIFE * 1000/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::gives_up_old_batches -- --exact"
PLACEHOLDER=0

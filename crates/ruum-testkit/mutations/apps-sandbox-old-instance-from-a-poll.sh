# An instance past the last age of its database password is given out at the end of a poll or a wake
# (card DB-RENEW, Kimi's independent review, finding 3).
DESCRIPTION="a request that waited for a start gets an instance whose database password ends"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/&& self\.inner\.past_last_age\(&key, st\.id, &row\)\.await/\&\& false \&\& self.inner.past_last_age(\&key, st.id, \&row).await/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_old_instance_is_replaced_in_memory -- --exact"
PLACEHOLDER=0

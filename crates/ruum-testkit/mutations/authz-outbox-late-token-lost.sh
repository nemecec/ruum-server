# What a late row wrote is not in the token that other requests read (card TREE-1). Security rule:
# a check on another server is as fresh as the last applied revocation.
DESCRIPTION="the token of a late row is lost"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/if irregular \&\& let Some\(token\) = &newest/if !irregular \&\& let Some(token) = \&newest/'
TESTS="-p ruum-core --lib authz::outbox::tests::the_newest_applied_row_always_has_the_newest_token -- --exact"
PLACEHOLDER=0

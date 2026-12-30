# Rule: the mail of a share to a person goes only to an address that the person holds now, and
# the reply address is one that the sender holds now (card SHAREADDR).
DESCRIPTION="the mail worker keeps a reply address that the sender holds no more"
FILE="crates/ruum-core/src/mailing/outbox.rs"
PERL='s/&& !holds_now\(&mut sp, sender, reply_to\)\.await\?/&& !holds_now(&mut sp, sender, reply_to).await? \&\& false/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_a_waiting_share_email_follows_the_address_held_now -- --exact"
PLACEHOLDER=0

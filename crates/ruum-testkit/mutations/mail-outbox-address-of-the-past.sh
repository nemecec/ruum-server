# Rule: the mail of a share to a person goes only to an address that the person holds now, and
# the reply address is one that the sender holds now (card SHAREADDR).
DESCRIPTION="the mail worker sends a share mail to an address that moved after the grant"
FILE="crates/ruum-core/src/mailing/outbox.rs"
PERL='s/holds_address!\("u"\),(\s+" and u\.deleted_at is null\)\)\)\)")/"true",$1/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_a_waiting_share_email_follows_the_address_held_now -- --exact"
PLACEHOLDER=0

# Rule: the mail of a share to a person goes only to an address that the person holds now, and
# the reply address is one that the sender holds now (card SHAREADDR).
DESCRIPTION="the in-memory sharing store mails an address of the past"
FILE="crates/ruum-core/src/sharing/memory.rs"
PERL='s/let held = self\.tenants\.holds_address\(user, &email\)\.await\?;/let held = self.tenants.holds_address(user, &email).await? || true;/'
TESTS="-p ruum-core --lib sharing::conformance::memory_share_emails_follow_the_address_held_now -- --exact"
PLACEHOLDER=0

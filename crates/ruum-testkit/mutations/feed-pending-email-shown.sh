# Card PRIV-1 (PV-1). Security rule: the feed gives a grant entry without the address to callers who
# may not see the emails of the grantees. Since card ERASE-1 only the entries of earlier releases
# hold an address (feed-kept-email-shown is the same rule for the new entries).
DESCRIPTION="the changes feed shows the address of an email grantee to everyone with view"
FILE="crates/ruum-core/src/journal/feed.rs"
PERL='s/if !allowed \{/if false \&\& !allowed {/'
TESTS="-p ruum-core --lib journal::feed::tests::an_older_entry_with_an_address_goes_out_without_it -- --exact"
PLACEHOLDER=0

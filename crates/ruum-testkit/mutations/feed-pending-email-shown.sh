# Card PRIV-1 (PV-1). Security rule: the feed gives a grant entry without the address to callers who
# may not see the emails of the grantees.
DESCRIPTION="the changes feed shows the address of an email grantee to everyone with view"
FILE="crates/ruum-core/src/journal/feed.rs"
PERL='s/if !allowed \{/if false \&\& !allowed {/'
TESTS="-p ruum-testkit --test names"
PLACEHOLDER=0

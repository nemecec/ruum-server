# Card ERASE-1. Security rule (PV-1): the address that the journal keeps next to an entry goes only to
# callers who may see the emails of the grantees on that node.
DESCRIPTION="the changes feed adds the kept address for everyone with view"
FILE="crates/ruum-core/src/journal/feed.rs"
PERL='s/known\.get\(&n\) == Some\(&true\)/known.contains_key(\&n)/'
TESTS="-p ruum-testkit --test names"
PLACEHOLDER=0

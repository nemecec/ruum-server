# Data on an open connection is not noted (card LR-2): the app sleeps under its visitors, as before the card.
DESCRIPTION="data on an open connection does not keep its app awake"
FILE="crates/ruum-gateway/src/activity.rs"
PERL='s/\n        seen\.last\n?\s*\.fetch_max\(self\.activity\.now\(\), Ordering::Relaxed\);/\n        let _ = seen;/'
TESTS="-p ruum-gateway --test open_activity"
PLACEHOLDER=0

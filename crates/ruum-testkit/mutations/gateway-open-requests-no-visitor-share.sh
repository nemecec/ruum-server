# One visitor may take all open places of an app (card GW-2, Kimi review 1, finding 2). Security
# rule: one client alone cannot close a public app for the others.
DESCRIPTION="the open requests of a visitor are not bounded"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/per_key: self\.config\.open_per_visitor,/per_key: usize::MAX,/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0

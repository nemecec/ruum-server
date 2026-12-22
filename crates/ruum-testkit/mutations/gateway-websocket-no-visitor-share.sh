# One visitor may take all WebSocket places of an app, also with an upgrade that the app answers with
# an ordinary answer (card GW-2, Kimi review 2, finding 1). Security rule: one client alone cannot
# close a public app, or a tenant's WebSockets, for the others.
DESCRIPTION="the WebSockets of a visitor are not bounded"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/visitor, c\.ws_per_visitor\)/visitor, usize::MAX)/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0

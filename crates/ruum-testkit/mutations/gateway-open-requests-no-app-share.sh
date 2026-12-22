# The open requests of one app have no share (card GW-2, T-5 finding S-3). Security rule: one app
# that keeps its answers open cannot take the places of the other apps of its tenant.
DESCRIPTION="the open requests of an app are not bounded"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/per_key: self\.config\.open_per_app,/per_key: usize::MAX,/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0

# A visitor that never reads keeps its connection and its open place for ever (card GW-2). Security
# rule: an outsider cannot hold the places of an app with connections that it does not read.
DESCRIPTION="a visitor that does not read is never dropped"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/let limit = self\.limit;/let limit = self.limit + Duration::from_secs(3600);/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0

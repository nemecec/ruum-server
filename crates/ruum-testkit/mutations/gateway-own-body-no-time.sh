# A body that the gateway reads for itself has no time limit (card GW-2, review finding 1). Security
# rule: an outsider cannot hold connections with bodies that never end.
DESCRIPTION="an unfinished telemetry or report body stays for ever"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/let until = Instant::now\(\) \+ share\.time;/let until = Instant::now() + share.time + Duration::from_secs(3600);/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0

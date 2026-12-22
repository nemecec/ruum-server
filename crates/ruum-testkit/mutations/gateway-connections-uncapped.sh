# The gateway takes connections without a cap (card GW-2, T-5 finding S-3). Security rule: the
# connections that a process has are bounded.
DESCRIPTION="the gateway has no connection cap"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/Semaphore::new\(config\.most\)/Semaphore::new(config.most + 1000)/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0

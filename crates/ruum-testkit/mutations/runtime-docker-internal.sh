# App networks are internal (no route out) (card R-2a; STEP3 "How an app runs" rule 1 or 2, decision 0006 G). The mutation removes the
# flag from the create call and from the driver's own read-back, so the hostile sandbox suite must
# notice the missing behaviour itself. Two rows of its network case do: the engine's record of the
# app network (T-261), and the DNS rows, whose control lookup runs from a container on a
# temporary network in the mutated state (not internal, inhibit_ipv4) and must resolve (T-268;
# on a runner whose Docker forwards no DNS they are NOT PROVEN and only the first row counts, T-351).
DESCRIPTION="app networks are not internal"
FILE="crates/ruum-runtime/src/driver.rs"
PERL="s/internal: Some\\(true\\),/internal: Some(false),/; s/if inspect\\.internal != Some\\(true\\)/if false/"
TESTS="-p ruum-runtime --test sandbox -- --nocapture"
ENV="RUUM_SANDBOX_CASES=network"
PLACEHOLDER=0

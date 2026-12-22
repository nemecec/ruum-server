# A launch stops half way when its caller goes away (card SANDBOX-2, RUNTIME-3). Rule: a claim in
# the launch ledger whose launch surely did not happen is always released; without a task of its
# own, a launch that loses its caller keeps the claim and the sandbox can never start.
DESCRIPTION="a launch whose caller went away keeps its claim"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/tokio::spawn\(async move \{\s*let _place = place;\s*inner\.supervisor\(&bearer, peer, true, None, started\)\.await\s*\}\)\s*\.await\s*\.unwrap_or\(Err\(LaunchRefusal::NotReady\)\)/let _place = place; inner.supervisor(\&bearer, peer, true, None, started).await/'
TESTS="-p ruum-runtime --test kube a_launch_whose_caller_went_away_gives_its_claim_back"
PLACEHOLDER=0

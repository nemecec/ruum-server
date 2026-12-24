# A publish runs inside its request again (card PUBLISH-2, RELIABILITY-1): a closed tab stops it
# between the role flags, the release and the live grants.
DESCRIPTION="a publish is not a task of its own"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/tokio::spawn\(task\.instrument\(tracing::Span::current\(\)\)\)\s*\.await\s*\.map_err\([^\n]*\)\?/task.instrument(tracing::Span::current()).await/'
TESTS="-p ruum-core --lib apps::deployments::tests::a_publish_goes_on_when_its_caller_is_gone -- --exact"
PLACEHOLDER=0

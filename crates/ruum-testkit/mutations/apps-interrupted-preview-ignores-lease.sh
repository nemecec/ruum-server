# The sweeper ends a preview whose runner still holds its lease (card PUBLISH-2, RELIABILITY-3).
DESCRIPTION="a leased preview counts as interrupted (memory store)"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/Some\(until\) => \*until < now \|\|[^\n]*/Some(_) => true,/'
TESTS="-p ruum-core --lib apps::deployments::tests::a_preview_whose_server_stopped_ends_as_failed -- --exact"
PLACEHOLDER=0

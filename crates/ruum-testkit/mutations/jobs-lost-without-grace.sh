# A started run is lost as soon as its lease runs out (card R-5; the independent Kimi review,
# finding 2): after a jump of the database clock a second run starts beside it.
DESCRIPTION="a started run whose lease ran out is lost at once"
FILE="crates/ruum-core/src/apps/jobs/mod.rs"
PERL='s/if run\.started && !lost\.contains\(&run\.id\)/if false/'
TESTS="-p ruum-core --lib apps::jobs::tests::a_run_that_goes_on_is_not_lost"
PLACEHOLDER=0

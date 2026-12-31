# A report that came second counts as stored (card PROVSAFE).
DESCRIPTION="another report comes first and the state is lost"
FILE="crates/ruum-core/src/providers/store.rs"
PERL='s/Err\(Error::Api\(e\)\) if e\.code == ErrorCode::Conflict => \{\}/Err(Error::Api(e)) if e.code == ErrorCode::Conflict => return Ok(true),/'
TESTS="-p ruum-core --lib providers::store::tests::memory_runs::the_next_report_goes_on_from_the_stored_one -- --exact"
PLACEHOLDER=0

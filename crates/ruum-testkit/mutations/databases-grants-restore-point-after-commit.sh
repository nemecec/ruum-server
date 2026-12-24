# The restore point of a grant is dropped after every failed store write (card A2W).
# Safety rule: when the commit may have happened, the restore point of the grant stays.
DESCRIPTION="a lost connection after the commit drops the restore point of a grant"
FILE="crates/ruum-core/src/databases/access/grants.rs"
PERL='s/matches!\(e, Error::Api\(p\) if p\.code != ErrorCode::Internal\)/{ let _ = e; true }/'
TESTS="-p ruum-core --lib databases::access::grants::tests::a_restore_point_stays_when_the_commit_may_have_happened -- --exact"
PLACEHOLDER=0

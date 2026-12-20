# The held-call marks have a key of their own in each core process (card LIMITS-3, backlog
# T-312; Kimi review of LIMITS-3, round 3, finding 2). Rule: the questions of one held call
# may reach any core replica, so every replica checks the marks of the others (the key is
# derived from the tenant key) and a held call counts once. The mutation mixes the address of
# the replica's limiter into the key: another key in each replica.
DESCRIPTION="each core replica has its own held-call mark key"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/Ok\(k\) => Some\(mark_key\(k\.as_bytes\(\), c\.app_id\)\),/Ok(k) => Some(*blake3::keyed_hash(\&mark_key(k.as_bytes(), c.app_id), \&(std::sync::Arc::as_ptr(\&self.s.app_calls) as usize).to_be_bytes()).as_bytes()),/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_held_call_goes_on_across_core_replicas -- --exact"
PLACEHOLDER=0

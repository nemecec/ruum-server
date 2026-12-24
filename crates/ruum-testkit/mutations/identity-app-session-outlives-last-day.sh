# The same in the memory store (card MAIL-1, Kimi finding 1).
DESCRIPTION="the memory rule of a live session has no last day"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/&& session_last_day\(self\.session\.created_at\) > now//'
TESTS="-p ruum-core --lib identity::tests::memory_nothing_outlives_the_last_day_of_its_session -- --exact"
PLACEHOLDER=0

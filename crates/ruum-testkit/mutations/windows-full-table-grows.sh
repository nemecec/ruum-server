# Rule: a table of counts per window stays bounded; a full one lets the oldest count go.
DESCRIPTION="the window counts of rate limits grow without a bound"
FILE="crates/ruum-core/src/windows.rs"
PERL='s/while self\.counts\.len\(\) >= self\.max \{/while self.counts.len() >= usize::MAX {/'
TESTS="-p ruum-core --lib windows::tests::a_full_table_makes_room_with_the_oldest -- --exact"
PLACEHOLDER=0

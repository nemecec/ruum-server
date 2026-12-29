# A renamed secret on SQLite, when its old name is used again (card A2W-2).
DESCRIPTION="SQLite: the sync does not follow the names through the text of a change"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/if let Some\(moves\) = moves \{/if let Some(moves) = moves.filter(|_| false) {/'
TESTS="-p ruum-core --lib sqlite_"
PLACEHOLDER=0

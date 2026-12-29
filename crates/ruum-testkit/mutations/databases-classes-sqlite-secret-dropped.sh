# What a change makes while a secret column goes away can have its values (card A2W-2).
DESCRIPTION="SQLite: a column made again in the change that dropped a secret one keeps its class"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/\(secret_dropped && l\.identity\.is_none\(\)\)/false/'
TESTS="-p ruum-core --lib sqlite_renames_are_followed_through_the_text"
PLACEHOLDER=0

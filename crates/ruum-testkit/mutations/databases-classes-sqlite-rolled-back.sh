# Only a committed change moves the classes (card A2W-2).
DESCRIPTION="SQLite: a change that was rolled back moves the classes"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/if self\.committed\.load\(Ordering::SeqCst\) \{/if true {/'
TESTS="-p ruum-core --lib sqlite_changes_that_use_a_name_again_keep_the_secret"
PLACEHOLDER=0

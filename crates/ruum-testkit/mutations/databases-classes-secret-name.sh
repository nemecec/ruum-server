# New columns retain the secret class when an unidentified secret disappears.
DESCRIPTION="New columns retain the secret class when an unidentified secret disappears."
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/_ => missing_unidentified_secret \|\| \(l\.identity\.is_none\(\) && missing_secret\),/_ => false,/'
TESTS="-p ruum-core --lib databases::classes::tests::memory_store_conforms"
PLACEHOLDER=0

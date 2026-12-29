# A view gets its column names from its query, which a rename can change (card A2W-2).
DESCRIPTION="SQLite: the columns of a view keep their classes by name over a rename"
FILE="crates/ruum-core/src/databases/classes/moves.rs"
PERL='s/if l\.view && !\(only_adds && same_view\(l\)\) \{/if false {/'
TESTS="-p ruum-core --lib sqlite_views_are_made_again_by_a_rename"
PLACEHOLDER=0

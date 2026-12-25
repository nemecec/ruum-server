# A new name must fit the column store, which keeps its class (card A2W-2).
DESCRIPTION="SQLite: a table or column gets no name that the column store cannot hold."
FILE="crates/ruum-dbengine/src/memory/conn.rs"
PERL='s/        crate::check_table_names\(&catalog\)\?;\n//'
TESTS="-p ruum-core --lib sqlite_migrations_refuse_a_name_without_a_class"
PLACEHOLDER=0

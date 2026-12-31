# An approval shows the table changes of a database that its reader cannot see (card CHANGESUM).
DESCRIPTION="an approval names migrations of databases that the reader may not view"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/hidden_dbs\.insert\(id\);(\s+\}\s+_ => visible)/hidden_dbs.insert(id); visible.push(item);$1/'
TESTS="-p ruum-core --lib apps::changes::tests::fewer_rights_redacts_memory -- --exact"
PLACEHOLDER=0

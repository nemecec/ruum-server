# A column that a migration made in the place of a secret one keeps the class when it is renamed
# (T-595, card DB-GATE-2).
DESCRIPTION="a made column that is renamed has no class of now"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/self\.made\.insert\(self\.key\(schema, table, column\), class\);/let _ = class;/'
TESTS="-p ruum-core --lib databases::access::approvals::tests::a_planned_column_says_the_class_of_now"
PLACEHOLDER=0

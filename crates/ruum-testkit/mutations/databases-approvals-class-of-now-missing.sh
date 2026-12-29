# A planned column does not say the class that it has now (T-595): the dialog cannot warn before a
# secret column gets a lower class (card DB-GATE-2).
DESCRIPTION="a planned column has no class of now"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/current_class: live\.class\(schema, table, &column\)/current_class: None/'
TESTS="-p ruum-core --lib databases::access::approvals::tests::a_planned_column_says_the_class_of_now"
PLACEHOLDER=0

# Another agent learns that an approval exists and that its approver lost the right (card A2W).
# Security rule: another agent gets 404 for an approval that is not its own.
DESCRIPTION="take_statement asks about the approver before the agent"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/check_take\(&a, &take, crate::now\(\)\)\?;\n        \}\n        self/let _ = \&a;\n        }\n        self/'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_holds_only_while_every_right_and_the_tables_hold -- --exact"
PLACEHOLDER=0

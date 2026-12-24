# The approval of a statement does not bind the form of its tables (card A2W).
# Security rule: the person decided about the tables as they were; the same text on changed tables is
# another request.
DESCRIPTION="the statement hash of an approval leaves out the tables"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/&params,\s*schema,\s*\],/&params,\n        ],/'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_holds_only_while_every_right_and_the_tables_hold -- --exact"
PLACEHOLDER=0

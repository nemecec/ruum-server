# A take whose answer got lost counts as not used (card A2W).
# Security rule: every use of an approval is logged with it.
DESCRIPTION="a take that may be stored is not logged with its approval"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/\*spent = !matches!\(&taken, Err\(e\) if not_committed\(e\)\);/*spent = taken.is_ok();/'
TESTS="-p ruum-core --lib databases::access::approvals::tests::a_take_reads_the_clock_last_and_a_lost_answer_counts_as_used -- --exact"
PLACEHOLDER=0

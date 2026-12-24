# Whole-text redaction builds one automaton for any amount of values (card TELE-KEEP, Kimi review,
# finding 1). Security rule: one app's large values must not exhaust the memory of the process.
DESCRIPTION="redact builds one automaton for all values, whatever their size"
FILE="crates/ruum-core/src/runtime/redact.rs"
PERL='s/\.sum::<usize>\(\) <= MAX_AUTOMATON_BYTES \{/.sum::<usize>() <= usize::MAX {/'
TESTS="-p ruum-core --lib runtime::tests::many_large_values_are_redacted_without_one_large_automaton -- --exact"
PLACEHOLDER=0

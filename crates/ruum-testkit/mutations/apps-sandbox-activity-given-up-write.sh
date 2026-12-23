# A write of the running time that was given up, or that still runs for another report, counts as
# done (card LR-2, Kimi reviews 2 and 3).
DESCRIPTION="the running time counts as moved on before the store said so"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(let done = self\s*\.store\s*\.mark_sandbox_active)/self.set_marked(key, Some(now));\n        $1/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_report_given_up_during_the_write_is_not_recorded -- --exact"
PLACEHOLDER=0

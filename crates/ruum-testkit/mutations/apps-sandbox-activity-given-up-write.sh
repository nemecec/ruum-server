# A report that is given up while the store writes counts as recorded (card LR-2, Kimi review 2).
DESCRIPTION="a cancelled write of the running time holds back the next one"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(&& slot\.marked == Some\(self\.at\))/$1 \&\& false/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_report_given_up_during_the_write_is_not_recorded -- --exact"
PLACEHOLDER=0

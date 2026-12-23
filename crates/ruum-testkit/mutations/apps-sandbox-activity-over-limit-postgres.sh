# A report takes a place back that another app has (card LR-2, independent Kimi review, finding 2).
DESCRIPTION="a running time that ended moves on without a free place"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/where active_until > now\(\) and tenant_id = \$1/where tenant_id = \$1/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_report_takes_no_place_over_the_limit_in_postgres -- --exact"
PLACEHOLDER=0

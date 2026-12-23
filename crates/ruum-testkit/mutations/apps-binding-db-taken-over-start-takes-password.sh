# A start that another server took over still gets a password (card DB-RENEW, Kimi review 2, finding
# 3). Rule: the running instance keeps the password that it was started with.
DESCRIPTION="a start that was taken over resets the password of the running instance"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/slot\.is_some_and\(\|s\| s\.pending == Some\(pending\)\)/slot.is_some_and(|s| s.pending == Some(pending) || true)/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::renewal::a_start_that_was_taken_over_takes_no_password -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0

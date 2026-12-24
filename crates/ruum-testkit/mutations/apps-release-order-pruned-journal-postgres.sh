# The migration forgets the releases whose journal entries the retention deleted, so one of a server
# whose clock was ahead stays before newer ones (card IMAGE-LIFE). Needs DATABASE_URL (eval
# "$(scripts/dev.sh env)").
DESCRIPTION="releases without a journal entry come last in the order of the migration"
FILE="migrations/0090_app_release_order.sql"
PERL='s/order by seq nulls first/order by seq nulls last/g'
TESTS="-p ruum-core --lib apps::store::conformance::tests::the_migration_orders_the_releases_that_are_there -- --exact"
PLACEHOLDER=0

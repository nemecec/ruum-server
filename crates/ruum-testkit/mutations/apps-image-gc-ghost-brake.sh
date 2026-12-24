# The periodic image sweep ignores GHOST_BRAKE and erases repositories when many apps or tenants
# are missing from the database (backlog T-306, card REG-CAP / IMAGE-LIFE).
DESCRIPTION="periodic image sweep bypasses GHOST_BRAKE"
FILE="crates/ruum-core/src/apps/image_gc.rs"
PERL='s/let braked = missing > GHOST_BRAKE;/let braked = false && missing > GHOST_BRAKE;/'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::a_missing_row_alone_erases_little -- --exact"
PLACEHOLDER=0

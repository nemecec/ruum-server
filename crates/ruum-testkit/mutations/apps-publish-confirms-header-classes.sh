# A publish confirms the classes in the headers of the migrations as the publisher (card PUBLISH-2,
# DATABASES-1). Security rule: the author suggests a class, a person confirms it by their own choice
# (design 8.5); else an agent lowers a column to normal unseen. Needs the data cluster
# (RUUM_DBHOST_URL).
DESCRIPTION="author_confirms is on for a publish"
FILE="crates/ruum-core/src/apps/deployments/preview_migrations.rs"
PERL='s/(suggestions, and `decided` holds what a person chose \(DATABASES-1\)\.\n\s*)false,/$1is_user,/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::live_publish_migrations_and_rollback_on_the_data_cluster -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0

# A person confirms some of the new columns and the publish goes on without a word about the others
# (card PUBLISH-2, DATABASES-1).
DESCRIPTION="a publish with an incomplete list of classes runs"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/if classes\.len\(\) < planned\.len\(\) \{/if false {/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::a_persons_publish_asks_for_the_class_of_each_new_column -- --exact"
PLACEHOLDER=0

# A release that was cut off after its migrations ran on a live database says nothing (card PUBLISH-2).
DESCRIPTION="the sweeper files no issue for the migrations of a cut release"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/if left\.is_empty\(\) \{/if true {/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::migrations_of_a_cut_release_open_one_issue -- --exact"
PLACEHOLDER=0

# A rebuild whose claim ran out still moves the release to its image (card APP-HEAL): the purge
# of the app no longer waits for it. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a rebuild without a live claim moves a release to its image"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(and claim_token = \$3 and state = .running.) and claimed_until > clock_timestamp\(\) /$1 /'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0

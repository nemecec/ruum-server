# A rollback that waited for the live switch does not look again whether a sweep gave the version up
# (card IMAGE-LIFE).
DESCRIPTION="a rollback goes on after a sweep gave its version up"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/if now\.is_none_or\(\|d\| d\.artifacts_reclaimed_at\.is_some\(\)\)/if now.is_none()/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::a_version_given_up_meanwhile_does_not_go_live -- --exact"
PLACEHOLDER=0

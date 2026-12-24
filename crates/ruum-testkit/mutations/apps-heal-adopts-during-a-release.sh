# A rebuild moves the releases to its image while a release still commits the lost one, so one version
# counts as two (card IMAGE-LIFE).
DESCRIPTION="a rebuild does not wait for a release that runs"
FILE="crates/ruum-core/src/apps/image_heal.rs"
PERL='s/\.lock_live_switch_within\(tenant, row\.app_node_id, ADOPT_SWITCH_WAIT\)/.lock_live_switch_within(TenantId::new(), row.app_node_id, ADOPT_SWITCH_WAIT)/'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::a_rebuild_waits_for_a_release_that_runs -- --exact"
PLACEHOLDER=0

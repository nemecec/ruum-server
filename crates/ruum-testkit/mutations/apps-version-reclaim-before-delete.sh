# The image sweep deletes old release manifests without first committing artifacts_reclaimed_at,
# so a crash mid-delete leaves a version that looks usable while its image is gone (card
# IMAGE-LIFE).
DESCRIPTION="image sweep deletes manifests before marking versions reclaimed"
FILE="crates/ruum-core/src/apps/image_gc.rs"
PERL='s/store\.mark_versions_reclaimed\(tenant, &reclaim_ids\)\.await\?;(\s*let done =\s*delete_images_ordered)/let _ = \&reclaim_ids;$1/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::crash_mid_sweep_leaves_no_version_that_looks_usable -- --exact"
PLACEHOLDER=0

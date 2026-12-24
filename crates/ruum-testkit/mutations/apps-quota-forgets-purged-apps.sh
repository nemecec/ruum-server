# The late images of a purged app do not count for the quota of its space (card IMAGE-LIFE).
DESCRIPTION="the quota of a space forgets the images of its purged apps"
FILE="crates/ruum-core/src/apps/image_gc.rs"
PERL='s/for app in store\.purged_apps\(tenant\)\.await\? \{/for app in Vec::<NodeId>::new() {/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::a_late_image_of_a_purged_app_counts_for_the_quota -- --exact"
PLACEHOLDER=0

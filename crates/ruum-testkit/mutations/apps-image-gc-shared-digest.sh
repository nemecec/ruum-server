# The image sweep fails to protect digests recorded on kept deployments, allowing deletion of an
# image digest shared between an old release and a live or previewed version (card IMAGE-LIFE,
# Rule 1).
DESCRIPTION="image sweep deletes an image digest shared with a kept deployment"
FILE="crates/ruum-core/src/apps/image_gc.rs"
PERL='s/\.filter\(\|r\| protects_row\(r, reclaim_old_versions\)\)\n(\s*)\.filter_map\(\|r\| r\.image_digest\.as_deref\(\)\)/.filter(|_| false)\n$1.filter_map(|r: &ImageDeployment| r.image_digest.as_deref())/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::shared_image_digest_is_never_deleted_while_kept_version_needs_it -- --exact"
PLACEHOLDER=0

# A trash hook that comes after the restore ends the access that a person gave after it (card PUBLISH-2).
DESCRIPTION="the trash hook does not look when a grant was made"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/rows\.retain\(\|b\| b\.created_at <= until\);/let _ = until;/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_late_trash_hook_leaves_what_a_person_gave_after_the_restore -- --exact"
PLACEHOLDER=0

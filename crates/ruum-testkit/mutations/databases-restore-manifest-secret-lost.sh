# A column that is secret in the manifest alone is personal after a restore over its rename (card
# MAIL-1, DATABASES-2).
DESCRIPTION="a restore point forgets the classes that only the manifest has"
FILE="crates/ruum-core/src/databases/classes/kept.rs"
PERL='s/\.filter\(\|_\| r\.is_live\(\)\);/.filter(|_| false);/'
TESTS="-p ruum-core --lib databases::classes::kept::tests::a_secret_of_the_manifest_alone_is_kept -- --exact"
PLACEHOLDER=0

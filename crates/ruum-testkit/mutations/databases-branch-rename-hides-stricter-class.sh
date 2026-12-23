# The live database renames a column and makes it stricter: its masked branches do not notice, and
# their previews go on with values that are too clear (card MAIL-1, DATABASES-4).
DESCRIPTION="an outdated branch is found by the old name of the column only"
FILE="crates/ruum-core/src/databases/classes/kept.rs"
PERL='s/\.and_then\(\|place\| places\.get\(&place\)\)/.and_then(|place| places.get(\&place).filter(|_| false))/'
TESTS="-p ruum-core --lib databases::classes::kept::tests::a_branch_is_outdated_by_a_stricter_class_only -- --exact"
PLACEHOLDER=0

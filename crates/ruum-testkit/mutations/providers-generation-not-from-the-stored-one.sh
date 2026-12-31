# The next generation is not counted from the stored one (card PROVSAFE).
DESCRIPTION="a stored number far ahead stops every later report"
FILE="crates/ruum-core/src/providers/store.rs"
PERL='s/row\.map_or\(0, \|r\| r\.generation\)\.saturating_add\(1\)/row.map_or(0, |r| r.generation.min(1)).saturating_add(1)/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::the_state_of_an_app_does_not_depend_on_a_clock -- --exact"
PLACEHOLDER=0

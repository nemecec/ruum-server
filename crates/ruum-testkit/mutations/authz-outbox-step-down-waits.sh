# Behind a hold the old content role of a person stays (review of card TREE-1). Security rule: a
# step down from "can edit" to "can view" does not wait for the repair of another row.
DESCRIPTION="a step down waits behind a hold"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/let mut all = role_steps\(units\(updates\)\);/let mut all = units(updates);/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_step_down_goes_behind_a_hold -- --exact"
PLACEHOLDER=0

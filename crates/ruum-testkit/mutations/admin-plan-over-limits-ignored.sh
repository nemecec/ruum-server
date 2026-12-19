# A smaller plan goes through while the space holds more than it allows (card PLAN-ADMIN, backlog
# T-318). Rule (STEP3 "Plan changes by a platform admin", design 21.7): a downgrade over a count is
# refused with `409 plan_over_limits` and no override; the space's people choose what goes.
DESCRIPTION="setTenantPlan ignores the counts over a lower limit"
FILE="crates/ruum-core/src/admin/plan.rs"
PERL='s/if !over\.is_empty\(\) \{/if false {/'
TESTS="-p ruum-core --lib admin::plan::tests::plan_changes_apply_at_once_and_are_audited -- --exact"
PLACEHOLDER=0

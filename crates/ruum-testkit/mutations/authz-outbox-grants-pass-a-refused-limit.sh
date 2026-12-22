# Later grants pass a row whose refused update takes rights away (card TREE-1). Security rule: a
# new member with "can view" never gets the membership without the limit.
DESCRIPTION="a refused narrowing touch does not hold the grants back"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/Stage::TouchGranting \| Stage::DeleteNarrowing => false,/Stage::TouchGranting | Stage::DeleteNarrowing => true,/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_refused_narrowing_touch_holds_grants_but_no_revocation -- --exact"
PLACEHOLDER=0

# A static collection that lost its lease lists all the other indexes and keeps the tenant's site
# lock (card IMAGE-LIFE, backlog T-303).
DESCRIPTION="a static collection without its lease goes on with the indexes"
FILE="crates/ruum-core/src/apps/static_site.rs"
PERL='s/(A stopped sweep only holds the lock\.\s*if )super::sweep_lease::must_stop\(\)/${1}false/'
TESTS="-p ruum-core --lib apps::deployments::tests::a_stopped_static_gc_leaves_the_rest_of_a_listing -- --exact"
PLACEHOLDER=0

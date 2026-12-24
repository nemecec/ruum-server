# A static collection that lost its lease goes through all the other files and keeps the tenant's site
# lock (card IMAGE-LIFE, backlog T-303).
DESCRIPTION="a static collection without its lease goes on with the files"
FILE="crates/ruum-core/src/apps/static_site.rs"
PERL='s/(only hold the site lock\.\s*if )super::sweep_lease::must_stop\(\)/${1}false/'
TESTS="-p ruum-core --lib apps::deployments::tests::a_stopped_static_gc_leaves_the_rest_of_the_files -- --exact"
PLACEHOLDER=0

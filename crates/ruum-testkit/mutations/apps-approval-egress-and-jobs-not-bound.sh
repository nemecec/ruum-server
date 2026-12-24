# An approval is not bound to the internet addresses and the scheduled jobs (card PUBLISH-2): the live
# version loses a job, and the approved version brings it back although nobody approved that.
DESCRIPTION="CHANGE_KEYS without egress and jobs_changed"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/    "egress",\n    "jobs_changed",\n//'
TESTS="-p ruum-core --lib apps::deployments::tests::node22_pipeline::a_request_names_the_addresses_and_jobs_and_binds_them -- --exact"
PLACEHOLDER=0

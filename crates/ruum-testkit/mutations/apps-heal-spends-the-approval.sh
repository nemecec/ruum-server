# An agent's approved rollback to a lost image takes the approval before it looks for the image
# (card APP-HEAL): the answer invites a retry, and the retry needs a new approval.
DESCRIPTION="a rollback to a lost image uses up the agent's approval"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/self\.refuse_a_lost_image\(dep\)\.await\?;//'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::a_lost_image_does_not_use_an_agents_approval -- --exact"
PLACEHOLDER=0

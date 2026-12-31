# The start check does not ask the run gate (card PROVSAFE).
DESCRIPTION="a preview starts over a cap or from the trash"
FILE="crates/ruum-core/src/apps/deployments/node22.rs"
PERL='s/match self\.run_gate\(\)\.ask\(id\.tenant, id\.app, env\)\.await \{/match self.run_gate().ask(id.tenant, id.app, env).await.map(|_| Ok::<(), Refusal>(())) {/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::a_start_check_asks_the_run_gate -- --exact"
PLACEHOLDER=0

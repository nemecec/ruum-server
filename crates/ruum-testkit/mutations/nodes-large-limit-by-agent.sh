# Each agent of a person counts as a caller of its own.
# Rule: a person and the agents that act for the person are one caller (nodes/large.rs).
DESCRIPTION="LargeTurns::take counts by the actor, not by the person"
FILE="crates/ruum-core/src/nodes/large.rs"
PERL='s/ctx\s*\.actor\s*\.effective_user\(\)\s*\.map_or\(ctx\.actor\.actor\.id\.0, \|u\| u\.0\)/ctx.actor.actor.id.0/'
TESTS="-p ruum-core --lib nodes::large::tests"
PLACEHOLDER=0

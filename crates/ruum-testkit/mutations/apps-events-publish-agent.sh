# An event has no place for an agent, so an agent's delegation publishes nothing (card R-6b3).
DESCRIPTION="an event that an agent caused is stored as if the person did it"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if q\.delegation\.as_ref\(\)\.is_some_and\(\|d\| d\.agent\.is_some\(\)\) \{/if false {/'
TESTS="-p ruum-runtime-api --test t6_world events::a_delegation_that_carries_an_agent_publishes_nothing"
PLACEHOLDER=0

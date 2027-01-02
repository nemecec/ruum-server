# A server that stops does not wait for a claim that is on its way (review of card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a server that stops does not wait for a claim that is on its way"
FILE="crates/ruum-runtime-api/src/events.rs"
PERL='s/let claimed = self\.core\.claim\(&query\)\.await\?;/drop(places);\n        let claimed = self.core.claim(&query).await?;\n        let Ok(mut places) = self.free.clone().try_acquire_many_owned(limit) else {\n            return Ok(Vec::new());\n        };/'
TESTS="-p ruum-runtime-api --test t6_world deliveries::a_claim_on_its_way_at_the_stop_goes_back -- --exact"
PLACEHOLDER=0

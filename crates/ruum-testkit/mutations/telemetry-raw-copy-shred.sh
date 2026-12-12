# The erasure job skips the first app of the tenant. Since card G-4 (backlog T-183) the job walks
# the app directory and then the apps that still hold keys, and each walk alone covers an app
# with keys; so the mutation skips the first app in both walks (both go in app ID order), or it
# would be equivalent (it survived the strict nightly of run 29).
DESCRIPTION="the erasure job skips the first app"
FILE="crates/ruum-core/src/telemetry/erasure.rs"
PERL='s/for app in &page \{/for app in page.iter().skip(1) {/; s/for app in apps \{/for app in apps.into_iter().skip(1) {/'
TESTS="-p ruum-core --lib telemetry::tests::raw::removal_shreds_every_app_in_one_tenant -- --exact"
PLACEHOLDER=0

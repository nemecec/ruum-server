# The core signs static file links for an app in the trash (decision 0008-4). Security rule: an
# app in the trash serves nothing (the host lookup leaves it out), and the core's static/file
# route, which a gateway that is not what it should be can call directly, checks it too.
DESCRIPTION="the core signs links for the files of an app in the trash"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/if standing\.trashed \{/if false \&\& standing.trashed {/'
TESTS="-p ruum-gateway --test static_links the_core_signs_links_only_for_serving_static_deployments -- --exact"
PLACEHOLDER=0

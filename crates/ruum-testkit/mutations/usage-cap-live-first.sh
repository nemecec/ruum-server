# The previews' cap suspends the live apps too (card I-8, decision 0006-18). Rule: at a hard cap
# the previews stop first; the live app serves until the cap of the space.
DESCRIPTION="the cap of the previews suspends the live apps"
FILE="crates/ruum-core/src/usage/caps.rs"
PERL='s/\} else if self\.previews\.reached\(used\) \{\n\s*CapLevel::PreviewsStopped/} else if self.previews.reached(used) {\n            CapLevel::Suspended/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::caps_stop_previews_first -- --exact"
PLACEHOLDER=0

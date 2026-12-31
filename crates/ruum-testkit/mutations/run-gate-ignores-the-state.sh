# The one rule does not look at the state of the app (card TRASHSTOP).
DESCRIPTION="an app that the platform suspended may run"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/return Err\(Refusal::Stopped\);\n(\s+\}\n\s+_ => \{\})/$1/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::an_app_below_a_trashed_folder_does_not_run -- --exact"
PLACEHOLDER=0

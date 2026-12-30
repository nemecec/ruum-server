DESCRIPTION="a terminated container supplies the exit code during pod removal"
FILE="crates/ruum-runtime/src/kube/pod.rs"
PERL='s/if removed \{\n            return PodView::Ended\(ExitStatus::of\(ExitReason::Killed\)\);/if false {\n            return PodView::Ended(ExitStatus::of(ExitReason::Killed));/'
TESTS="-p ruum-runtime --lib kube::pod::tests::removal_marks_take_precedence_over_container_exit_codes -- --exact"
PLACEHOLDER=0

# PATH and LD_* of an app's manifest stay out of the container's environment (card SBX-2, finding
# S-1). Security rule: the readiness probe runs beside the supervisor, so without its rlimits and
# its redactor; with LD_PRELOAD or PATH it would run app code there.
DESCRIPTION="the loader settings of an app reach the readiness probe"
FILE="crates/ruum-runtime/src/kube/pod.rs"
PERL='s/    name == "PATH" \|\| name\.starts_with\("LD_"\)/    name.is_empty()/'
TESTS="-p ruum-runtime --test kube the_launch_bounds_files_and_the_probe_gets_no_loader_settings"
PLACEHOLDER=0

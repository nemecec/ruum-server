# A wake moves PATH and LD_* of a record that the release before card SBX-2 made into the sealed
# launch data (Kimi round 2 of SBX-2). Security rule: the readiness probe of the new run, which
# runs without the supervisor's rlimits, never loads app code.
DESCRIPTION="the loader settings of an older record stay in the pod's environment after a wake"
FILE="crates/ruum-runtime/src/kube/loader_env.rs"
PERL='s/        if !rec\.env\.iter\(\)\.any\(plain\) \{/        if rec.run > 0 {/'
TESTS="-p ruum-runtime --test kube a_wake_moves_the_loader_settings_of_an_older_record_into_the_launch"
PLACEHOLDER=0

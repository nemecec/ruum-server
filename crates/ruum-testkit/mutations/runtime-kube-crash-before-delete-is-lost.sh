# A crash of the app just before its pod is deleted counts as an end by the platform (card SANDBOX-2,
# independent Kimi review finding 2). Rule: the automatic rollback counts every crash of a release.
DESCRIPTION="a crash before the delete of its pod is no crash"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/&& !ended_before_its_delete\(p\)//'
TESTS="-p ruum-runtime --test kube a_crash_before_the_delete_of_its_pod_stays_a_crash"
PLACEHOLDER=0

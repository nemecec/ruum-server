# The read-back of a sandbox pod takes ephemeral-storage only as request and limit together (card
# SBX-2, finding S-1, Kimi round 1). Security rule: a pod without the limit is not the driver's.
DESCRIPTION="a pod with only the ephemeral-storage request passes the read-back"
FILE="crates/ruum-runtime/src/kube/pod.rs"
PERL='s/if eph\("limits"\) != eph\("requests"\) \{/if eph("limits") \&\& !eph("limits") {/'
TESTS="-p ruum-runtime --lib the_ephemeral_storage_limit_is_sent_and_held_across_a_rolling_update"
PLACEHOLDER=0

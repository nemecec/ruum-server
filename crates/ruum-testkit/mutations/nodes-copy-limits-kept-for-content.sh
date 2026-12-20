# The in-memory node store keeps the limit lock of a copy while it copies the file content
# (card LIMITS-3; review of LIMITS-3, required change 2). Rule: the in-memory content store
# takes the same lock for the storage quota, and the in-memory lock cannot be taken twice, so
# the copy drops its lock once the typed copies count and before the content copy (or a
# folder copy with an app and a file never ends).
DESCRIPTION="the in-memory node store keeps the copy's limit lock during the content copy"
FILE="crates/ruum-core/src/nodes/memory.rs"
PERL='s/^        drop\(limits\);$/        let _kept = \&limits;/'
TESTS="-p ruum-core --lib nodes::copy_limits_tests::memory_impl::a_folder_copy_with_content_and_an_app -- --exact"
PLACEHOLDER=0

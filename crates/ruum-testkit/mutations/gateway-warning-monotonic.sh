DESCRIPTION="the pause between two warnings follows the wall clock"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/self\.due_at\(monotonic_secs\(\)\)/self.due_at(std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs())/'
TESTS="-p ruum-gateway --lib connections::tests::a_warning_that_repeats_is_written_once_and_counted"

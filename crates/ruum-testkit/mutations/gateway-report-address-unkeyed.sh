# The address buckets are plain hashes, so a reader of the store finds an address by trying all
# of them (card REPORT-LIM, design 9.6 and 21.2: no IP addresses stored).
DESCRIPTION="the report address buckets are not keyed"
FILE="crates/ruum-gateway/src/reports/address.rs"
PERL='s/let mut h = blake3::Hasher::new_keyed\(key\);/let mut h = blake3::Hasher::new(); let _ = key;/'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0

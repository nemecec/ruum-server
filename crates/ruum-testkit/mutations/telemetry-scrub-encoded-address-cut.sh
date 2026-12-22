# Card PRIV-2 (Kimi's last review): the length limit of a person is on the decoded value.
DESCRIPTION="a long encoded address is hashed as it is written"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/v\.len\(\) > MAX_PERSON_BYTES && percent_decoded\(v\)\.len\(\) > MAX_PERSON_BYTES/v.len() > MAX_PERSON_BYTES/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::a_long_encoded_address_is_the_same_person -- --exact"
PLACEHOLDER=0

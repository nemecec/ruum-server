# Card PRIV-2 (review T-5, PV-2): one person has one stand-in in a field, in free text and in a lookup.
DESCRIPTION="a field is hashed as it is written"
FILE="crates/ruum-core/src/telemetry/classify.rs"
PERL='s/AttrValue::Str\(s\) => p\.pseudonym_of_canonical\(&scrub::canonical_value\(s\)\)/AttrValue::Str(s) => p.pseudonym_of_canonical(s)/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::one_person_has_one_pseudonym -- --exact"
PLACEHOLDER=0

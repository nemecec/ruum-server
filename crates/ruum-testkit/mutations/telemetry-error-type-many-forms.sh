# Card PRIV-2 (Kimi review, finding 15): the type of an error has one form, readable or as a stand-in.
DESCRIPTION="a readable error type is hashed as it is written"
FILE="crates/ruum-core/src/telemetry/errors.rs"
PERL='s/StoredValue::Text\(s\) => classify::person_pseudonym\(privacy, &AttrValue::Str\(s\.clone\(\)\)\),/StoredValue::Text(s) => privacy.pseudonym(\&SqlValue::Text(s)),/'
TESTS="-p ruum-core --lib telemetry::errors::tests::a_readable_type_has_the_form_of_its_stand_in -- --exact"
PLACEHOLDER=0

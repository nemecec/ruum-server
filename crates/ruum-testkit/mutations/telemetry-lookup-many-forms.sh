# Card PRIV-2 (review T-5, PV-2): a lookup finds a person in any form of the value.
DESCRIPTION="a looked-up value is hashed as it is typed"
FILE="crates/ruum-core/src/telemetry/query.rs"
PERL='s/let p = classify::person_pseudonym\(\s*&(crate::privacy::HmacPseudonymizer::new\(app_telemetry_key\(&key, app\)\)),\s*&AttrValue::Str\(value\.to_owned\(\)\),\s*\);/let p = $1.pseudonym_of_canonical(value);/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_lookup_finds_the_person_in_any_form -- --exact"
PLACEHOLDER=0

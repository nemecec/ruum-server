# A report session is free again after a 503 only when the core says that it stored nothing
# (card APPREAD).
CARD="APPREAD"
DESCRIPTION="any 503 of the core counts as nothing stored"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/Some\(REPORT_NOT_STORED\) => Ok/Some(REPORT_NOT_STORED) | Some(_) | None => Ok/; s/_ => Err\(CoreError\("\/reports\/file: status 503"\.into\(\)\)\),//'
TESTS="-p ruum-gateway --lib reports::tests::a_503_without_the_cores_word_is_no_answer -- --exact"
PLACEHOLDER=0

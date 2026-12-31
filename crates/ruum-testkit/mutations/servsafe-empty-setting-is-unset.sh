# A setting that is set but empty counts as not set (card SERVSAFE).
DESCRIPTION="an empty setting counts as not set"
FILE="crates/ruum-core/src/process.rs"
PERL='s/"" => Err\(format!\(\s*"\{name\} is set but empty; set a value, or do not set it"\s*\)\),/"" => Ok(None),/'
TESTS="-p ruum-core --lib process::"
PLACEHOLDER=0

DESCRIPTION="a question for a sandbox that ends early stays in the map"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/let _clear = ClearAsk \{\n\s*asked,\n\s*key: key_of\(&query\),\n\s*\};/let _clear = std::mem::ManuallyDrop::new(ClearAsk { asked, key: key_of(\&query) });/'
TESTS="-p ruum-gateway --lib sandbox::tests::a_panicking_flight_clears_its_entry_so_later_requests_succeed"

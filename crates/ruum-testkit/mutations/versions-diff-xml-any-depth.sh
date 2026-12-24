# A diff reads XML of any depth (card FILES-SAFE, FILES-1). Rule: no content of a user overflows the
# stack, which ends the server process with the requests of every tenant.
DESCRIPTION="the XML diff has no depth limit"
FILE="crates/ruum-core/src/versions/plugins.rs"
PERL='s/if stack\.len\(\) > MAX_XML_DEPTH \{/if false {/'
TESTS="-p ruum-core --lib versions::plugins::tests::deeply_nested_xml_falls_back_and_does_not_overflow_the_stack -- --exact"
PLACEHOLDER=0

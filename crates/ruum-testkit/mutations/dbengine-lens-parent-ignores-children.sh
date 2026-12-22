# Card SQL-SAFE (deep review 1, SQL-3) mutation: the lens view of a parent shows the personal values of its children.
# Security rule: the lens view of a parent table masks a column as strictly as the strictest of its children and partitions. Needs RUUM_DBHOST_URL.
CARD="SQL-SAFE"
DESCRIPTION="the lens view of a parent shows the personal values of its children"
FILE="crates/ruum-dbengine/src/postgres/setup.rs"
PERL='s/let spec = &spec\.with_inheritance\(catalog\);//'
TESTS="-p ruum-dbengine --lib postgres::tests::limits::the_lens_of_a_parent_is_as_strict_as_its_descendants -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0

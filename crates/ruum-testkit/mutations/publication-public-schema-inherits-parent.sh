# Card V-1b mutation: `read_public_schema` inherits through `parent->read_public_schema`, so
# child branch nodes (including `data: full` branches) become readable when a live database is
# published.
# Security rule: `public_schema_reader` / `read_public_schema` must NEVER inherit through `parent`.
DESCRIPTION="read_public_schema inherits through parent->read_public_schema in schema.zed"
FILE="contracts/authz/schema.zed"
PERL='s/permission read_public_schema = public_schema_reader/permission read_public_schema = public_schema_reader + parent->read_public_schema/'
TESTS="-p ruum-core --lib publication::tests::publish_database_writes_non_inheriting_relation_and_branches_stay_unreadable -- --exact"
PLACEHOLDER=0

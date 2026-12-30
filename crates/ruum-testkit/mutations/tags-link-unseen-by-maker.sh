# A caller attaches and detaches every tag that it does not see, not only one that it made.
# Security rule: a limited caller links a tag that it does not see only when the same actor made it
# (tags/rules.rs, `links_unseen`).
DESCRIPTION="TagCaller::links_unseen does not ask who made the tag"
FILE="crates/ruum-core/src/tags/rules.rs"
PERL='s/tag\.created_by == ctx\.actor && self\.check_write\(ctx\)\.is_ok\(\)/{ let _ = tag; self.check_write(ctx).is_ok() }/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0

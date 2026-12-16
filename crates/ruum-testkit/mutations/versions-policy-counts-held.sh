# The version policy counts a held version against keep_count (card APPS-STG review): a version
# that an app deployment, a typed node or a database column names then pushes an unnamed version
# out of the count, although it is kept anyway.
DESCRIPTION="the version policy counts held versions against keep_count"
FILE="crates/ruum-core/src/versions/policy.rs"
PERL='s/if v\.labeled \|\| v\.is_head \|\| v\.held \{/if v.held { unnamed_kept += 1; continue; } if v.labeled || v.is_head {/'
TESTS="-p ruum-core --lib versions::policy::tests::a_held_version_takes_no_keep_count_slot -- --exact"
PLACEHOLDER=0

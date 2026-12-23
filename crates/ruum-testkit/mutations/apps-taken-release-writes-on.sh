# A release whose record another server took over still writes (card PUBLISH-2): after a lost live switch
# it goes live and grants behind the repair or the trash.
DESCRIPTION="the memory store ignores the fence of a release"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/Some\(r\) if r\.fence\(\) == f => Ok\(\(\)\),\s*_ => Err\(super::release_run_lost\(\)\),/_ => Ok(()),/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_release_whose_record_was_taken_writes_nothing_more -- --exact"
PLACEHOLDER=0

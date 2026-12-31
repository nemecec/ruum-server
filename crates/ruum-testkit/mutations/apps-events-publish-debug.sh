# The content of an event is in no log line (card R-6b3).
DESCRIPTION="the wire type of an event prints its content"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/\.field\("len", &self\.content\.len\(\)\)/.field("len", &self.content)/'
TESTS="-p ruum-core --lib apps::runtime_api::tests::an_event_on_its_way_is_not_printed"
PLACEHOLDER=0

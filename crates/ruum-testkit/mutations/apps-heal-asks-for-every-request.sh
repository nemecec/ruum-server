# The directory forgets that a lost image is not rebuilt now (card APP-HEAL): every request of a
# visitor starts again and asks the registry and the store.
DESCRIPTION="each request for an app with a lost image asks the registry again"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/ImageLostAnswer::NotRunning\(retry\) => self\.note_lost\(&key, row, retry\),/ImageLostAnswer::NotRunning(_) => Flight::NotRunning,/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_lost_image_answers_starting_while_it_is_rebuilt -- --exact"
PLACEHOLDER=0

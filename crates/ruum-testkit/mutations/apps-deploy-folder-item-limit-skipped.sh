# Folder deployments bound visited subfolders and total visited items, not only packed files
# (card APPREAD). Rule: a folder deployment refuses folders over the subfolder or item cap
# with 422 and a hint in plain words.
CARD="APPREAD"
DESCRIPTION="folder deployment skips visited subfolder and item caps"
FILE="crates/ruum-core/src/apps/deployments/source.rs"
PERL='s/visited_items > walk\.max_items/false/; s/visited_folders > walk\.max_folders/false/'
TESTS="-p ruum-core --lib apps::deployments::tests::folder_source_bounds_subfolders_and_visited_items -- --exact"
PLACEHOLDER=0

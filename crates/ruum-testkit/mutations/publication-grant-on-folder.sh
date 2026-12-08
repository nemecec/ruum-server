# Card V-1a mutation: the public grant is written on the project folder as well as the item.
# Security rule: grants only add rights; a public tuple must never be written on the project folder.
DESCRIPTION="updateProjectPublication also writes a public viewer tuple on the project folder"
FILE="crates/ruum-core/src/publication/memory.rs"
PERL='s/let updates = tuple_diff\(old_audience, &old_items, audience, &items, &others\);/let mut updates = tuple_diff(old_audience, \&old_items, audience, \&items, \&others); if audience != Audience::Private { updates.push(RelationshipUpdate::Touch(crate::authz::tuples::public_viewer(project, crate::authz::SubjectRef::any_anonymous()))); }/'
TESTS="-p ruum-core --lib publication::tests::grant_is_on_item_only_and_later_siblings_and_copies_stay_private -- --exact"
PLACEHOLDER=0

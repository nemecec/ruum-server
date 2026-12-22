# A split write deletes the relations that take rights away together with the others, before the
# new ones come (card TREE-1). Security rule: no part gives a right that neither the old nor the
# new state gives; a member who goes from "can edit" to "can view" never manages the space.
DESCRIPTION="a split write treats content_* and editors_share_off as ordinary grants"
FILE="crates/ruum-core/src/authz/batch.rs"
PERL='s/let narrowing = NARROWING\.contains\(&relation\);/let narrowing = NARROWING.contains(\&relation) \&\& relation.is_empty();/'
TESTS="-p ruum-core --lib authz::batch::tests::no_part_gives_more_than_the_old_and_the_new_state -- --exact"
PLACEHOLDER=0

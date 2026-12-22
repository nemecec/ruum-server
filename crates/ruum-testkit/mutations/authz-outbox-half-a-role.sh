# A later row takes over single relationships, not the role of the person (Kimi, TREE1-OUTBOX-1).
# Security rule: a membership never waits in one row and its limit in another.
DESCRIPTION="a later row takes over only a part of a role"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/_ => Key::One\(r\.clone\(\)\),/_ => Key::One(r.clone()),\n        }; match 0 { 0 => Key::One(u.relationship().clone()), _ => unreachable!(),/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_later_row_takes_over_what_it_names -- --exact"
PLACEHOLDER=0

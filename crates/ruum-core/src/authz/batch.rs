//! How a list of relationship updates becomes requests to the engine (card TREE-1, AUTHZ-1).
//!
//! SpiceDB refuses a write with more than 1,000 updates ([`MAX_UPDATES`]) and a write that names
//! one relationship twice. Every engine sends what [`parts`] makes: the last update of each
//! relationship, in requests of at most [`WRITE_PART`]. A list that fits is one request, so it
//! stays atomic.
//!
//! # The order of the parts
//!
//! A longer list is not atomic: a check can run between two parts, and a crash can leave some of
//! them out until the retry. So the parts go in an order in which nobody ever has a right that
//! neither the state before nor the state after gives ([`Stage`]):
//!
//! 1. touches of the relations that take rights away ([`NARROWING`]);
//! 2. deletes of the relations that give rights;
//! 3. the `parent` changes. `parent` carries rights and also the setting `editors_can_share`
//!    that takes `share` away, so the delete and the touch of one node stay in one request;
//! 4. touches of the relations that give rights;
//! 5. deletes of the relations that take rights away.
//!
//! After step 2 only the common part of both states is left, and steps 4 and 5 add only what
//! the new state gives. "Deletes first" alone would be wrong: a member who goes from "can edit"
//! to "can view" would have no `content_*` relation for a moment, which means "manages
//! everything".

use super::{ObjectRef, Relationship, RelationshipUpdate};
use std::collections::{HashMap, HashSet};

/// The most updates that SpiceDB takes in one write (its default, which no deployment of ours
/// changes).
pub const MAX_UPDATES: usize = 1000;

/// The most updates that we send in one write.
pub const WRITE_PART: usize = 500;

/// The relations that take rights away: a permission of `schema.zed` subtracts them. The test
/// `narrowing_relations_follow_the_schema` compares the list (and `parent`) with the schema.
pub const NARROWING: [&str; 4] = [
    "editors_share_off",
    "content_viewer",
    "content_commenter",
    "content_editor",
];

/// The relation that both gives and takes rights (see the module docs).
const PARENT: &str = "parent";

/// The place of an update in a split write, in this order (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    TouchNarrowing,
    DeleteGranting,
    Parent,
    TouchGranting,
    DeleteNarrowing,
}

impl Stage {
    pub fn of(u: &RelationshipUpdate) -> Self {
        let relation = u.relationship().relation.as_str();
        let narrowing = NARROWING.contains(&relation);
        match u {
            _ if relation == PARENT => Stage::Parent,
            RelationshipUpdate::Touch(_) if narrowing => Stage::TouchNarrowing,
            RelationshipUpdate::Touch(_) => Stage::TouchGranting,
            RelationshipUpdate::Delete(_) if narrowing => Stage::DeleteNarrowing,
            RelationshipUpdate::Delete(_) => Stage::DeleteGranting,
        }
    }

    /// Whether an update of this stage only takes rights away.
    pub fn narrows(self) -> bool {
        self <= Stage::DeleteGranting
    }
}

/// Updates that must be in one request: one update, or the `parent` changes of one node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub stage: Stage,
    pub updates: Vec<RelationshipUpdate>,
}

/// The last update of each relationship, in the order of the list.
pub(super) fn last_of_each(updates: Vec<RelationshipUpdate>) -> Vec<RelationshipUpdate> {
    let mut seen: HashSet<Relationship> = HashSet::with_capacity(updates.len());
    let mut out: Vec<RelationshipUpdate> = updates
        .into_iter()
        .rev()
        .filter(|u| seen.insert(u.relationship().clone()))
        .collect();
    out.reverse();
    out
}

/// The updates as units in the order of their stages, without repeats.
pub fn units(updates: Vec<RelationshipUpdate>) -> Vec<Unit> {
    let mut out: Vec<Unit> = Vec::new();
    let mut parents: HashMap<ObjectRef, usize> = HashMap::new();
    for u in last_of_each(updates) {
        let stage = Stage::of(&u);
        if stage == Stage::Parent {
            let object = u.relationship().object.clone();
            if let Some(&i) = parents.get(&object) {
                out[i].updates.push(u);
                continue;
            }
            parents.insert(object, out.len());
        }
        out.push(Unit {
            stage,
            updates: vec![u],
        });
    }
    // A stable sort: the order inside a stage stays.
    out.sort_by_key(|u| u.stage);
    out
}

/// The requests for `updates`, in order (see the module docs). An empty list gives one empty
/// request, so every write has an answer.
pub fn parts(updates: Vec<RelationshipUpdate>) -> Vec<Vec<RelationshipUpdate>> {
    parts_of(updates, WRITE_PART)
}

fn parts_of(updates: Vec<RelationshipUpdate>, max: usize) -> Vec<Vec<RelationshipUpdate>> {
    let updates = last_of_each(updates);
    if updates.len() <= max {
        return vec![updates];
    }
    let mut out: Vec<Vec<RelationshipUpdate>> = Vec::new();
    let mut part: Vec<RelationshipUpdate> = Vec::new();
    for unit in units(updates) {
        if !part.is_empty() && part.len() + unit.updates.len() > max {
            out.push(std::mem::take(&mut part));
        }
        part.extend(unit.updates);
    }
    out.push(part);
    out
}

#[cfg(test)]
mod tests {
    use super::super::memory::MemoryAuthz;
    use super::super::schema::{AllowedSubject, Expr, Schema};
    use super::super::{Authz, SubjectRef};
    use super::*;
    use std::collections::BTreeSet;

    fn touch(t: &str) -> RelationshipUpdate {
        RelationshipUpdate::Touch(t.parse().unwrap())
    }

    fn delete(t: &str) -> RelationshipUpdate {
        RelationshipUpdate::Delete(t.parse().unwrap())
    }

    /// Walks a schema and collects the relations that a permission subtracts (`negative`: an odd
    /// number of subtractions above).
    struct Walk<'a> {
        schema: &'a Schema,
        seen: HashSet<(String, String, bool)>,
        negative: BTreeSet<String>,
    }

    impl Walk<'_> {
        fn name(&mut self, definition: &str, name: &str, negative: bool) {
            if !self
                .seen
                .insert((definition.to_string(), name.to_string(), negative))
            {
                return;
            }
            let schema = self.schema;
            let Some(def) = schema.definitions.get(definition) else {
                return;
            };
            if let Some(allowed) = def.relations.get(name) {
                if negative {
                    self.negative.insert(name.to_string());
                }
                for a in allowed {
                    if let AllowedSubject::Set(t, r) = a {
                        self.name(t, r, negative);
                    }
                }
            } else if let Some(e) = def.permissions.get(name) {
                self.expr(definition, e, negative);
            }
        }

        fn expr(&mut self, definition: &str, e: &Expr, negative: bool) {
            match e {
                Expr::Ref(n) => self.name(definition, n, negative),
                Expr::Arrow(rel, perm) => {
                    self.name(definition, rel, negative);
                    let schema = self.schema;
                    for a in schema.definitions[definition]
                        .relations
                        .get(rel)
                        .into_iter()
                        .flatten()
                    {
                        let (AllowedSubject::Object(t)
                        | AllowedSubject::Set(t, _)
                        | AllowedSubject::Wildcard(t)) = a;
                        self.name(t, perm, negative);
                    }
                }
                Expr::Union(a, b) | Expr::Intersect(a, b) => {
                    self.expr(definition, a, negative);
                    self.expr(definition, b, negative);
                }
                Expr::Exclude(a, b) => {
                    self.expr(definition, a, negative);
                    self.expr(definition, b, !negative);
                }
            }
        }
    }

    /// A new relation that a permission subtracts must come into [`NARROWING`], or a split write
    /// could give a right for a moment. `editors_cannot_share` is no right: it says what `share`
    /// takes away, so the walk reaches it only through `share`. Started from it, the signs would
    /// be turned round, and `editors_share_on`, which gives `share` back, would look narrowing.
    #[test]
    fn narrowing_relations_follow_the_schema() {
        let schema = Schema::contract();
        let mut w = Walk {
            schema: &schema,
            seen: HashSet::new(),
            negative: BTreeSet::new(),
        };
        for (d, def) in &schema.definitions {
            for p in def.permissions.keys() {
                if p != "editors_cannot_share" {
                    w.name(d, p, false);
                }
            }
        }
        let mut want: BTreeSet<String> = NARROWING.iter().map(|r| r.to_string()).collect();
        want.insert(PARENT.to_string());
        assert_eq!(w.negative, want);
    }

    #[test]
    fn the_last_update_of_a_relationship_wins() {
        let (a, b) = ("node:a#viewer@user:u", "node:b#viewer@user:u");
        let p = parts(vec![touch(a), touch(b), touch(b), delete(a)]);
        assert_eq!(p, vec![vec![touch(b), delete(a)]]);
        assert_eq!(parts(Vec::new()), vec![Vec::new()]);
    }

    #[test]
    fn a_long_list_goes_in_parts() {
        let many: Vec<_> = (0..WRITE_PART * 2 + 1)
            .map(|i| touch(&format!("node:n{i}#viewer@user:u")))
            .collect();
        let p = parts(many.clone());
        assert_eq!(
            p.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![WRITE_PART, WRITE_PART, 1]
        );
        assert_eq!(p.concat(), many);
        // A list that fits stays one request, in its own order.
        assert_eq!(parts(many[..WRITE_PART].to_vec()).len(), 1);
    }

    #[test]
    fn the_parent_changes_of_a_node_stay_together() {
        let ups = vec![
            touch("node:n#parent@node:new"),
            touch("node:x#viewer@user:u"),
            delete("node:n#parent@node:old"),
            delete("node:x#editor@user:u"),
        ];
        let p = parts_of(ups, 1);
        assert_eq!(
            p,
            vec![
                vec![delete("node:x#editor@user:u")],
                vec![
                    touch("node:n#parent@node:new"),
                    delete("node:n#parent@node:old")
                ],
                vec![touch("node:x#viewer@user:u")],
            ]
        );
    }

    /// The rights of the two people of the next test on its nodes.
    async fn rights(authz: &MemoryAuthz) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for user in ["m", "ed"] {
            let subject = SubjectRef::object(ObjectRef::new("user", user));
            for node in ["root", "closed", "open", "f"] {
                for p in ["view", "comment", "edit", "manage", "share"] {
                    if authz
                        .check(&subject, p, &ObjectRef::new("node", node), None)
                        .await
                        .unwrap()
                    {
                        out.insert(format!("{user} {p} {node}"));
                    }
                }
            }
        }
        out
    }

    /// Splits each change into the smallest parts and checks after every part that nobody has a
    /// right that neither the state before nor the state after gives.
    #[tokio::test]
    async fn no_part_gives_more_than_the_old_and_the_new_state() {
        let base = [
            "node:root#team@tenant:t",
            "node:root#manager@tenant:t#administer",
            "tenant:t#members_can_share@user:*",
            "node:closed#parent@node:root",
            "node:closed#editors_share_off@user:*",
            "node:open#parent@node:root",
            "node:f#parent@node:closed",
            "node:f#editor@user:ed",
        ];
        let cases: Vec<(Vec<&str>, Vec<RelationshipUpdate>)> = vec![
            // "Can edit" becomes "can view".
            (
                vec!["tenant:t#member@user:m", "tenant:t#content_editor@user:m"],
                vec![
                    delete("tenant:t#content_editor@user:m"),
                    touch("tenant:t#member@user:m"),
                    touch("tenant:t#content_viewer@user:m"),
                ],
            ),
            // A guest becomes a member who can view.
            (
                vec!["tenant:t#guest@user:m"],
                vec![
                    delete("tenant:t#guest@user:m"),
                    touch("tenant:t#member@user:m"),
                    touch("tenant:t#content_viewer@user:m"),
                ],
            ),
            // A member who can view leaves.
            (
                vec!["tenant:t#member@user:m", "tenant:t#content_viewer@user:m"],
                vec![
                    delete("tenant:t#content_viewer@user:m"),
                    delete("tenant:t#member@user:m"),
                ],
            ),
            // A folder moves between two folders where editors cannot share.
            (
                vec![
                    "node:closed2#parent@node:root",
                    "node:closed2#editors_share_off@user:*",
                ],
                vec![
                    delete("node:f#parent@node:closed"),
                    touch("node:f#parent@node:closed2"),
                    touch("node:open#viewer@user:ed"),
                ],
            ),
        ];
        for (i, (before, change)) in cases.into_iter().enumerate() {
            let authz = MemoryAuthz::default();
            let start = base.iter().copied().chain(before).map(touch).collect();
            authz.write(start).await.unwrap();
            let old = rights(&authz).await;
            let mut seen = Vec::new();
            for part in parts_of(change, 1) {
                authz.write(part).await.unwrap();
                seen.push(rights(&authz).await);
            }
            let new = seen.last().unwrap().clone();
            for (step, now) in seen.iter().enumerate() {
                for r in now {
                    assert!(
                        old.contains(r) || new.contains(r),
                        "case {i}, part {step}: `{r}` is in neither state"
                    );
                }
            }
        }
    }
}

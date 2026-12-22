//! What the public lens does with the columns of a view (card PRIV-1, finding PV-10):
//! [`ClassMap::restrict_views`] and the second lock in [`mark_result`]. The privacy suite runs the
//! same rule on a real database (`query.public_view_no_pseudonym`).

use super::*;
use DataClass::{Normal as N, Personal as P, Secret as S};
use serde_json::json;

/// The classes of the columns of view `v` for the public; a person confirmed every column of
/// every view as `normal`. `more` are other views: name, columns, definition.
fn view_classes(
    engine: EngineKind,
    sql: &str,
    columns: &[&str],
    more: &[(&str, &[&str], &str)],
) -> Vec<DataClass> {
    let mut m = ClassMap::default();
    for (t, c, k) in [
        ("people", "id", N),
        ("people", "team", N),
        ("people", "email", P),
        ("people", "token", S),
        ("teams", "id", N),
        ("teams", "label", N),
        ("teams", "since", N),
        ("safe", "id", N),
        ("safe", "note", N),
        ("secrets", "id", N),
        ("secrets", "note", P),
        // Columns with the name of a table.
        ("teams", "people", N),
        ("people", "people", N),
    ] {
        m.add(t, c, k);
    }
    let mut views = Vec::new();
    for (name, columns, sql) in [("v", columns, sql)].iter().chain(more) {
        for c in *columns {
            m.add(name, c, N);
        }
        views.push(ViewDefinition {
            name: (*name).to_string(),
            columns: columns.iter().map(|c| (*c).to_string()).collect(),
            sql: (*sql).to_string(),
        });
    }
    m.restrict_views(engine, &views, &["v".to_string()].into());
    columns
        .iter()
        .map(|c| m.class("v", c).expect("a column"))
        .collect()
}

/// The Postgres definitions are as `pg_get_viewdef` writes them.
#[test]
fn a_view_column_computed_from_a_restricted_one_is_restricted_for_the_public() {
    let cases: &[(&str, &[&str], &[DataClass])] = &[
        (
            " SELECT id,\n    email AS ref\n   FROM people;",
            &["id", "ref"],
            &[N, P],
        ),
        (
            " SELECT p.id, lower(p.email) AS a, 'x'::text || p.email AS b, p.token AS c \
             FROM people p JOIN teams t ON t.id = p.id;",
            &["id", "a", "b", "c"],
            &[N, P, P, S],
        ),
        // The whole row holds every column.
        (
            " SELECT people.id, to_json(people.*) AS j FROM people;",
            &["id", "j"],
            &[N, S],
        ),
        // As Postgres writes it back (`people.*`), and as a person writes it.
        (
            " SELECT md5((people.*)::text) AS a, md5(people::text) AS b, id FROM people;",
            &["a", "b", "id"],
            &[S, S, N],
        ),
        (
            " SELECT people.*::people AS a, id FROM people;",
            &["a", "id"],
            &[S, N],
        ),
        (
            " SELECT id, people AS a FROM people;",
            &["id", "a"],
            &[N, S],
        ),
        (
            " SELECT people AS a, t.id FROM (people JOIN teams t ON ((t.id = 1)));",
            &["a", "id"],
            &[S, N],
        ),
        // The same name as a column of a table that the view reads alone.
        (" SELECT people AS head FROM teams;", &["head"], &[N]),
        // A filter by a restricted column shows no value of it.
        (
            " SELECT team, count(*) AS n FROM people WHERE email IS NOT NULL GROUP BY team;",
            &["team", "n"],
            &[N, N],
        ),
        // The columns of a subquery, a WITH or a set operation cannot be followed.
        (
            " SELECT id FROM ( SELECT people.email AS id FROM people) s;",
            &["id"],
            &[P],
        ),
        (
            " WITH x AS ( SELECT people.email AS id FROM people) SELECT id FROM x;",
            &["id"],
            &[P],
        ),
        (
            " SELECT people.id FROM people UNION SELECT people.email FROM people;",
            &["id"],
            &[P],
        ),
        // An output alias with the name of a table alias hides nothing.
        (" SELECT lower(p.email) AS p FROM people p;", &["p"], &[P]),
        // Nothing restricted: every form stays, with the words of types and EXTRACT.
        (
            " SELECT s.label, EXTRACT(year FROM s.since) AS y, \
             s.since::timestamp without time zone AS t, s.label::character varying AS c \
             FROM ( SELECT teams.label, teams.since FROM teams) s;",
            &["label", "y", "t", "c"],
            &[N, N, N, N],
        ),
        (
            " SELECT teams.label FROM teams UNION ALL SELECT teams.label FROM teams;",
            &["label"],
            &[N],
        ),
        // A function in FROM with the name of a table (review of PRIV-1): the column is not the one
        // of the table.
        (
            " SELECT p.id, teams.label FROM people p, LATERAL substr(p.email, 3) teams(label);",
            &["id", "label"],
            &[P, P],
        ),
        (
            " SELECT p.id, teams.label FROM (people p CROSS JOIN LATERAL \
             unnest(string_to_array(p.email, '@'::text)) WITH ORDINALITY teams(label, n));",
            &["id", "label"],
            &[P, P],
        ),
        (
            " SELECT p.id, teams.teams FROM people p, LATERAL substr(p.email, 3) AS teams;",
            &["id", "x"],
            &[P, P],
        ),
        // The name that a function has by itself, here also the name of a table.
        (
            " SELECT p.id, safe.note AS ref FROM people p, LATERAL safe(p.email);",
            &["id", "ref"],
            &[P, P],
        ),
        (
            " SELECT note AS ref FROM (people p CROSS JOIN public.safe(p.email));",
            &["ref"],
            &[P],
        ),
        // A call in the condition of a join gives no columns.
        (
            " SELECT p.id, t.label FROM (people p JOIN teams t ON ((lower(p.email) = \
             lower(t.label)))) WHERE (length(p.email) > 3);",
            &["id", "label"],
            &[N, N],
        ),
        (
            " SELECT p.id, s.note FROM people p JOIN teams t ON lower(p.email) = t.label \
             JOIN safe(p.email) s ON true;",
            &["id", "note"],
            &[P, P],
        ),
        // A function over plain columns, and one in WHERE, change nothing.
        (
            " SELECT t.id, x.label FROM teams t, LATERAL substr(t.label, 3) x(label);",
            &["id", "label"],
            &[N, N],
        ),
        (
            " SELECT p.id FROM people p WHERE (lower(p.email) = 'x'::text) ORDER BY (abs(p.id));",
            &["id"],
            &[N],
        ),
        // Quoted aliases that differ only in case (Kimi's second review of PRIV-1).
        (
            " SELECT \"PA\".id, \"PA\".people AS ref, \"PA\".email AS e \
             FROM (teams \"Pa\" JOIN people \"PA\" ON (true));",
            &["id", "ref", "e"],
            &[N, N, P],
        ),
        (
            " SELECT \"PA\".note AS n, \"Pa\".note AS m \
             FROM (safe \"Pa\" JOIN secrets \"PA\" ON (true));",
            &["n", "m"],
            &[P, N],
        ),
        // A quoted alias in lower case is the unquoted one.
        (
            " SELECT p.note AS n FROM (secrets \"p\" JOIN safe s ON (true));",
            &["n"],
            &[P],
        ),
        // One name for two relations: the strictest of them.
        (
            " SELECT s.id, x.note FROM safe s, LATERAL ( SELECT s.note FROM secrets s) x;",
            &["id", "note"],
            &[P, P],
        ),
        (
            " SELECT safe.id, x.note FROM secrets safe, LATERAL ( SELECT safe.note FROM safe) x;",
            &["id", "note"],
            &[P, P],
        ),
        // A column that the server does not know counts as restricted.
        (" SELECT id, fresh AS f FROM teams;", &["id", "f"], &[N, P]),
    ];
    for (sql, columns, want) in cases {
        let got = view_classes(EngineKind::Postgres, sql, columns, &[]);
        assert_eq!(got, *want, "{sql}");
    }
}

#[test]
fn restricted_views_follow_other_views() {
    let more: &[(&str, &[&str], &str)] = &[
        (
            "inner_v",
            &["id", "ref"],
            " SELECT id, email AS ref FROM people;",
        ),
        (
            "active",
            &["id"],
            " SELECT id FROM people WHERE email IS NOT NULL;",
        ),
    ];
    let pg = |sql: &str, c: &[&str]| view_classes(EngineKind::Postgres, sql, c, more);
    assert_eq!(
        pg(" SELECT id, ref AS r FROM inner_v;", &["id", "r"]),
        [N, P]
    );
    assert_eq!(pg(" SELECT count(id) AS n FROM active;", &["n"]), [N]);
}

#[test]
fn restricted_views_read_sqlite_statements() {
    let cases: &[(&str, &[&str], &[DataClass])] = &[
        (
            "CREATE VIEW v AS select id, Email ref from People",
            &["id", "ref"],
            &[N, P],
        ),
        (
            "create view v(a, b) as select email, id from people",
            &["a", "b"],
            &[P, N],
        ),
        (
            "create view v as select * from teams",
            &["id", "label", "since", "people"],
            &[N, N, N, N],
        ),
        (
            "create view v as select * from people",
            &["id", "team", "email", "people"],
            &[N, N, P, N],
        ),
        // SQLite takes a literal after a point for a column name.
        (
            "create view v as select people.'email' as a, id from people",
            &["a", "id"],
            &[P, P],
        ),
        // New names for the columns of a `*`: the names say nothing.
        (
            "create view v(email, id, x, y) as select * from people",
            &["email", "id", "x", "y"],
            &[S, S, S, S],
        ),
    ];
    for (sql, columns, want) in cases {
        let got = view_classes(EngineKind::Sqlite, sql, columns, &[]);
        assert_eq!(got, *want, "{sql}");
    }
}

#[test]
fn too_much_text_to_read_restricts_every_column() {
    let long = "x".repeat(VIEW_LIMITS.bytes);
    let sql = format!(" SELECT label FROM teams WHERE label <> '{long}';");
    assert_eq!(
        view_classes(EngineKind::Postgres, &sql, &["label"], &[]),
        [P]
    );
}

/// The engine gives the published views without text when they are over the limits: every column that
/// the server knows of them is restricted, and nothing else changes.
#[test]
fn a_view_that_was_not_read_has_only_restricted_columns() {
    for engine in [EngineKind::Postgres, EngineKind::Sqlite] {
        let mut m = ClassMap::default();
        m.add("v", "a", N);
        m.add("v", "b", S);
        m.add("teams", "label", N);
        let names: HashSet<String> = ["v".to_string(), "teams".to_string()].into();
        m.restrict_views(engine, &[ViewDefinition::unread("v".into())], &names);
        let class = |t, c| m.class(t, c).unwrap();
        assert_eq!([class("v", "a"), class("v", "b")], [P, S]);
        assert_eq!(class("teams", "label"), N);
    }
}

/// The second lock: no cell of a public answer holds a pseudonym, whatever the class says.
#[test]
fn the_public_lens_hides_a_pseudonym_in_a_normal_column() {
    let p = "p_8f3a91c2d4e5";
    let facts = [ColumnFacts {
        class: N,
        has_source: true,
    }];
    let hidden = serde_json::to_value(crate::privacy::HiddenValue::PERSONAL).unwrap();
    for cell in [
        json!(p),
        json!(format!("mail:{p}!")),
        json!([1, p]),
        json!({ "a": { "b": p } }),
    ] {
        let mut rows = vec![vec![cell], vec![json!("rose")], vec![json!(null)]];
        let marked = mark_result(Lens::Public, &facts, &mut rows);
        assert_eq!(marked[0].masking, Some(true));
        assert_eq!(
            rows,
            [vec![hidden.clone()], vec![json!("rose")], vec![json!(null)]]
        );
    }
    let mut rows = vec![vec![json!("p_8f3a91c2d4eg")], vec![json!("p_8F3A91C2D4E5")]];
    let before = rows.clone();
    let marked = mark_result(Lens::Public, &facts, &mut rows);
    assert_eq!((marked[0].masking, rows), (None, before));
}

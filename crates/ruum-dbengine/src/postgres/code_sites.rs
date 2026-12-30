//! The functions of a database that a statement can start, and the relations where it starts them
//! without a word about it ([`crate::DatabaseEngine::code_sites`], backlog T-573).
//!
//! A change of an agent runs as the owner of the tables. A function that the database had before can
//! read a `secret` column there and write its values to a column of a lower class. The text of the
//! change does not show that: it names the function, or only a table with a trigger, a rule, a
//! default or a check that calls it. This module reads from the catalog where such code is; the core
//! decides what a change reaches ([`crate::CodeSites`]).
//!
//! A body is text, and nothing in the catalog says what it reads, so every function counts, but for
//! one form ([`only_stamps`]): a trigger function that only sets columns of the new row to a constant,
//! the time or a random ID. Many databases have one (`updated_at`), and it reads nothing.
//!
//! The functions of the allow-listed extensions are not the tenant's and do not count.

use super::errors::internal;
use crate::error::EngineError;
use crate::model::CodeSites;
use sqlx::{PgConnection, Row};

/// The functions, procedures and aggregates of the tenant (as `depends::tenant_code_sql` says which
/// are its own). `$1` is the role name of the `owner` kind.
const FUNCTIONS: &str = "
select p.oid::pg_catalog.int8 as oid, p.proname::pg_catalog.text as name, p.prosrc as body,
       l.lanname operator(pg_catalog.=) 'plpgsql'
         and p.prorettype operator(pg_catalog.=) 'pg_catalog.trigger'::pg_catalog.regtype
         and p.proconfig is null as plain_trigger
  from pg_catalog.pg_proc p
  join pg_catalog.pg_language l on l.oid operator(pg_catalog.=) p.prolang
 where p.proowner operator(pg_catalog.=)
         (select r.oid from pg_catalog.pg_roles r where r.rolname operator(pg_catalog.=) $1)
    or p.pronamespace operator(pg_catalog.=) any (
         select n.oid from pg_catalog.pg_namespace n
          where pg_catalog.has_schema_privilege($1, n.oid, 'CREATE'))";

/// The built-in functions that take a query or the name of a table as text.
macro_rules! text_query {
    () => {
        "'_to_xml|ts_stat|ts_rewrite'"
    };
}

/// Where the functions `$1` are used, and which relations have a trigger that calls no function of
/// `$2` (the harmless ones) or a rule (`_RETURN` is the query of a view; Postgres refuses the name for
/// every other rule). `rel` is null for an object that is of no relation (an operator, a cast, a type,
/// the check of a domain), and for extended statistics and the key of a partitioned table: Postgres
/// reads these also for changes that touch no row. `planned`: see [`CodeSites::planned`]. Every policy
/// counts: it can read other relations, and what a view or another policy there calls is no dependency
/// of this one. A default (also of a domain), a check and the WHEN of a trigger can also read rows
/// through a built-in function that takes a query or the name of a table as text (`text_query`).
const SITES: &str = concat!(
    "
with uses as (
  select d.classid, d.objid
    from pg_catalog.pg_depend d
   where d.refclassid operator(pg_catalog.=) 'pg_catalog.pg_proc'::pg_catalog.regclass
     and d.refobjid operator(pg_catalog.=) any ($1::pg_catalog.oid[])
     and d.classid operator(pg_catalog.<>) 'pg_catalog.pg_proc'::pg_catalog.regclass
), sites as (
  select case u.classid
           -- Its function, or one in its WHEN.
           when 'pg_catalog.pg_trigger'::pg_catalog.regclass::pg_catalog.oid then
             (select t.tgrelid from pg_catalog.pg_trigger t where t.oid operator(pg_catalog.=) u.objid)
           when 'pg_catalog.pg_attrdef'::pg_catalog.regclass::pg_catalog.oid then
             (select ad.adrelid from pg_catalog.pg_attrdef ad where ad.oid operator(pg_catalog.=) u.objid)
           when 'pg_catalog.pg_constraint'::pg_catalog.regclass::pg_catalog.oid then
             (select nullif(k.conrelid, 0::pg_catalog.oid) from pg_catalog.pg_constraint k
               where k.oid operator(pg_catalog.=) u.objid)
           when 'pg_catalog.pg_rewrite'::pg_catalog.regclass::pg_catalog.oid then
             (select r.ev_class from pg_catalog.pg_rewrite r where r.oid operator(pg_catalog.=) u.objid)
           when 'pg_catalog.pg_policy'::pg_catalog.regclass::pg_catalog.oid then
             (select y.polrelid from pg_catalog.pg_policy y where y.oid operator(pg_catalog.=) u.objid)
           when 'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid then
             (select i.indrelid from pg_catalog.pg_index i where i.indexrelid operator(pg_catalog.=) u.objid)
         end as rel,
         u.classid operator(pg_catalog.=) any (array[
           'pg_catalog.pg_class'::pg_catalog.regclass, 'pg_catalog.pg_constraint'::pg_catalog.regclass
         ]::pg_catalog.oid[]) as planned
    from uses u
  union all
  select t.tgrelid, false from pg_catalog.pg_trigger t
   where not t.tgisinternal and t.tgfoid operator(pg_catalog.<>) all ($2::pg_catalog.oid[])
  union all
  select r.ev_class, false from pg_catalog.pg_rewrite r
   where r.rulename operator(pg_catalog.<>) '_RETURN'
     and r.ev_class operator(pg_catalog.>=) 16384::pg_catalog.oid
  union all
  select y.polrelid, false from pg_catalog.pg_policy y
  union all
  select ad.adrelid, false from pg_catalog.pg_attrdef ad
   where pg_catalog.pg_get_expr(ad.adbin, ad.adrelid) operator(pg_catalog.~) ",
    text_query!(),
    "
  union all
  select nullif(k.conrelid, 0::pg_catalog.oid), true from pg_catalog.pg_constraint k
   where k.contype operator(pg_catalog.=) 'c'
     and pg_catalog.pg_get_expr(k.conbin, k.conrelid) operator(pg_catalog.~) ",
    text_query!(),
    "
  union all
  -- The default of a domain: a column of the type can be in any table.
  select null::pg_catalog.oid, false from pg_catalog.pg_type y
   where pg_catalog.pg_get_expr(y.typdefaultbin, 0::pg_catalog.oid) operator(pg_catalog.~) ",
    text_query!(),
    "
  union all
  select t.tgrelid, false from pg_catalog.pg_trigger t
   where t.tgqual is not null
     and pg_catalog.pg_get_triggerdef(t.oid) operator(pg_catalog.~) ",
    text_query!(),
    "
)
select s.rel::pg_catalog.int8 as rel, pg_catalog.bool_or(s.planned) as planned
  from sites s group by s.rel"
);

/// Whoever owns it: the platform makes none, and Postgres lets only a superuser make one.
const EVENTS: &str = "
select exists (select 1 from pg_catalog.pg_event_trigger e
                where e.evtenabled operator(pg_catalog.<>) 'D')";

/// The code of the database in the session of `conn`; `owner` is the role name of the `owner` kind.
pub(super) async fn read(conn: &mut PgConnection, owner: &str) -> Result<CodeSites, EngineError> {
    let mut sites = CodeSites {
        events: sqlx::query_scalar(EVENTS)
            .persistent(false)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| internal("read the event triggers", e))?,
        ..CodeSites::default()
    };
    let (mut other, mut harmless): (Vec<i64>, Vec<i64>) = (Vec::new(), Vec::new());
    for r in sqlx::query(FUNCTIONS)
        .persistent(false)
        .bind(owner)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| internal("read the functions", e))?
    {
        let oid: i64 = r.get("oid");
        if r.get::<bool, _>("plain_trigger") && only_stamps(r.get("body")) {
            harmless.push(oid);
        } else {
            other.push(oid);
            sites.functions.insert(r.get("name"));
        }
    }
    for r in sqlx::query(SITES)
        .persistent(false)
        .bind(&other)
        .bind(&harmless)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| internal("read where functions are used", e))?
    {
        match r.get::<Option<i64>, _>("rel") {
            Some(oid) => {
                sites.relations.insert(oid as u32);
                if r.get("planned") {
                    sites.planned.insert(oid as u32);
                }
            }
            None => sites.anywhere = true,
        }
    }
    Ok(sites)
}

/// Whether a trigger body is `BEGIN NEW.<column> := <value>; ... RETURN NEW; END`, where each value
/// is a constant, the time or a random ID. A list of what is known: every other text, also one with
/// a comment or a quoted name, is not.
fn only_stamps(body: &str) -> bool {
    const VALUES: &[&str] = &[
        "now()",
        "clock_timestamp()",
        "statement_timestamp()",
        "transaction_timestamp()",
        "current_timestamp",
        "localtimestamp",
        "current_date",
        "gen_random_uuid()",
        "true",
        "false",
        "null",
    ];
    let name = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    let body = body.to_ascii_lowercase();
    let Some(rest) = body.trim().strip_prefix("begin") else {
        return false;
    };
    let rest = rest.trim_end_matches(|c: char| c == ';' || c.is_ascii_whitespace());
    let Some(rest) = rest.strip_suffix("end") else {
        return false;
    };
    if !rest.starts_with(|c: char| c.is_ascii_whitespace()) || !rest.trim_end().ends_with(';') {
        return false;
    }
    let mut parts: Vec<&str> = rest.split(';').map(str::trim).collect();
    // After the last `;`.
    parts.pop();
    let Some(last) = parts.pop() else {
        return false;
    };
    let returned: Vec<&str> = last.split_ascii_whitespace().collect();
    matches!(returned[..], ["return", "new" | "old" | "null"])
        && parts.iter().all(|p| {
            let Some((to, value)) = p.split_once(":=").or_else(|| p.split_once('=')) else {
                return false;
            };
            let value = value.trim();
            to.trim().strip_prefix("new.").is_some_and(name)
                && (VALUES.contains(&value)
                    || !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        })
}

#[cfg(test)]
mod tests {
    use super::only_stamps;

    #[test]
    fn only_a_body_that_reads_nothing_is_harmless() {
        for body in [
            "BEGIN NEW.updated_at = now(); RETURN NEW; END",
            "\nbegin\n  new.updated_at := current_timestamp;\n  new.seen := false;\n  return new;\nend;\n",
            "begin return null; end",
            "begin new.id := gen_random_uuid(); new.n := 0; return new; end;",
        ] {
            assert!(only_stamps(body), "{body}");
        }
        for body in [
            "",
            "begin end",
            "begin; end",
            "begin insert into log values (new.token); return new; end",
            "begin new.note := new.token; return new; end",
            "begin new.note := new; return new; end",
            "begin new.note := old.token; return new; end",
            "begin new.at := now(); perform leak(); return new; end",
            "begin new.at := leak(); return new; end",
            "begin new.at := (select max(token) from users); return new; end",
            "begin new.note := now() || new.token; return new; end",
            "begin new.at := now(); return new; exception when others then return new; end",
            "begin execute 'x'; return new; end",
            "begin new.at := now(); /* */ return new; end",
            "begin new.\"at\" := now(); return new; end",
            "declare x text; begin new.at := now(); return new; end",
            "begin if true then new.at := now(); end if; return new; end",
            "begin new.at := now(); return leak(new); end",
            "beginnew.at := now(); return new; end",
        ] {
            assert!(!only_stamps(body), "{body}");
        }
    }
}

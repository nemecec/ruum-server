//! The functions that a public database query may call (card CORE-3, backlog T-258; design 9.9),
//! by engine. Every other name is refused before the statement reaches the engine, so a function
//! of a later engine version, of an extension or of the tenant is not callable until someone
//! adds it here.
//!
//! What is on the lists: functions that compute from their arguments alone (and the clock), one
//! value per call. What is left out on purpose:
//!
//! - functions that read or change the state of the server, the session or the catalog, and
//!   functions that run a query or read a file given as text;
//! - one-call memory amplifiers, where a short statement makes a value of any size: `repeat`,
//!   `lpad`, `rpad`, `array_fill`, `format` and `printf` (a width), `zeroblob`, `randomblob`;
//! - aggregates whose value grows with the table (`string_agg`, `array_agg`, `json_agg`,
//!   `group_concat`): the row and byte caps act after the engine has built the value (Kimi review
//!   of CORE-3, finding 5);
//! - functions that return rows (`generate_series`, `unnest`, `json_each`,
//!   `regexp_split_to_table`): a row source is a table of `public_schema`, nothing else;
//! - functions that evaluate a path or query language of their own (`jsonb_path_query`).
//!
//! The list limits what a visitor writes. A view in `public_schema` runs what its owner wrote in
//! it, under the engine's own list. A value can still grow through nested calls and `||`; the
//! statement timeout, the 1 GB limit of a value and the rate limits bound that.
//!
//! The syntax forms that the parser reads as expressions of their own (`CAST`, `EXTRACT`,
//! `SUBSTRING`, `TRIM`, `POSITION`, `OVERLAY`, `CEIL`, `FLOOR`) are in `super::public_ast`.
//! On Postgres the engine's own list (`ruum_dbengine::postgres::allow`) stands behind this one;
//! on SQLite this is the only line.

use ruum_dbengine::EngineKind;

/// The same meaning on both engines.
const BOTH: &[&str] = &[
    // Aggregates and window functions.
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "row_number",
    "rank",
    "dense_rank",
    "percent_rank",
    "cume_dist",
    "ntile",
    "lag",
    "lead",
    "first_value",
    "last_value",
    "nth_value",
    // Nulls.
    "coalesce",
    "nullif",
    // Numbers.
    "abs",
    "ceil",
    "ceiling",
    "floor",
    "round",
    "trunc",
    "sign",
    "sqrt",
    "power",
    "pow",
    "exp",
    "ln",
    "log",
    "log10",
    "mod",
    "degrees",
    "radians",
    "pi",
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "atan2",
    "random",
    // Text.
    "lower",
    "upper",
    "length",
    "octet_length",
    "substr",
    "substring",
    "ltrim",
    "rtrim",
    "trim",
    "replace",
    "concat",
    "concat_ws",
    // The clock (keywords without parentheses; both dialects read them as calls).
    "current_date",
    "current_time",
    "current_timestamp",
    "localtime",
    "localtimestamp",
];

const POSTGRES: &[&str] = &[
    "bool_and",
    "bool_or",
    "every",
    "any_value",
    "stddev",
    "stddev_pop",
    "stddev_samp",
    "variance",
    "var_pop",
    "var_samp",
    "corr",
    "mode",
    "percentile_cont",
    "percentile_disc",
    "greatest",
    "least",
    "num_nulls",
    "num_nonnulls",
    "cbrt",
    "div",
    "width_bucket",
    "initcap",
    "char_length",
    "character_length",
    "btrim",
    "left",
    "right",
    "reverse",
    "strpos",
    "starts_with",
    "split_part",
    "translate",
    "string_to_array",
    "array_to_string",
    "regexp_replace",
    "regexp_match",
    "regexp_count",
    "regexp_substr",
    "ascii",
    "chr",
    "md5",
    "unaccent",
    "similarity",
    // Dates and times.
    "now",
    "date_part",
    "date_trunc",
    "date_bin",
    "age",
    "make_date",
    "make_time",
    "make_timestamp",
    "make_timestamptz",
    "make_interval",
    "to_char",
    "to_date",
    "to_timestamp",
    "to_number",
    "justify_days",
    "justify_hours",
    "justify_interval",
    "timezone",
    // Arrays and ranges.
    "array_length",
    "array_position",
    "cardinality",
    "isempty",
    "lower_inc",
    "upper_inc",
    // JSON.
    "to_json",
    "to_jsonb",
    "row_to_json",
    "json_build_object",
    "jsonb_build_object",
    "json_build_array",
    "jsonb_build_array",
    "json_extract_path",
    "json_extract_path_text",
    "jsonb_extract_path",
    "jsonb_extract_path_text",
    "json_typeof",
    "jsonb_typeof",
    "json_array_length",
    "jsonb_array_length",
    // Text search.
    "to_tsvector",
    "to_tsquery",
    "plainto_tsquery",
    "phraseto_tsquery",
    "websearch_to_tsquery",
    "ts_rank",
    "ts_rank_cd",
    "ts_headline",
    // Maps (PostGIS, in the schema `extensions` of the search path): shapes in, values out.
    "st_x",
    "st_y",
    "st_astext",
    "st_asgeojson",
    "st_point",
    "st_makepoint",
    "st_makeenvelope",
    "st_setsrid",
    "st_distance",
    "st_dwithin",
    "st_contains",
    "st_within",
    "st_intersects",
    "st_area",
    "st_length",
    "st_centroid",
];

const SQLITE: &[&str] = &[
    "total",
    "ifnull",
    "iif",
    "instr",
    "unicode",
    "char",
    "hex",
    "date",
    "time",
    "datetime",
    "julianday",
    "unixepoch",
    "strftime",
    "timediff",
    "json",
    "json_valid",
    "json_type",
    "json_extract",
    "json_array",
    "json_object",
    "json_array_length",
];

/// Whether a public query may call the function `name` on `engine`. `name` is folded as the
/// engine folds it (a quoted name keeps its case on Postgres, so `"LOWER"` is another function).
pub(super) fn is_allowed(engine: EngineKind, name: &str) -> bool {
    BOTH.contains(&name)
        || match engine {
            EngineKind::Postgres => POSTGRES.contains(&name),
            EngineKind::Sqlite => SQLITE.contains(&name),
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No name is on two lists, and none is a name that the other checks refuse.
    #[test]
    fn the_lists_are_clean() {
        let mut seen = std::collections::HashSet::new();
        for name in BOTH.iter().chain(POSTGRES) {
            assert!(seen.insert(*name), "{name} twice");
        }
        for name in SQLITE {
            assert!(!BOTH.contains(name), "{name} twice");
        }
        for name in BOTH.iter().chain(POSTGRES).chain(SQLITE) {
            assert_eq!(*name, name.to_ascii_lowercase());
            assert!(
                !super::super::rules::PUBLIC_FORBIDDEN_NAMES.contains(name),
                "{name} is forbidden"
            );
        }
    }
}

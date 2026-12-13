//! The console's data studio, under `/admin/apps/<name>/tables`: what a
//! database tool does, for each application, in plain forms (no JavaScript,
//! on a phone too).
//!
//! * `/tables`: the base at a glance (its tables as cards, searched), its
//!   diagram (`?view=diagram`: the tables and their relations, declared with
//!   `REFERENCES` or guessed from a column's name), a dump of it all as SQL
//!   (`?view=dump`), a new table (`/tables/new`);
//! * `/tables/<t>`: its rows (a `WHERE` filter, sorted by a column, pages of
//!   25 to 500, rows chosen and deleted, a link from a value to the row it
//!   points to), its structure (a column added, an index made or dropped, the
//!   table emptied or dropped behind its typed name), its relations, the
//!   profile of its columns (filled, distinct, smallest, largest, histograms,
//!   most frequent values), its DDL, rows imported from CSV, and exported
//!   (CSV, JSON, SQL); SQL to start from (select, join, insert, update);
//! * `/tables/<t>/row`: one row, changed, duplicated, deleted, or a new one,
//!   with the rows pointing to it;
//! * the query tab: the last queries, `EXPLAIN`, the result exported as CSV
//!   and drawn (bars, a line, a ring).
//!
//! Every write is SQL with parameters (values typed with `CAST(? AS ...)`),
//! one transaction, after the form's CSRF token; a read checks that what it
//! runs is one statement that changes nothing.

#[path = "admin_studio_viz.rs"]
mod viz;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use hyper::header::{self, HeaderValue};
use hyper::{Response, StatusCode};
use memoire_orm::{ColumnType, TableSchema, Value};
use serde_json::Value as Json;

pub(crate) use viz::CSS;
use viz::{icon, type_badge};

use super::{Cx, app_base, app_page, bytes, esc, html, note, redirect, schema_of, url_decode, url_encode};
use crate::embedded::{Embedded, TableInfo};
use crate::engine::MAIN;
use crate::server::apps::App;
use crate::server::{HttpBody, State, full};
use crate::sql::{Script, SqlResult};

/// The sizes a page of rows can have.
const PAGE_SIZES: [u64; 5] = [25, 50, 100, 250, 500];
/// Rows of a page when none is asked.
const PAGE_SIZE: u64 = 50;
/// The most rows an export holds (of each table, for a dump).
const EXPORT_ROWS: u64 = 100_000;
/// The columns of a new table's form.
const NEW_COLUMNS: usize = 10;
/// Queries the query tab remembers, for each application.
const HISTORY: usize = 20;
/// The profile reads the most frequent values of tables up to this size.
const PROFILE_ROWS: i64 = 200_000;
/// Characters of a value in the grid.
const CELL_CHARS: usize = 80;
/// The largest CSV an import takes.
pub(super) const IMPORT_BYTES: usize = 16 << 20;
/// The most rows of one import.
const IMPORT_ROWS: usize = 50_000;
/// Rows of one `INSERT` of an import.
const IMPORT_CHUNK: usize = 200;

type Answer<T> = std::result::Result<T, String>;
type Query = HashMap<String, String>;
/// Which column of the table each column of a CSV fills, and its rows.
type Csv = (Vec<Option<String>>, Vec<Vec<String>>);

/// The types a new column can have, as written in SQL.
const TYPES: [&str; 15] = [
    "BIGSERIAL",
    "BIGINT",
    "INTEGER",
    "SMALLINT",
    "DOUBLE PRECISION",
    "REAL",
    "TEXT",
    "BOOLEAN",
    "TIMESTAMPTZ",
    "TIMESTAMP",
    "DATE",
    "TIME",
    "UUID",
    "JSONB",
    "BYTEA",
];

// ---------------------------------------------------------------------------
// SQL
// ---------------------------------------------------------------------------

/// `name` as a quoted SQL identifier.
pub(super) fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The SQL type of a column's type.
fn sql_type(kind: ColumnType) -> &'static str {
    match kind {
        ColumnType::Bool => "BOOLEAN",
        ColumnType::SmallInt => "SMALLINT",
        ColumnType::Int => "INTEGER",
        ColumnType::BigInt => "BIGINT",
        ColumnType::Real => "REAL",
        ColumnType::Double => "DOUBLE PRECISION",
        ColumnType::Text => "TEXT",
        ColumnType::Bytes => "BYTEA",
        ColumnType::Uuid => "UUID",
        ColumnType::Timestamp => "TIMESTAMP",
        ColumnType::TimestampTz => "TIMESTAMPTZ",
        ColumnType::Date => "DATE",
        ColumnType::Time => "TIME",
        ColumnType::Json => "JSONB",
        _ => "TEXT",
    }
}

/// `?` as a value of `kind`: text as it is, anything else cast.
fn typed(kind: ColumnType) -> String {
    match kind {
        ColumnType::Text => "?".into(),
        other => format!("CAST(? AS {})", sql_type(other)),
    }
}

fn is_number(kind: ColumnType) -> bool {
    kind.is_integer() || kind.is_float()
}

fn is_time(kind: ColumnType) -> bool {
    matches!(kind, ColumnType::Timestamp | ColumnType::TimestampTz | ColumnType::Date)
}

/// A value as text (NULL: none).
fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::Bytes(b) => Some(format!("\\x{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())),
        other => crate::sql::value::to_text(other),
    }
}

/// A value as an SQL literal.
fn literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
        Value::I32(n) => n.to_string(),
        Value::I64(n) => n.to_string(),
        Value::F64(f) if f.is_finite() => format!("{f:?}"),
        Value::F64(_) => "NULL".into(),
        other => format!("'{}'", text_of(other).unwrap_or_default().replace('\'', "''")),
    }
}

/// `text` as an SQL literal of a column of `kind` (a number as it is).
fn literal_text(text: &str, kind: ColumnType) -> String {
    if is_number(kind) && text.parse::<f64>().is_ok() {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "''"))
    }
}

/// `text` on one line, cut at `max` characters.
fn short(text: &str, max: usize) -> String {
    let line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if line.chars().count() <= max {
        return line;
    }
    let mut out: String = line.chars().take(max).collect();
    out.push('…');
    out
}

/// Runs one statement that changes nothing.
fn read(state: &State, app: &App, sql: &str, params: Vec<Value>) -> Answer<SqlResult> {
    let script = Script::parse(sql).map_err(|e| e.to_string())?;
    if script.len() != 1 || script.writes() {
        return Err("only one statement that reads is allowed here".into());
    }
    let batch = [(&script, params.as_slice())];
    let mut results =
        crate::sql::run_values(&app.engine, MAIN, &state.schemas, &batch, false).map_err(|e| e.to_string())?;
    results.pop().and_then(|mut r| r.pop()).ok_or_else(|| "no result".to_owned())
}

/// Runs statements in one transaction; their results, in order.
fn write(state: &State, app: &App, statements: &[(String, Vec<Value>)]) -> Answer<Vec<SqlResult>> {
    let scripts: Vec<Script> = statements
        .iter()
        .map(|(s, _)| Script::parse(s))
        .collect::<memoire_orm::Result<_>>()
        .map_err(|e| e.to_string())?;
    let batch: Vec<(&Script, &[Value])> = scripts.iter().zip(statements).map(|(s, (_, p))| (s, p.as_slice())).collect();
    let results = crate::sql::run_values(&app.engine, MAIN, &state.schemas, &batch, true).map_err(|e| e.to_string())?;
    Ok(results.into_iter().flatten().collect())
}

fn count_of(r: &SqlResult) -> u64 {
    r.rows.first().and_then(|r| r.first()).and_then(text_of).and_then(|v| v.parse().ok()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// The base: its tables and their relations
// ---------------------------------------------------------------------------

/// A relation: a column of a table holds keys of another.
#[derive(Clone, Debug, PartialEq)]
struct Rel {
    from: String,
    from_col: String,
    to: String,
    to_col: String,
    /// Guessed from the column's name (`client_id` → `clients`), not declared.
    guessed: bool,
}

/// The columns of a table's schema (as stored by the engine).
fn schema_columns(info: &TableInfo) -> Vec<Json> {
    info.schema.get("columns").and_then(Json::as_array).cloned().unwrap_or_default()
}

fn primary_key(info: &TableInfo) -> Option<String> {
    schema_columns(info)
        .iter()
        .find(|c| c.get("primaryKey").and_then(Json::as_bool) == Some(true))
        .and_then(|c| c.get("name").and_then(Json::as_str))
        .map(str::to_owned)
}

/// The relations between `tables`: those of `REFERENCES`, then those a
/// column's name tells (`client_id` → `clients`, `category_id` → `categories`).
fn relations(tables: &[TableInfo]) -> Vec<Rel> {
    let mut out = Vec::new();
    for t in tables {
        let pk = primary_key(t);
        for c in schema_columns(t) {
            let name = c.get("name").and_then(Json::as_str).unwrap_or_default();
            if let Some(r) = c.get("references").filter(|r| !r.is_null()) {
                let to = r.get("table").and_then(Json::as_str).unwrap_or_default();
                if tables.iter().any(|x| x.name == to) {
                    out.push(Rel {
                        from: t.name.clone(),
                        from_col: name.to_owned(),
                        to: to.to_owned(),
                        to_col: r.get("column").and_then(Json::as_str).unwrap_or("id").to_owned(),
                        guessed: false,
                    });
                }
            }
        }
        for col in &t.columns {
            if Some(col) == pk.as_ref() || out.iter().any(|r| r.from == t.name && r.from_col == *col) {
                continue;
            }
            let Some(stem) = col.strip_suffix("_id").filter(|s| !s.is_empty()) else { continue };
            let mut candidates = vec![format!("{stem}s"), format!("{stem}es"), stem.to_owned()];
            if let Some(base) = stem.strip_suffix('y') {
                candidates.push(format!("{base}ies"));
            }
            if let Some(target) = candidates.iter().find_map(|c| tables.iter().find(|x| x.name == *c)) {
                out.push(Rel {
                    from: t.name.clone(),
                    from_col: col.clone(),
                    to: target.name.clone(),
                    to_col: primary_key(target).unwrap_or_else(|| "id".into()),
                    guessed: true,
                });
            }
        }
    }
    out
}

/// The tables grouped by family: those whose names start with the same word
/// (`apple_transactions`, `apple_used_nonces` → `apple`), a table named as the
/// plural of a family's word joining it (`matches` → `match`, `categories` →
/// `category`), the migrations' tables together. A word of one table only
/// makes no family: its table goes with the others (`None`, last). Families in
/// the order of their word, tables in theirs.
fn families<'a>(names: &[&'a str]) -> Vec<(Option<String>, Vec<&'a str>)> {
    let bare = |n: &'a str| n.trim_start_matches('_');
    // The words some name goes on after (`apple` of `apple_used_nonces`).
    let prefixes: BTreeSet<&str> = names.iter().filter_map(|n| bare(n).split_once('_').map(|(w, _)| w)).collect();
    let word = |n: &'a str| -> String {
        let n = bare(n);
        if n.ends_with("migrations") {
            return "migrations".into();
        }
        match n.split_once('_') {
            Some((w, _)) => w.to_owned(),
            None => {
                let singular = [
                    n.strip_suffix("ies").map(|b| format!("{b}y")),
                    n.strip_suffix("es").map(str::to_owned),
                    n.strip_suffix('s').map(str::to_owned),
                ];
                singular.into_iter().flatten().find(|w| prefixes.contains(w.as_str())).unwrap_or_else(|| n.to_owned())
            }
        }
    };
    let words: Vec<String> = names.iter().map(|n| word(n)).collect();
    let mut groups: BTreeMap<Option<String>, Vec<&'a str>> = BTreeMap::new();
    for (n, w) in names.iter().zip(&words) {
        let shared = words.iter().filter(|x| *x == w).count() > 1;
        groups.entry(shared.then(|| w.clone())).or_default().push(n);
    }
    let mut out: Vec<(Option<String>, Vec<&'a str>)> = groups.into_iter().filter(|(k, _)| k.is_some()).collect();
    let others: Vec<&'a str> = names.iter().copied().filter(|n| !out.iter().any(|(_, v)| v.contains(n))).collect();
    for (_, v) in &mut out {
        v.sort_unstable();
    }
    if !others.is_empty() {
        out.push((None, others));
    }
    out
}

/// The anchor of a family in the overview.
fn family_id(family: Option<&str>) -> String {
    format!("family-{}", family.map_or_else(|| "others".to_owned(), url_encode))
}

/// Every table of the application, and their relations.
struct Base {
    tables: Vec<TableInfo>,
    rels: Vec<Rel>,
}

impl Base {
    fn load(app: &App) -> Answer<Base> {
        let tables = Embedded::from_engine(app.engine.clone()).tables().map_err(|e| e.to_string())?;
        let rels = relations(&tables);
        Ok(Base { tables, rels })
    }

    fn get(&self, name: &str) -> Option<&TableInfo> {
        self.tables.iter().find(|t| t.name == name)
    }
}

/// A table, as the studio needs it.
struct Table {
    name: String,
    schema: &'static TableSchema,
    info: TableInfo,
    /// As `GET /v1/tables` describes it.
    desc: Json,
    rows: i64,
    bytes: i64,
}

impl Table {
    fn load(state: &State, app: &App, base: &Base, name: &str) -> Answer<Table> {
        let db = Embedded::from_engine(app.engine.clone());
        let schema = schema_of(state, &db, name).map_err(|e| e.to_string())?;
        let info = base.get(name).cloned().ok_or_else(|| format!("table `{name}` does not exist"))?;
        Ok(Table {
            name: info.name.clone(),
            schema,
            desc: crate::server::table_json(&info),
            rows: info.rows,
            bytes: info.bytes,
            info,
        })
    }

    fn pk(&self) -> Option<&'static memoire_orm::ColumnDef> {
        self.schema.columns.get(self.schema.primary_key)
    }

    fn kind(&self, column: &str) -> ColumnType {
        self.schema.columns.iter().find(|c| c.name == column).map_or(ColumnType::Text, |c| c.kind)
    }

    /// The columns as the table stores them, in order.
    fn columns(&self) -> Vec<Col> {
        let list = self.desc.get("columns").and_then(Json::as_array).cloned().unwrap_or_default();
        list.iter()
            .map(|c| {
                let name = c.get("name").and_then(Json::as_str).unwrap_or_default().to_owned();
                let flag = |k: &str| c.get(k).and_then(Json::as_bool).unwrap_or(false);
                Col {
                    kind: self.kind(&name),
                    nullable: c.get("nullable").and_then(Json::as_bool).unwrap_or(true),
                    primary_key: flag("primaryKey"),
                    auto_increment: flag("autoIncrement"),
                    unique: flag("unique"),
                    default: c.get("default").filter(|d| !d.is_null()).map(|d| match d {
                        Json::String(s) => s.clone(),
                        other => other.to_string(),
                    }),
                    name,
                }
            })
            .collect()
    }

    fn indexes(&self) -> Vec<(Option<String>, Vec<String>, bool)> {
        self.info.indexes.iter().map(|i| (i.name.clone(), i.columns.clone(), i.unique)).collect()
    }

    /// `CREATE TABLE` and its `CREATE INDEX`.
    fn ddl(&self, rels: &[Rel]) -> String {
        let cols = self.columns();
        let lines: Vec<String> = cols
            .iter()
            .map(|c| {
                let mut line = format!("  {} ", ident(&c.name));
                line.push_str(match (c.primary_key && c.auto_increment, c.kind) {
                    (true, ColumnType::BigInt) => "BIGSERIAL",
                    (true, ColumnType::Int | ColumnType::SmallInt) => "SERIAL",
                    (_, k) => sql_type(k),
                });
                if c.primary_key {
                    line.push_str(" PRIMARY KEY");
                } else {
                    if !c.nullable {
                        line.push_str(" NOT NULL");
                    }
                    if c.unique {
                        line.push_str(" UNIQUE");
                    }
                }
                if let Some(d) = &c.default {
                    let _ = write!(line, " DEFAULT {}", default_sql(d, c.kind));
                }
                if let Some(r) = rels.iter().find(|r| r.from == self.name && r.from_col == c.name && !r.guessed) {
                    let _ = write!(line, " REFERENCES {} ({})", ident(&r.to), ident(&r.to_col));
                }
                line
            })
            .collect();
        let mut out = format!("CREATE TABLE {} (\n{}\n);\n", ident(&self.name), lines.join(",\n"));
        for (name, columns, unique) in self.indexes() {
            let Some(name) = name else { continue };
            let list: Vec<String> = columns.iter().map(|c| ident(c)).collect();
            let _ = writeln!(
                out,
                "CREATE {}INDEX {} ON {} ({});",
                if unique { "UNIQUE " } else { "" },
                ident(&name),
                ident(&self.name),
                list.join(", ")
            );
        }
        out
    }
}

/// A column of a table.
struct Col {
    name: String,
    kind: ColumnType,
    nullable: bool,
    primary_key: bool,
    auto_increment: bool,
    unique: bool,
    default: Option<String>,
}

/// A default as SQL: an expression stays (`now()`), a number or a boolean
/// too, a text is quoted.
fn default_sql(d: &str, kind: ColumnType) -> String {
    let expression = d.contains('(') || d.eq_ignore_ascii_case("null") || d.starts_with('\'');
    let number = d.parse::<f64>().is_ok();
    let boolean = matches!(d.to_ascii_lowercase().as_str(), "true" | "false");
    if expression || (number && kind != ColumnType::Text) || (boolean && kind == ColumnType::Bool) {
        d.to_owned()
    } else {
        format!("'{}'", d.replace('\'', "''"))
    }
}

// ---------------------------------------------------------------------------
// What a page of rows shows
// ---------------------------------------------------------------------------

/// The filter, order and page of the rows shown (the query string).
#[derive(Clone, Debug, Default, PartialEq)]
struct Rows {
    filter: String,
    order: Option<String>,
    desc: bool,
    size: u64,
    page: u64,
}

impl Rows {
    fn of(query: &Query, table: &Table) -> Rows {
        let order = query.get("order").filter(|o| table.schema.columns.iter().any(|c| c.name == o.as_str())).cloned();
        let size =
            query.get("size").and_then(|s| s.parse().ok()).filter(|s| PAGE_SIZES.contains(s)).unwrap_or(PAGE_SIZE);
        Rows {
            filter: query.get("where").map(|w| w.trim().to_owned()).unwrap_or_default(),
            order,
            desc: query.get("dir").is_some_and(|d| d == "desc"),
            size,
            page: query.get("page").and_then(|p| p.parse().ok()).unwrap_or(0),
        }
    }

    /// The query string of these rows, for `view`.
    fn query(&self, view: &str) -> String {
        let mut parts = vec![format!("view={view}")];
        if !self.filter.is_empty() {
            parts.push(format!("where={}", url_encode(&self.filter)));
        }
        if let Some(o) = &self.order {
            parts.push(format!("order={}", url_encode(o)));
        }
        if self.desc {
            parts.push("dir=desc".into());
        }
        if self.size != PAGE_SIZE {
            parts.push(format!("size={}", self.size));
        }
        if self.page > 0 {
            parts.push(format!("page={}", self.page));
        }
        parts.join("&")
    }

    fn at(&self, page: u64) -> Rows {
        Rows { page, ..self.clone() }
    }

    fn sorted(&self, column: &str) -> Rows {
        let desc = self.order.as_deref() == Some(column) && !self.desc;
        Rows { order: Some(column.to_owned()), desc, page: 0, ..self.clone() }
    }

    fn where_sql(&self) -> String {
        if self.filter.is_empty() { String::new() } else { format!(" WHERE ({})", self.filter) }
    }

    /// `SELECT * ... ORDER BY ... LIMIT`: the page, or `limit` rows from the first.
    fn select(&self, table: &Table, limit: Option<u64>) -> String {
        let order = self.order.clone().or_else(|| table.pk().map(|c| c.name.to_owned())).unwrap_or_default();
        let (limit, offset) = match limit {
            Some(n) => (n, 0),
            None => (self.size, self.page.saturating_mul(self.size)),
        };
        let mut sql = format!("SELECT * FROM {}{}", ident(&table.name), self.where_sql());
        if !order.is_empty() {
            let _ = write!(sql, " ORDER BY {} {}", ident(&order), if self.desc { "DESC" } else { "ASC" });
        }
        let _ = write!(sql, " LIMIT {limit} OFFSET {offset}");
        sql
    }

    fn count(&self, table: &Table) -> String {
        format!("SELECT count(*) FROM {}{}", ident(&table.name), self.where_sql())
    }
}

// ---------------------------------------------------------------------------
// The frame of every page
// ---------------------------------------------------------------------------

/// `/admin/apps/<app>/tables/<table>`.
fn table_base(app: &App, table: &str) -> String {
    format!("{}/tables/{}", app_base(&app.name), url_encode(table))
}

fn page(state: &State, cx: &Cx, app: &App, title: &str, status: u16, body: &str) -> Response<HttpBody> {
    html(status, app_page(state, cx, app, "/tables", title, &format!(r#"<div class="studio">{body}</div>"#)))
}

/// The studio's bar (the base, its diagram, SQL; a new table, a dump), then
/// the tables on the side and `main`.
fn shell(cx: &Cx, app: &App, base: &Base, current: Option<&str>, here: &str, main: &str) -> String {
    let root = app_base(&app.name);
    let mark = |v: &str| if v == here { r#" aria-current="page""# } else { "" };
    let mut out = format!(
        r#"<div class="topbar"><nav class="seg2" aria-label="{}"><a href="{root}/tables"{}>{} {}</a><a href="{root}/tables?view=diagram"{}>{} {}</a><a href="{root}/query">{} SQL</a></nav><span class="sp"></span><a class="btn" href="{root}/tables/new">{} {}</a><a class="btn ghost" href="{root}/tables?view=dump">{} {}</a></div>"#,
        cx.t("Studio"),
        mark("base"),
        icon("database"),
        cx.t("Tables"),
        mark("diagram"),
        icon("diagram"),
        cx.t("Diagram"),
        icon("code"),
        icon("plus"),
        cx.t("New table"),
        icon("download"),
        cx.t("Export the base"),
    );
    let most = base.tables.iter().map(|t| t.rows).max().unwrap_or(1).max(1) as f64;
    let mut side = String::new();
    let mut phone = String::new();
    let names: Vec<&str> = base.tables.iter().map(|t| t.name.as_str()).collect();
    let groups = families(&names);
    // Grouped when there are families; a short list stays one list.
    let grouped = groups.iter().any(|(f, _)| f.is_some());
    for (family, list) in &groups {
        let open = !grouped || current.is_some_and(|c| list.contains(&c)) || current.is_none() && groups.len() <= 6;
        if grouped {
            let label = family.as_deref().map_or_else(|| cx.t("Other tables").to_owned(), str::to_owned);
            let _ = write!(
                side,
                r#"<li class="fam"><details{}><summary><span class="fn">{}</span><span class="ct">{}</span></summary><ul>"#,
                if open { " open" } else { "" },
                esc(&label),
                list.len()
            );
            let _ =
                write!(phone, r#"<li class="fam-h">{} <span class="muted">{}</span></li>"#, esc(&label), list.len());
        }
        for name in list {
            let Some(t) = base.get(name) else { continue };
            side_row(&mut side, &mut phone, app, t, current, most);
        }
        if grouped {
            side.push_str("</ul></details></li>");
        }
    }
    let _ = write!(
        out,
        r#"<details class="side-phone"><summary>{} {} ({})</summary><ul>{phone}</ul></details><div class="shell"><aside class="side"><h3>{} · {}</h3><form method="get" action="{root}/tables"><input type="search" name="q" placeholder="{}" aria-label="{}"></form><ul>{side}</ul></aside><div class="main">{main}</div></div>"#,
        icon("table"),
        cx.t("Tables"),
        base.tables.len(),
        cx.t("Tables"),
        base.tables.len(),
        cx.t("Search a table"),
        cx.t("Search a table"),
    );
    out
}

/// A table in the side list, and in the phone's.
fn side_row(side: &mut String, phone: &mut String, app: &App, t: &TableInfo, current: Option<&str>, most: f64) {
    {
        let link = table_base(app, &t.name);
        let cur = if current == Some(t.name.as_str()) { r#" aria-current="page""# } else { "" };
        let _ = write!(
            side,
            r#"<li><a href="{link}"{cur}>{}<span class="nm" title="{1}">{1}</span><span class="ct">{2}</span><span class="gauge"><span style="width:{3:.1}%"></span></span></a></li>"#,
            icon("table"),
            esc(&t.name),
            t.rows,
            (t.rows as f64 / most * 100.0).max(if t.rows > 0 { 2.0 } else { 0.0 }),
        );
        let _ = write!(
            phone,
            r#"<li><a href="{link}"{cur}><code>{}</code><span class="muted">{}</span></a></li>"#,
            esc(&t.name),
            t.rows
        );
    }
}

/// A GET under `/tables` (`rest`: what follows it).
pub(super) fn get(state: &State, cx: &Cx, app: &App, rest: &str, query: &Query) -> Response<HttpBody> {
    let parts: Vec<String> = rest.split('/').filter(|p| !p.is_empty()).map(url_decode).collect();
    let done = done_note(cx, query);
    let base = match Base::load(app) {
        Ok(b) => b,
        Err(e) => return page(state, cx, app, cx.t("Error"), 500, &note(false, &e)),
    };
    let view = query.get("view").map_or("", String::as_str);
    match parts.as_slice() {
        [] if view == "dump" => dump(state, app, &base),
        [] if view == "diagram" => {
            let body = shell(cx, app, &base, None, "diagram", &format!("{done}{}", diagram_body(cx, app, &base)));
            page(state, cx, app, cx.t("Diagram"), 200, &body)
        }
        [] => {
            let body = shell(cx, app, &base, None, "base", &format!("{done}{}", overview_body(cx, app, &base, query)));
            page(state, cx, app, cx.t("Tables"), 200, &body)
        }
        [new] if new == "new" => {
            let body = shell(cx, app, &base, None, "", &new_table_form(cx, app, &Query::new(), None));
            page(state, cx, app, cx.t("New table"), 200, &body)
        }
        [table, rest @ ..] => {
            let t = match Table::load(state, app, &base, table) {
                Ok(t) => t,
                Err(e) => {
                    return page(
                        state,
                        cx,
                        app,
                        cx.t("Error"),
                        404,
                        &shell(cx, app, &base, None, "", &note(false, &e)),
                    );
                }
            };
            let (view, body) = match rest {
                [] => {
                    let view = if view.is_empty() { "data" } else { view };
                    let body = match view {
                        "structure" => structure_body(cx, app, &t, &Query::new(), None),
                        "relations" => relations_body(cx, app, &base, &t),
                        "profile" => profile_body(state, cx, app, &t, query),
                        "ddl" => ddl_body(cx, &t, &base),
                        "import" => import_form(cx, app, &t, None),
                        _ => data_body(state, cx, app, &base, &t, query),
                    };
                    (view, body)
                }
                [row] if row == "row" => ("row", row_page(state, cx, app, &base, &t, query, None)),
                [file] if file == "export" => return export(state, app, &t, query),
                _ => return page(state, cx, app, cx.t("Not found"), 404, &note(false, cx.t("Not found"))),
            };
            let main = format!("{}{done}{body}", table_head(cx, app, &base, &t, view, query));
            page(state, cx, app, &t.name, 200, &shell(cx, app, &base, Some(&t.name), "", &main))
        }
    }
}

/// What the page says after a form sent it back (`?ok=`).
fn done_note(cx: &Cx, query: &Query) -> String {
    let n = query.get("n").map_or("0", String::as_str);
    let text = match query.get("ok").map(String::as_str) {
        Some("saved") => cx.t("Row saved.").to_owned(),
        Some("inserted") => cx.t("Row added.").to_owned(),
        Some("deleted") => cx.tf("{} row(s) deleted.", &[&n]),
        Some("column") => cx.t("Column added.").to_owned(),
        Some("index") => cx.t("Index created.").to_owned(),
        Some("unindexed") => cx.t("Index dropped.").to_owned(),
        Some("emptied") => cx.tf("{} row(s) deleted.", &[&n]),
        Some("imported") => cx.tf("{} row(s) imported.", &[&n]),
        Some("created") => cx.t("Table created.").to_owned(),
        Some("dropped") => cx.tf("Table {} dropped.", &[&query.get("table").map_or("", String::as_str)]),
        _ => return String::new(),
    };
    note(true, &text)
}

fn overview_body(cx: &Cx, app: &App, base: &Base, query: &Query) -> String {
    let l = cx.l;
    let search = query.get("q").map(|q| q.trim().to_lowercase()).unwrap_or_default();
    let root = app_base(&app.name);
    let rows: i64 = base.tables.iter().map(|t| t.rows).sum();
    let size: i64 = base.tables.iter().map(|t| t.bytes).sum();
    let mut out = format!(
        r#"<div class="hero"><h2>{} {}</h2><div class="stats"><span class="stat"><b>{}</b> {}</span><span class="stat"><b>{}</b> {}</span><span class="stat"><b>{}</b> {}</span><span class="stat"><b>{}</b> {}</span></div></div>"#,
        icon("database"),
        esc(&app.name),
        base.tables.len(),
        cx.t("Tables"),
        rows,
        cx.t("Rows"),
        esc(&bytes(l, size.max(0) as u64)),
        cx.t("Size"),
        base.rels.len(),
        cx.t("Relations"),
    );
    let _ = write!(
        out,
        r#"<form method="get" action="{root}/tables" class="row"><input type="search" name="q" value="{}" placeholder="{}" aria-label="{}"><button>{} {}</button></form>"#,
        esc(&search),
        cx.t("Search a table"),
        cx.t("Search a table"),
        icon("search"),
        cx.t("Search"),
    );
    if base.tables.is_empty() {
        let _ = write!(
            out,
            r#"<p class="muted">{}</p>"#,
            cx.t("No table yet: make one, or send CREATE TABLE in the SQL editor.")
        );
        return out;
    }
    let shown: Vec<&TableInfo> =
        base.tables.iter().filter(|t| search.is_empty() || t.name.to_lowercase().contains(&search)).collect();
    if shown.is_empty() {
        let _ = write!(out, r#"<p class="muted">{}</p>"#, cx.t("No table matches."));
        return out;
    }
    let biggest = base.tables.iter().map(|t| t.bytes).max().unwrap_or(1).max(1) as f64;
    let names: Vec<&str> = shown.iter().map(|t| t.name.as_str()).collect();
    let groups = families(&names);
    let grouped = groups.iter().any(|(f, _)| f.is_some());
    if grouped {
        // The families at a glance: a link to each, its tables and rows.
        out.push_str(r#"<nav class="famnav" aria-label="families">"#);
        for (family, list) in &groups {
            let rows: i64 = list.iter().filter_map(|n| base.get(n)).map(|t| t.rows).sum();
            let _ = write!(
                out,
                r##"<a href="#{}"><b>{}</b> <span>{} · {}</span></a>"##,
                family_id(family.as_deref()),
                esc(family.as_deref().unwrap_or(cx.t("Other tables"))),
                list.len(),
                esc(&cx.tf("{} row(s)", &[&rows])),
            );
        }
        out.push_str("</nav>");
    }
    for (family, list) in &groups {
        if grouped {
            let rows: i64 = list.iter().filter_map(|n| base.get(n)).map(|t| t.rows).sum();
            let _ = write!(
                out,
                r#"<h3 class="famh" id="{}">{} {} <span class="stat"><b>{}</b> {}</span><span class="stat"><b>{rows}</b> {}</span></h3>"#,
                family_id(family.as_deref()),
                icon(if family.is_some() { "columns" } else { "table" }),
                esc(family.as_deref().unwrap_or(cx.t("Other tables"))),
                list.len(),
                cx.t("Tables"),
                cx.t("Rows"),
            );
        }
        out.push_str(&cards(cx, app, base, list, biggest));
    }
    out
}

/// The cards of `names`.
fn cards(cx: &Cx, app: &App, base: &Base, names: &[&str], biggest: f64) -> String {
    let l = cx.l;
    let mut out = String::from(r#"<div class="tcards" style="margin-top:.75rem">"#);
    for t in names.iter().filter_map(|n| base.get(n)) {
        let links = base.rels.iter().filter(|r| r.from == t.name || r.to == t.name).count();
        let _ = write!(
            out,
            r#"<a class="tcard" href="{}"><span class="t">{} {}</span><span class="m"><span>{}</span><span>{}</span><span>{}</span>{}</span><span class="meter"><span style="width:{:.1}%"></span></span></a>"#,
            table_base(app, &t.name),
            icon("table"),
            esc(&t.name),
            esc(&cx.tf("{} row(s)", &[&t.rows])),
            esc(&bytes(l, t.bytes.max(0) as u64)),
            esc(&cx.tf("{} column(s)", &[&t.columns.len()])),
            if links > 0 { format!("<span>{} {links}</span>", icon("link")) } else { String::new() },
            (t.bytes as f64 / biggest * 100.0).max(1.0),
        );
    }
    out.push_str("</div>");
    out
}

fn nodes_of(app: &App, base: &Base) -> Vec<viz::Node> {
    base.tables
        .iter()
        .map(|t| {
            let pk = primary_key(t);
            let kinds: HashMap<String, String> = schema_columns(t)
                .iter()
                .filter_map(|c| {
                    Some((
                        c.get("name")?.as_str()?.to_owned(),
                        c.get("kind").and_then(Json::as_str).unwrap_or("text").to_owned(),
                    ))
                })
                .collect();
            viz::Node {
                name: t.name.clone(),
                rows: t.rows,
                columns: t
                    .columns
                    .iter()
                    .map(|c| {
                        let fk = base.rels.iter().any(|r| r.from == t.name && r.from_col == *c);
                        (c.clone(), kinds.get(c).cloned().unwrap_or_else(|| "text".into()), Some(c) == pk.as_ref(), fk)
                    })
                    .collect(),
                href: table_base(app, &t.name),
            }
        })
        .collect()
}

fn edges_of(base: &Base) -> Vec<viz::Edge> {
    base.rels
        .iter()
        .map(|r| viz::Edge {
            from: r.from.clone(),
            from_col: r.from_col.clone(),
            to: r.to.clone(),
            to_col: r.to_col.clone(),
            guessed: r.guessed,
        })
        .collect()
}

fn legend(cx: &Cx) -> String {
    format!(
        r##"<p class="legend"><span><i></i> {}</span><span><i class="guess"></i> {}</span><span><svg width="10" height="10"><circle cx="5" cy="5" r="4" fill="#d97706"/></svg> {}</span></p>"##,
        cx.t("declared (REFERENCES)"),
        cx.t("guessed from the column's name"),
        cx.t("primary key"),
    )
}

fn diagram_body(cx: &Cx, app: &App, base: &Base) -> String {
    if base.tables.is_empty() {
        return format!(
            r#"<p class="muted">{}</p>"#,
            cx.t("No table yet: make one, or send CREATE TABLE in the SQL editor.")
        );
    }
    format!(
        r#"<div class="hero"><h2>{} {}</h2><div class="stats"><span class="stat"><b>{}</b> {}</span><span class="stat"><b>{}</b> {}</span></div></div>{}<div class="diagram">{}</div><p class="muted">{}</p>"#,
        icon("diagram"),
        cx.t("Diagram"),
        base.tables.len(),
        cx.t("Tables"),
        base.rels.len(),
        cx.t("Relations"),
        legend(cx),
        viz::diagram(&nodes_of(app, base), &edges_of(base), None),
        cx.t("A table opens with a tap. Pinch or scroll to move around."),
    )
}

/// The name of the table, what it holds, its actions and its views.
fn table_head(cx: &Cx, app: &App, base: &Base, t: &Table, view: &str, query: &Query) -> String {
    let link = table_base(app, &t.name);
    let rows = Rows::of(query, t);
    let pk = t.pk().map(|c| c.name).unwrap_or("—");
    let export = rows.at(0).query("data");
    let mut out = format!(
        r#"<p class="crumbs"><a href="{}/tables">{}</a> / <span>{}</span></p><div class="hero"><h2>{} {}</h2><div class="stats"><span class="stat"><b>{}</b> {}</span><span class="stat"><b>{}</b></span><span class="stat"><b>{}</b> {}</span><span class="stat">{} <b>{}</b></span></div></div>"#,
        app_base(&app.name),
        cx.t("Tables"),
        esc(&t.name),
        icon("table"),
        esc(&t.name),
        t.rows,
        cx.t("Rows"),
        esc(&bytes(cx.l, t.bytes.max(0) as u64)),
        t.info.columns.len(),
        cx.t("Columns"),
        icon("key"),
        esc(pk),
    );
    // Actions: a row, the exports, SQL to start from, an import.
    let _ = write!(
        out,
        r#"<div class="actions"><a class="btn" href="{link}/row">{} {}</a><details class="menu"><summary class="btn ghost">{} {}</summary><div class="pop"><a href="{link}/export?{export}&amp;format=csv">CSV <small>{}</small></a><a href="{link}/export?{export}&amp;format=json">JSON <small>{}</small></a><a href="{link}/export?{export}&amp;format=sql">SQL <small>INSERT</small></a></div></details><details class="menu"><summary class="btn ghost">{} SQL</summary><div class="pop">{}</div></details><a class="btn ghost" href="{link}?view=import">{} {}</a></div>"#,
        icon("plus"),
        cx.t("Add a row"),
        icon("download"),
        cx.t("Export"),
        cx.t("the rows the filter keeps"),
        cx.t("the rows the filter keeps"),
        icon("code"),
        templates(app, base, t),
        icon("upload"),
        cx.t("Import CSV"),
    );
    out.push_str(r#"<nav class="seg2" style="margin-bottom:.75rem">"#);
    for (v, label, ic) in [
        ("data", "Rows", "rows"),
        ("structure", "Structure", "columns"),
        ("relations", "Relations", "link"),
        ("profile", "Profile", "chart"),
        ("ddl", "DDL", "code"),
    ] {
        let current = if v == view || (v == "data" && view == "row") { r#" aria-current="page""# } else { "" };
        let _ = write!(out, r#"<a href="{link}?{}"{current}>{} {}</a>"#, rows.at(0).query(v), icon(ic), cx.t(label));
    }
    out.push_str("</nav>");
    out
}

/// SQL to start from, opened in the query tab.
fn templates(app: &App, base: &Base, t: &Table) -> String {
    let q = ident(&t.name);
    let cols = t.columns();
    let pk = t.pk().map(|c| c.name).unwrap_or("id");
    let group = cols.iter().find(|c| matches!(c.kind, ColumnType::Text | ColumnType::Bool) && !c.primary_key);
    let mut list: Vec<(String, String)> = vec![
        ("SELECT".into(), format!("SELECT * FROM {q} ORDER BY {} DESC LIMIT 100", ident(pk))),
        ("COUNT".into(), format!("SELECT count(*) FROM {q}")),
    ];
    if let Some(g) = group {
        let c = ident(&g.name);
        list.push(("GROUP BY".into(), format!("SELECT {c}, count(*) AS n FROM {q} GROUP BY {c} ORDER BY n DESC")));
    }
    if let Some(d) = cols.iter().find(|c| is_time(c.kind)) {
        let c = ident(&d.name);
        list.push((
            format!("{} / mois", d.name),
            format!(
                "SELECT substr(CAST({c} AS TEXT), 1, 7) AS m, count(*) AS n FROM {q} GROUP BY substr(CAST({c} AS TEXT), 1, 7) ORDER BY m"
            ),
        ));
    }
    for r in base.rels.iter().filter(|r| r.from == t.name) {
        list.push((
            format!("JOIN {}", r.to),
            format!(
                "SELECT a.*, b.* FROM {q} a JOIN {} b ON b.{} = a.{} LIMIT 100",
                ident(&r.to),
                ident(&r.to_col),
                ident(&r.from_col)
            ),
        ));
    }
    for r in base.rels.iter().filter(|r| r.to == t.name && r.from != t.name) {
        list.push((
            format!("{} / {}", r.from, t.name),
            format!(
                "SELECT a.{0}, count(b.{1}) AS n FROM {q} a LEFT JOIN {2} b ON b.{1} = a.{0} GROUP BY a.{0} ORDER BY n DESC LIMIT 50",
                ident(&r.to_col),
                ident(&r.from_col),
                ident(&r.from)
            ),
        ));
    }
    let insertable: Vec<&Col> = cols.iter().filter(|c| !c.auto_increment).collect();
    let sample = |c: &Col| match c.kind {
        k if is_number(k) => "0".to_owned(),
        ColumnType::Bool => "false".to_owned(),
        ColumnType::Text => "''".to_owned(),
        _ => "NULL".to_owned(),
    };
    list.push((
        "INSERT".into(),
        format!(
            "INSERT INTO {q} ({}) VALUES ({}) RETURNING *",
            insertable.iter().map(|c| ident(&c.name)).collect::<Vec<_>>().join(", "),
            insertable.iter().map(|c| sample(c)).collect::<Vec<_>>().join(", ")
        ),
    ));
    if let Some(c) = cols.iter().find(|c| !c.primary_key) {
        list.push((
            "UPDATE".into(),
            format!("UPDATE {q} SET {} = {} WHERE {} = 1", ident(&c.name), sample(c), ident(pk)),
        ));
    }
    list.push(("DELETE".into(), format!("DELETE FROM {q} WHERE {} = 1", ident(pk))));
    list.iter()
        .map(|(label, sql)| {
            format!(
                r#"<a href="{}/query?sql={}"><b>{}</b> <small>{}</small></a>"#,
                app_base(&app.name),
                url_encode(sql),
                esc(label),
                esc(&short(sql, 60))
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Views of a table
// ---------------------------------------------------------------------------

fn data_body(state: &State, cx: &Cx, app: &App, base: &Base, t: &Table, query: &Query) -> String {
    let rows = Rows::of(query, t);
    let link = table_base(app, &t.name);
    let cols = t.columns();
    let pk = t.pk().map(|c| c.name.to_owned()).unwrap_or_default();
    let mut out = String::new();
    // The toolbar: filter, order, size.
    let example = cols
        .iter()
        .find(|c| is_number(c.kind))
        .map(|c| format!("{} > 10", ident(&c.name)))
        .into_iter()
        .chain(cols.iter().find(|c| c.kind == ColumnType::Text).map(|c| format!("{} ILIKE '%a%'", ident(&c.name))))
        .collect::<Vec<_>>()
        .join(" AND ");
    let _ = write!(
        out,
        r#"<form method="get" action="{link}" class="panel filters"><input type="hidden" name="view" value="data">
<label class="grow"><span>{} WHERE</span><input name="where" value="{}" placeholder="{}" spellcheck="false" autocapitalize="off"></label>
<label><span>{}</span><select name="order">"#,
        icon("filter"),
        esc(&rows.filter),
        esc(&example),
        cx.t("Sort by"),
    );
    for c in &cols {
        let selected = if rows.order.as_deref().unwrap_or(&pk) == c.name { " selected" } else { "" };
        let _ = write!(out, r#"<option value="{0}"{selected}>{0}</option>"#, esc(&c.name));
    }
    let _ = write!(
        out,
        r#"</select></label><label><span>{}</span><select name="dir"><option value="asc"{}>↑ {}</option><option value="desc"{}>↓ {}</option></select></label><label><span>{}</span><select name="size">"#,
        cx.t("Order"),
        if rows.desc { "" } else { " selected" },
        cx.t("ascending"),
        if rows.desc { " selected" } else { "" },
        cx.t("descending"),
        cx.t("Rows per page"),
    );
    for s in PAGE_SIZES {
        let _ = write!(out, r#"<option{}>{s}</option>"#, if s == rows.size { " selected" } else { "" });
    }
    let _ = write!(
        out,
        r#"</select></label><button>{}</button>{}</form>"#,
        cx.t("Apply"),
        if rows.filter.is_empty() && rows.order.is_none() {
            String::new()
        } else {
            format!(r#"<a class="btn ghost" href="{link}">{}</a>"#, cx.t("Reset"))
        }
    );
    let total = match read(state, app, &rows.count(t), Vec::new()) {
        Ok(r) => count_of(&r),
        Err(e) => {
            out.push_str(&note(false, &cx.tf("The filter was refused: {}", &[&e])));
            return out;
        }
    };
    let result = match read(state, app, &rows.select(t, None), Vec::new()) {
        Ok(r) => r,
        Err(e) => {
            out.push_str(&note(false, &cx.tf("The filter was refused: {}", &[&e])));
            return out;
        }
    };
    let pages = total.div_ceil(rows.size).max(1);
    let sql_link = format!("{}/query?sql={}", app_base(&app.name), url_encode(&rows.select(t, None)));
    let _ = write!(
        out,
        r#"<div class="actions"><a class="btn ghost small" href="{sql_link}">{} {}</a></div>"#,
        icon("code"),
        cx.t("Open in the SQL editor"),
    );
    out.push_str(&pager(cx, &link, &rows, total, pages));
    if result.rows.is_empty() {
        let _ = write!(
            out,
            r#"<p class="muted">{}</p>"#,
            if total == 0 && rows.filter.is_empty() { cx.t("This table is empty.") } else { cx.t("No row matches.") }
        );
        return out;
    }
    // Where a column's values lead: the row they point to.
    let leads: HashMap<&str, (&Rel, bool)> = base
        .rels
        .iter()
        .filter(|r| r.from == t.name)
        .map(|r| {
            let to_pk = base.get(&r.to).and_then(primary_key).is_some_and(|p| p == r.to_col);
            (r.from_col.as_str(), (r, to_pk))
        })
        .collect();
    let pk_at = result.columns.iter().position(|c| *c == pk);
    let _ = write!(
        out,
        r#"<form method="post" action="{link}/rows/delete">{}<input type="hidden" name="back" value="{}"><div class="gridwrap"><table class="grid-table"><thead><tr><th class="pick"><span class="sr">{}</span></th>"#,
        cx.field(),
        esc(&rows.query("data")),
        cx.t("Choose"),
    );
    for c in &result.columns {
        let sorted = rows.sorted(c);
        let arrow = match (rows.order.as_deref().unwrap_or(&pk) == c, rows.desc) {
            (true, false) => r#" <span class="arrow">↑</span>"#,
            (true, true) => r#" <span class="arrow">↓</span>"#,
            _ => "",
        };
        let key = if *c == pk {
            icon("key")
        } else if leads.contains_key(c.as_str()) {
            icon("link")
        } else {
            String::new()
        };
        let _ = write!(
            out,
            r#"<th><a href="{link}?{}"><span>{key} {}{arrow}</span>{}</a></th>"#,
            sorted.query("data"),
            esc(c),
            type_badge(sql_type(t.kind(c)))
        );
    }
    out.push_str("</tr></thead><tbody>");
    for (i, row) in result.rows.iter().enumerate() {
        let key = pk_at.and_then(|p| row.get(p)).and_then(text_of);
        out.push_str("<tr>");
        match &key {
            Some(k) => {
                let _ = write!(
                    out,
                    r#"<td class="pick"><input type="checkbox" name="k{i}" value="{}" aria-label="{}"></td>"#,
                    esc(k),
                    esc(&cx.tf("Choose row {}", &[k]))
                );
            }
            None => out.push_str(r#"<td class="pick"></td>"#),
        }
        for (j, v) in row.iter().enumerate() {
            let column = result.columns.get(j).map_or("", String::as_str);
            let kind = t.kind(column);
            let (class, shown, title) = match v {
                Value::Null => ("", r#"<span class="null">NULL</span>"#.to_owned(), String::new()),
                Value::Bool(true) => ("", r#"<span class="yes">✓ true</span>"#.to_owned(), String::new()),
                Value::Bool(false) => ("", r#"<span class="no">✗ false</span>"#.to_owned(), String::new()),
                Value::Bytes(b) => ("mono", esc(&cx.tf("{} bytes", &[&b.len()])), String::new()),
                other => {
                    let text = text_of(other).unwrap_or_default();
                    let class = if is_number(kind) {
                        "n"
                    } else if kind == ColumnType::Json || kind == ColumnType::Uuid {
                        "mono"
                    } else {
                        ""
                    };
                    let title = if text.chars().count() > CELL_CHARS { text.clone() } else { String::new() };
                    (class, esc(&short(&text, CELL_CHARS)), title)
                }
            };
            let title = if title.is_empty() { String::new() } else { format!(r#" title="{}""#, esc(&title)) };
            let cls = if class.is_empty() { String::new() } else { format!(r#" class="{class}""#) };
            if let (Some(k), true) = (&key, Some(j) == pk_at) {
                let _ = write!(
                    out,
                    r#"<td{cls}><a href="{link}/row?key={}" class="key">{shown} {}</a></td>"#,
                    url_encode(k),
                    icon("edit")
                );
            } else if let (Some((r, to_pk)), Some(value)) = (leads.get(column), text_of(v)) {
                let target = if *to_pk {
                    format!("{}/row?key={}", table_base(app, &r.to), url_encode(&value))
                } else {
                    format!(
                        "{}?where={}",
                        table_base(app, &r.to),
                        url_encode(&format!("{} = {}", ident(&r.to_col), literal_text(&value, kind)))
                    )
                };
                let _ = write!(
                    out,
                    r#"<td{cls}{title}><a class="fk" href="{target}" title="{}">{shown} {}</a></td>"#,
                    esc(&format!("→ {}.{}", r.to, r.to_col)),
                    icon("arrow")
                );
            } else {
                let _ = write!(out, "<td{cls}{title}>{shown}</td>");
            }
        }
        out.push_str("</tr>");
    }
    let _ = write!(
        out,
        r#"</tbody></table></div><p class="danger-zone"><label class="check"><input type="checkbox" name="confirm" value="yes" required> {}</label><button class="danger">{} {}</button></p></form>"#,
        cx.t("I am sure"),
        icon("trash"),
        cx.t("Delete the rows chosen"),
    );
    out.push_str(&pager(cx, &link, &rows, total, pages));
    out
}

fn pager(cx: &Cx, base: &str, rows: &Rows, total: u64, pages: u64) -> String {
    let at = rows.page.min(pages - 1);
    let link = |page: u64, label: &str, enabled: bool, edge: bool| {
        let class = if edge { "edge btn ghost" } else { "btn ghost" };
        if enabled {
            format!(r#"<a class="{class}" href="{base}?{}">{label}</a>"#, rows.at(page).query("data"))
        } else {
            format!(r#"<span class="{class} off">{label}</span>"#)
        }
    };
    let first_row = if total == 0 { 0 } else { at * rows.size + 1 };
    let last_row = ((at + 1) * rows.size).min(total);
    format!(
        r#"<p class="pager">{}{}<span class="at">{}<br><small class="muted">{}</small></span>{}{}</p>"#,
        link(0, "«", at > 0, true),
        link(at.saturating_sub(1), &format!("‹ {}", cx.t("Previous")), at > 0, false),
        esc(&cx.tf("Page {} of {}", &[&(at + 1), &pages])),
        esc(&cx.tf("rows {}–{} of {}", &[&first_row, &last_row, &total])),
        link(at + 1, &format!("{} ›", cx.t("Next")), at + 1 < pages, false),
        link(pages - 1, "»", at + 1 < pages, true),
    )
}

/// One row: its form (changed, duplicated, deleted), or a new one; the rows
/// pointing to it.
fn row_page(
    state: &State,
    cx: &Cx,
    app: &App,
    base: &Base,
    t: &Table,
    query: &Query,
    error: Option<(&str, &Query)>,
) -> String {
    let link = table_base(app, &t.name);
    let cols = t.columns();
    let Some(pk) = t.pk() else { return note(false, cx.t("This table has no primary key.")) };
    let key = query.get("key").filter(|k| !k.is_empty()).cloned();
    let copy = query.get("copy").filter(|k| !k.is_empty()).cloned();
    let mut out = String::new();
    if let Some((e, _)) = error {
        out.push_str(&note(false, e));
    }
    // The values shown: what was typed (after a refusal), else the row read.
    let mut values: HashMap<String, Option<String>> = HashMap::new();
    if let Some((_, typed)) = error {
        for (i, c) in cols.iter().enumerate() {
            let null = typed.get(&format!("n{i}")).is_some_and(|v| v == "on");
            values.insert(
                c.name.clone(),
                if null { None } else { Some(typed.get(&format!("c{i}")).cloned().unwrap_or_default()) },
            );
        }
    } else if let Some(k) = key.as_ref().or(copy.as_ref()) {
        let sql = format!("SELECT * FROM {} WHERE {} = {}", ident(&t.name), ident(pk.name), typed(pk.kind));
        match read(state, app, &sql, vec![Value::Text(k.clone())]) {
            Ok(r) if !r.rows.is_empty() => {
                for (c, v) in r.columns.iter().zip(&r.rows[0]) {
                    values.insert(c.clone(), text_of(v));
                }
            }
            Ok(_) => return format!("{out}{}", note(false, &cx.tf("There is no row {} = {}.", &[&pk.name, k]))),
            Err(e) => return format!("{out}{}", note(false, &e)),
        }
    }
    let editing = key.is_some();
    let title = match (&key, &copy) {
        (Some(k), _) => cx.tf("Row {} = {}", &[&pk.name, k]),
        (None, Some(_)) => cx.t("New row (a copy)").to_owned(),
        _ => cx.t("New row").to_owned(),
    };
    let _ = write!(
        out,
        r#"<div class="panel"><h3>{} {}</h3><form method="post" action="{link}/row">{}<input type="hidden" name="key" value="{}"><div class="rowgrid">"#,
        icon(if editing { "edit" } else { "plus" }),
        esc(&title),
        cx.field(),
        esc(key.as_deref().unwrap_or_default()),
    );
    for (i, c) in cols.iter().enumerate() {
        let value = values.get(&c.name).cloned();
        let shown = value.clone().flatten();
        let is_null = matches!(value, Some(None));
        let mut flags = Vec::new();
        if c.primary_key {
            flags.push(cx.t("primary key").to_owned());
        }
        if c.auto_increment {
            flags.push(cx.t("automatic").to_owned());
        }
        if !c.nullable && !c.primary_key {
            flags.push(cx.t("required").to_owned());
        }
        if c.unique && !c.primary_key {
            flags.push(cx.t("unique").to_owned());
        }
        if let Some(d) = &c.default {
            flags.push(cx.tf("default {}", &[d]));
        }
        let wide = c.kind == ColumnType::Json || shown.as_ref().is_some_and(|s| s.len() > 60 || s.contains('\n'));
        let _ = write!(
            out,
            r#"<div class="field{}"><label class="f" for="c{i}">{}{} {} <small class="flags">{}</small></label>"#,
            if wide { " wide" } else { "" },
            if c.primary_key { icon("key") } else { String::new() },
            esc(&c.name),
            type_badge(sql_type(c.kind)),
            esc(&flags.join(" · "))
        );
        let text = esc(shown.as_deref().unwrap_or_default());
        let locked = c.primary_key && editing;
        let hint = match c.kind {
            ColumnType::TimestampTz | ColumnType::Timestamp => "2026-11-30 21:30:00",
            ColumnType::Date => "2026-11-30",
            ColumnType::Time => "21:30:00",
            ColumnType::Uuid => "00000000-0000-0000-0000-000000000000",
            ColumnType::Json => "{\"key\": \"value\"}",
            _ if c.auto_increment && !editing => cx.t("automatic"),
            _ => "",
        };
        if c.kind == ColumnType::Bytes {
            let _ = write!(out, r#"<p class="muted">{}</p>"#, cx.t("Binary data: change it with SQL."));
        } else if c.kind == ColumnType::Bool {
            let v = shown.as_deref().unwrap_or_default();
            let _ = write!(
                out,
                r#"<select id="c{i}" name="c{i}"><option value=""></option><option value="true"{}>true</option><option value="false"{}>false</option></select>"#,
                if v == "true" { " selected" } else { "" },
                if v == "false" { " selected" } else { "" },
            );
        } else if wide {
            let _ = write!(
                out,
                r#"<textarea id="c{i}" name="c{i}" spellcheck="false" placeholder="{}">{text}</textarea>"#,
                esc(hint)
            );
        } else {
            let mode = if c.kind.is_integer() {
                r#" inputmode="numeric""#
            } else if c.kind.is_float() {
                r#" inputmode="decimal""#
            } else {
                ""
            };
            let _ = write!(
                out,
                r#"<input id="c{i}" name="c{i}" value="{text}" placeholder="{}"{mode}{} autocapitalize="off" spellcheck="false">"#,
                esc(hint),
                if locked { " readonly" } else { "" }
            );
        }
        if c.nullable && !c.primary_key && c.kind != ColumnType::Bytes {
            let _ = write!(
                out,
                r#"<label class="check null-tick"><input type="checkbox" name="n{i}"{}> NULL</label>"#,
                if is_null { " checked" } else { "" }
            );
        }
        // Where the value leads.
        if let (Some(r), Some(v)) =
            (base.rels.iter().find(|r| r.from == t.name && r.from_col == c.name), shown.as_ref())
            && !v.is_empty()
        {
            let to_pk = base.get(&r.to).and_then(primary_key).is_some_and(|p| p == r.to_col);
            let target = if to_pk {
                format!("{}/row?key={}", table_base(app, &r.to), url_encode(v))
            } else {
                format!(
                    "{}?where={}",
                    table_base(app, &r.to),
                    url_encode(&format!("{} = {}", ident(&r.to_col), literal_text(v, c.kind)))
                )
            };
            let _ = write!(
                out,
                r#"<a class="goto fk" href="{target}">{} {} <code>{}</code> = {}</a>"#,
                icon("arrow"),
                esc(&r.to),
                esc(&r.to_col),
                esc(v)
            );
        }
        out.push_str("</div>");
    }
    let _ = write!(
        out,
        r#"</div><div class="actions"><button>{}</button><a class="btn ghost" href="{link}">{} {}</a>{}</div></form></div>"#,
        if editing { cx.t("Save") } else { cx.t("Add the row") },
        icon("back"),
        cx.t("Back to the rows"),
        match &key {
            Some(k) => format!(
                r#"<a class="btn ghost" href="{link}/row?copy={}">{} {}</a>"#,
                url_encode(k),
                icon("copy"),
                cx.t("Duplicate")
            ),
            None => String::new(),
        }
    );
    if let Some(k) = &key {
        // The rows pointing to this one.
        let incoming: Vec<&Rel> = base.rels.iter().filter(|r| r.to == t.name && r.to_col == pk.name).collect();
        if !incoming.is_empty() {
            let _ = write!(
                out,
                r#"<div class="panel"><h3>{} {}</h3><ul class="refs">"#,
                icon("link"),
                cx.t("Rows pointing to this one")
            );
            for r in incoming {
                let kind = base
                    .get(&r.from)
                    .and_then(|f| {
                        schema_columns(f)
                            .into_iter()
                            .find(|c| c.get("name").and_then(Json::as_str) == Some(r.from_col.as_str()))
                    })
                    .and_then(|c| c.get("kind").and_then(Json::as_str).map(str::to_owned))
                    .unwrap_or_default();
                let numeric = matches!(kind.as_str(), "smallint" | "int" | "bigint" | "real" | "double");
                let lit = if numeric && k.parse::<f64>().is_ok() {
                    k.clone()
                } else {
                    format!("'{}'", k.replace('\'', "''"))
                };
                let filter = format!("{} = {lit}", ident(&r.from_col));
                let n =
                    read(state, app, &format!("SELECT count(*) FROM {} WHERE {filter}", ident(&r.from)), Vec::new())
                        .map(|r| count_of(&r))
                        .unwrap_or(0);
                let _ = write!(
                    out,
                    r#"<li><a href="{}?where={}"><code>{}.{}</code></a> <span class="stat"><b>{n}</b> {}</span>{}</li>"#,
                    table_base(app, &r.from),
                    url_encode(&filter),
                    esc(&r.from),
                    esc(&r.from_col),
                    cx.t("Rows"),
                    if r.guessed {
                        format!(r#" <small class="muted">{}</small>"#, cx.t("guessed from the column's name"))
                    } else {
                        String::new()
                    },
                );
            }
            out.push_str("</ul></div>");
        }
        let _ = write!(
            out,
            r#"<form method="post" action="{link}/rows/delete" class="danger-zone">{}<input type="hidden" name="k0" value="{}"><label class="check"><input type="checkbox" name="confirm" value="yes" required> {}</label><button class="danger">{} {}</button></form>"#,
            cx.field(),
            esc(k),
            cx.t("I am sure"),
            icon("trash"),
            cx.t("Delete this row"),
        );
    }
    out
}

fn structure_body(cx: &Cx, app: &App, t: &Table, typed: &Query, error: Option<&str>) -> String {
    let link = table_base(app, &t.name);
    let cols = t.columns();
    let mut out = error.map(|e| note(false, e)).unwrap_or_default();
    let _ = write!(
        out,
        r#"<div class="gridwrap"><table class="grid-table"><thead><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr></thead><tbody>"#,
        cx.t("Column"),
        cx.t("Type"),
        cx.t("Null"),
        cx.t("Key"),
        cx.t("Default"),
    );
    for c in &cols {
        let mut key = Vec::new();
        if c.primary_key {
            key.push(cx.t("primary key"));
        }
        if c.auto_increment {
            key.push(cx.t("automatic"));
        }
        if c.unique && !c.primary_key {
            key.push(cx.t("unique"));
        }
        let _ = write!(
            out,
            r#"<tr><td>{}<code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td><code>{}</code></td></tr>"#,
            if c.primary_key { icon("key") } else { String::new() },
            esc(&c.name),
            type_badge(sql_type(c.kind)),
            if c.nullable && !c.primary_key { cx.t("yes") } else { cx.t("no") },
            esc(&key.join(" · ")),
            esc(c.default.as_deref().unwrap_or_default()),
        );
    }
    out.push_str("</tbody></table></div>");
    // A new column.
    let field = |k: &str| esc(typed.get(k).map_or("", String::as_str));
    let _ = write!(
        out,
        r#"<div class="panel"><h3>{} {}</h3><form method="post" action="{link}/column" class="row">{}<label><span>{}</span><input name="name" value="{}" required autocapitalize="off" spellcheck="false"></label><label><span>{}</span><select name="type">"#,
        icon("plus"),
        cx.t("Add a column"),
        cx.field(),
        cx.t("Name"),
        field("name"),
        cx.t("Type"),
    );
    for ty in TYPES.iter().filter(|t| **t != "BIGSERIAL") {
        let _ = write!(
            out,
            r#"<option{}>{ty}</option>"#,
            if typed.get("type").map(String::as_str) == Some(ty) { " selected" } else { "" }
        );
    }
    let _ = write!(
        out,
        r#"</select></label><label><span>{}</span><input name="default" value="{}" placeholder="0, 'fr', now()" spellcheck="false" autocapitalize="off"></label><label class="check"><input type="checkbox" name="required"{}> {}</label><button>{}</button></form><p class="muted">{}</p></div>"#,
        cx.t("Default (SQL)"),
        field("default"),
        if typed.get("required").is_some() { " checked" } else { "" },
        cx.t("required (NOT NULL)"),
        cx.t("Add"),
        cx.t("A required column needs a default when the table has rows."),
    );
    // Indexes.
    let _ = write!(out, r#"<div class="panel"><h3>{} {}</h3>"#, icon("search"), cx.t("Indexes"));
    let indexes = t.indexes();
    if indexes.is_empty() {
        let _ = write!(out, r#"<p class="muted">{}</p>"#, cx.t("No index."));
    } else {
        out.push_str(r#"<ul class="refs">"#);
        for (name, columns, unique) in &indexes {
            let _ = write!(
                out,
                r#"<li><code>{}</code> <code>({})</code> {}"#,
                esc(name.as_deref().unwrap_or("—")),
                esc(&columns.join(", ")),
                if *unique { format!(r#"<span class="stat">{}</span>"#, cx.t("unique")) } else { String::new() },
            );
            if let Some(n) = name {
                let _ = write!(
                    out,
                    r#"<form method="post" action="{link}/index/drop" style="margin-left:auto">{}<input type="hidden" name="name" value="{}"><button class="plain danger-text">{}</button></form>"#,
                    cx.field(),
                    esc(n),
                    cx.t("Drop")
                );
            }
            out.push_str("</li>");
        }
        out.push_str("</ul>");
    }
    let _ = write!(
        out,
        r#"<form method="post" action="{link}/index" class="indexform">{}<p class="row"><label><span>{}</span><input name="name" placeholder="{}_idx" autocapitalize="off" spellcheck="false"></label><label class="check"><input type="checkbox" name="unique"> {}</label></p><p class="checks">"#,
        cx.field(),
        cx.t("Index name"),
        esc(&t.name),
        cx.t("unique"),
    );
    for (i, c) in cols.iter().enumerate() {
        let _ = write!(
            out,
            r#"<label class="check"><input type="checkbox" name="col{i}" value="{}"> <code>{}</code></label>"#,
            esc(&c.name),
            esc(&c.name)
        );
    }
    let _ = write!(out, r#"</p><button>{}</button></form></div>"#, cx.t("Create the index"));
    // The table itself.
    let _ = write!(
        out,
        r#"<h3>{}</h3><div class="dangers"><form method="post" action="{link}/empty" class="row">{}<label><span>{}</span><input name="confirm" autocapitalize="off" spellcheck="false" placeholder="{}"></label><button class="danger">{}</button></form>
<form method="post" action="{link}/drop" class="row">{}<label><span>{}</span><input name="confirm" autocapitalize="off" spellcheck="false" placeholder="{}"></label><button class="danger">{}</button></form></div>"#,
        cx.t("Danger zone"),
        cx.field(),
        esc(&cx.tf("Type {} to delete all its rows", &[&t.name])),
        esc(&t.name),
        cx.t("Empty the table"),
        cx.field(),
        esc(&cx.tf("Type {} to drop the table and its rows", &[&t.name])),
        esc(&t.name),
        cx.t("Drop the table"),
    );
    out
}

fn relations_body(cx: &Cx, app: &App, base: &Base, t: &Table) -> String {
    let out_rels: Vec<&Rel> = base.rels.iter().filter(|r| r.from == t.name).collect();
    let in_rels: Vec<&Rel> = base.rels.iter().filter(|r| r.to == t.name).collect();
    if out_rels.is_empty() && in_rels.is_empty() {
        return format!(
            r#"<p class="muted">{}</p>"#,
            cx.t("No relation: no column declared with REFERENCES, and no column named like another table (client_id → clients).")
        );
    }
    let mut out = format!(
        r#"{}<div class="diagram">{}</div>"#,
        legend(cx),
        viz::diagram(&nodes_of(app, base), &edges_of(base), Some(&t.name))
    );
    let list = |title: &str, rels: &[&Rel], outward: bool| {
        if rels.is_empty() {
            return String::new();
        }
        let mut s = format!(r#"<div class="panel"><h3>{} {}</h3><ul class="refs">"#, icon("link"), esc(title));
        for r in rels {
            let other = if outward { &r.to } else { &r.from };
            let _ = write!(
                s,
                r#"<li><code>{}.{}</code> {} <a href="{}"><code>{}.{}</code></a>{}</li>"#,
                esc(&r.from),
                esc(&r.from_col),
                icon("arrow"),
                table_base(app, other),
                esc(&r.to),
                esc(&r.to_col),
                if r.guessed {
                    format!(r#" <small class="muted">{}</small>"#, cx.t("guessed from the column's name"))
                } else {
                    String::new()
                }
            );
        }
        s.push_str("</ul></div>");
        s
    };
    out.push_str(&list(cx.t("This table points to"), &out_rels, true));
    out.push_str(&list(cx.t("Tables pointing to this one"), &in_rels, false));
    out
}

fn ddl_body(cx: &Cx, t: &Table, base: &Base) -> String {
    format!(
        r#"<p class="muted">{}</p><pre class="ddl">{}</pre>"#,
        cx.t("The SQL that makes this table again (select it to copy it)."),
        esc(&t.ddl(&base.rels))
    )
}

/// The profile of the columns: filled, distinct, smallest, largest, a
/// histogram, and the most frequent values (of the rows the filter keeps).
fn profile_body(state: &State, cx: &Cx, app: &App, t: &Table, query: &Query) -> String {
    let rows = Rows::of(query, t);
    let cols: Vec<Col> = t.columns().into_iter().filter(|c| c.kind != ColumnType::Bytes).take(40).collect();
    let mut out = String::new();
    if !rows.filter.is_empty() {
        let _ = write!(out, r#"<p class="muted">{} <code>{}</code></p>"#, cx.t("Of the rows where"), esc(&rows.filter));
    }
    if cols.is_empty() {
        return out;
    }
    let mut parts = vec!["count(*)".to_owned()];
    for c in &cols {
        let q = ident(&c.name);
        parts.push(format!("count({q})"));
        parts.push(format!("count(DISTINCT {q})"));
        if c.kind == ColumnType::Json {
            parts.push("NULL".into());
            parts.push("NULL".into());
        } else {
            parts.push(format!("min({q})"));
            parts.push(format!("max({q})"));
        }
    }
    let sql = format!("SELECT {} FROM {}{}", parts.join(", "), ident(&t.name), rows.where_sql());
    let stats = match read(state, app, &sql, Vec::new()) {
        Ok(r) => r.rows.into_iter().next().unwrap_or_default(),
        Err(e) => return format!("{out}{}", note(false, &cx.tf("The filter was refused: {}", &[&e]))),
    };
    let number = |v: Option<&Value>| v.and_then(text_of).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let total = number(stats.first());
    let tops = t.rows <= PROFILE_ROWS;
    if !tops {
        let _ = write!(
            out,
            r#"<p class="muted">{}</p>"#,
            cx.tf("The most frequent values are read for tables of {} rows at most.", &[&PROFILE_ROWS])
        );
    }
    let filter_and = |extra: &str| {
        if rows.filter.is_empty() { format!(" WHERE {extra}") } else { format!(" WHERE ({}) AND {extra}", rows.filter) }
    };
    out.push_str(r#"<div class="profile">"#);
    for (i, c) in cols.iter().enumerate() {
        let at = 1 + i * 4;
        let filled = number(stats.get(at));
        let distinct = number(stats.get(at + 1));
        let show = |v: Option<&Value>| v.and_then(text_of).map_or_else(|| "—".to_owned(), |s| short(&s, 40));
        let pct = if total == 0 { 0.0 } else { filled as f64 / total as f64 * 100.0 };
        let _ = write!(
            out,
            r#"<section class="panel"><h3><code>{}</code> {}</h3><p class="bar" aria-hidden="true"><span style="width:{pct:.1}%"></span></p><dl class="mini"><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd></dl>"#,
            esc(&c.name),
            type_badge(sql_type(c.kind)),
            cx.t("Filled"),
            esc(&format!("{filled} / {total} ({pct:.0} %)")),
            cx.t("Distinct"),
            distinct,
            cx.t("Smallest"),
            esc(&show(stats.get(at + 2))),
            cx.t("Largest"),
            esc(&show(stats.get(at + 3))),
        );
        let q = ident(&c.name);
        // A histogram: of numbers in 12 ranges, of dates by month.
        if tops && filled > 1 && distinct > 1 {
            let lo = stats.get(at + 2).and_then(text_of).and_then(|s| s.parse::<f64>().ok());
            let hi = stats.get(at + 3).and_then(text_of).and_then(|s| s.parse::<f64>().ok());
            let hist = if is_number(c.kind) {
                match (lo, hi) {
                    (Some(lo), Some(hi)) if hi > lo => {
                        // GROUP BY an expression, written again (not its alias).
                        let bucket = format!("CAST(({q} - {lo:?}) * 12.0 / {:?} AS BIGINT)", hi - lo);
                        let sql = format!(
                            "SELECT {bucket} AS b, count(*) FROM {}{} GROUP BY {bucket}",
                            ident(&t.name),
                            filter_and(&format!("{q} IS NOT NULL"))
                        );
                        read(state, app, &sql, Vec::new()).ok().map(|r| {
                            let mut buckets = vec![0u64; 12];
                            for row in &r.rows {
                                let b = row
                                    .first()
                                    .and_then(text_of)
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .unwrap_or(0)
                                    .min(11);
                                buckets[b] += number(row.get(1));
                            }
                            let step = (hi - lo) / 12.0;
                            buckets
                                .into_iter()
                                .enumerate()
                                .map(|(k, n)| {
                                    (
                                        format!(
                                            "{} – {}",
                                            viz::number(lo + step * k as f64),
                                            viz::number(lo + step * (k + 1) as f64)
                                        ),
                                        n,
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                    }
                    _ => None,
                }
            } else if is_time(c.kind) {
                let month = format!("substr(CAST({q} AS TEXT), 1, 7)");
                let sql = format!(
                    "SELECT {month} AS m, count(*) FROM {}{} GROUP BY {month} ORDER BY m",
                    ident(&t.name),
                    filter_and(&format!("{q} IS NOT NULL"))
                );
                read(state, app, &sql, Vec::new()).ok().map(|r| {
                    r.rows
                        .iter()
                        .map(|row| (row.first().and_then(text_of).unwrap_or_default(), number(row.get(1))))
                        .collect()
                })
            } else {
                None
            };
            if let Some(h) = hist.filter(|h: &Vec<(String, u64)>| h.len() > 1) {
                out.push_str(&viz::histogram(&h));
            }
        }
        if tops && distinct > 0 && distinct < filled && c.kind != ColumnType::Json {
            let sql = format!(
                "SELECT {q}, count(*) AS n FROM {}{} GROUP BY {q} ORDER BY n DESC LIMIT 5",
                ident(&t.name),
                rows.where_sql()
            );
            if let Ok(r) = read(state, app, &sql, Vec::new()) {
                let max = r.rows.iter().map(|row| number(row.get(1))).max().unwrap_or(1).max(1);
                out.push_str(r#"<ul class="bars">"#);
                for row in &r.rows {
                    let n = number(row.get(1));
                    let label = row.first().and_then(text_of).map_or_else(|| "NULL".to_owned(), |s| short(&s, 32));
                    let _ = write!(
                        out,
                        r#"<li><span class="label" title="{0}">{0}</span><span class="track"><span style="width:{1:.1}%;background:var(--accent)"></span></span><span class="n">{n}</span></li>"#,
                        esc(&label),
                        n as f64 / max as f64 * 100.0
                    );
                }
                out.push_str("</ul>");
            }
        }
        out.push_str("</section>");
    }
    out.push_str("</div>");
    out
}

fn new_table_form(cx: &Cx, app: &App, typed: &Query, error: Option<&str>) -> String {
    let base = app_base(&app.name);
    let mut out = error.map(|e| note(false, e)).unwrap_or_default();
    let field = |k: &str| typed.get(k).cloned().unwrap_or_default();
    let fresh = typed.is_empty();
    let _ = write!(
        out,
        r#"<p class="crumbs"><a href="{base}/tables">{}</a> / {}</p><div class="panel"><h3>{} {}</h3><form method="post" action="{base}/tables/new" class="newtable">{}<p><label><span>{}</span><input name="table" value="{}" required autocapitalize="off" spellcheck="false" placeholder="orders"></label></p><div class="gridwrap"><table class="grid-table"><thead><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr></thead><tbody>"#,
        cx.t("Tables"),
        cx.t("New table"),
        icon("plus"),
        cx.t("New table"),
        cx.field(),
        cx.t("Table name"),
        esc(&field("table")),
        cx.t("Column"),
        cx.t("Type"),
        cx.t("Key"),
        cx.t("Required"),
        cx.t("Unique"),
        cx.t("Default (SQL)"),
    );
    for i in 0..NEW_COLUMNS {
        let name = if fresh && i == 0 { "id".to_owned() } else { field(&format!("name{i}")) };
        let ty = if fresh && i == 0 { "BIGSERIAL".to_owned() } else { field(&format!("type{i}")) };
        let pk = if fresh { i == 0 } else { field("pk") == i.to_string() };
        let _ = write!(
            out,
            r#"<tr><td><input name="name{i}" value="{}" aria-label="{}" autocapitalize="off" spellcheck="false"></td><td><select name="type{i}" aria-label="{}">"#,
            esc(&name),
            esc(&cx.tf("Column {}", &[&(i + 1)])),
            esc(&cx.tf("Type of column {}", &[&(i + 1)])),
        );
        for t in TYPES {
            let selected = if ty == t || (ty.is_empty() && t == "TEXT") { " selected" } else { "" };
            let _ = write!(out, r#"<option{selected}>{t}</option>"#);
        }
        let _ = write!(
            out,
            r#"</select></td><td><input type="radio" name="pk" value="{i}"{} aria-label="{}"></td><td><input type="checkbox" name="req{i}"{} aria-label="{}"></td><td><input type="checkbox" name="uniq{i}"{} aria-label="{}"></td><td><input name="def{i}" value="{}" aria-label="{}" autocapitalize="off" spellcheck="false"></td></tr>"#,
            if pk { " checked" } else { "" },
            esc(&cx.tf("Primary key: column {}", &[&(i + 1)])),
            if typed.contains_key(&format!("req{i}")) { " checked" } else { "" },
            esc(&cx.tf("Column {} required", &[&(i + 1)])),
            if typed.contains_key(&format!("uniq{i}")) { " checked" } else { "" },
            esc(&cx.tf("Column {} unique", &[&(i + 1)])),
            esc(&field(&format!("def{i}"))),
            esc(&cx.tf("Default of column {}", &[&(i + 1)])),
        );
    }
    let _ = write!(
        out,
        r#"</tbody></table></div><p class="muted">{}</p><div class="actions"><button>{}</button><a class="btn ghost" href="{base}/query">{} {}</a></div></form></div>"#,
        cx.t("Empty rows are left out. BIGSERIAL: a number the database gives each new row."),
        cx.t("Create the table"),
        icon("code"),
        cx.t("Write it in SQL instead"),
    );
    out
}

/// `CREATE TABLE` from the new table's form.
fn create_sql(form: &Query) -> Answer<String> {
    let name = form.get("table").map(|s| s.trim()).unwrap_or_default();
    if name.is_empty() {
        return Err("the table needs a name".into());
    }
    let pk = form.get("pk").cloned().unwrap_or_default();
    let mut lines = Vec::new();
    for i in 0..NEW_COLUMNS {
        let col = form.get(&format!("name{i}")).map(|s| s.trim()).unwrap_or_default();
        if col.is_empty() {
            continue;
        }
        let ty = form.get(&format!("type{i}")).map(String::as_str).unwrap_or("TEXT");
        if !TYPES.contains(&ty) {
            return Err(format!("unknown type {ty}"));
        }
        let mut line = format!("{} {ty}", ident(col));
        if pk == i.to_string() {
            line.push_str(" PRIMARY KEY");
        } else {
            if form.contains_key(&format!("req{i}")) {
                line.push_str(" NOT NULL");
            }
            if form.contains_key(&format!("uniq{i}")) {
                line.push_str(" UNIQUE");
            }
        }
        let def = form.get(&format!("def{i}")).map(|s| s.trim()).unwrap_or_default();
        if !def.is_empty() {
            let _ = write!(line, " DEFAULT {def}");
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return Err("the table needs a column".into());
    }
    Ok(format!("CREATE TABLE {} ({})", ident(name), lines.join(", ")))
}

// ---------------------------------------------------------------------------
// Exports and imports
// ---------------------------------------------------------------------------

fn bad_request(text: String) -> Response<HttpBody> {
    let mut res = Response::new(full(text));
    *res.status_mut() = StatusCode::BAD_REQUEST;
    res
}

fn inserts(table: &str, r: &SqlResult) -> String {
    let cols: Vec<String> = r.columns.iter().map(|c| ident(c)).collect();
    let mut out = String::new();
    for row in &r.rows {
        let _ = writeln!(
            out,
            "INSERT INTO {} ({}) VALUES ({});",
            ident(table),
            cols.join(", "),
            row.iter().map(literal).collect::<Vec<_>>().join(", ")
        );
    }
    out
}

fn export(state: &State, app: &App, t: &Table, query: &Query) -> Response<HttpBody> {
    let rows = Rows::of(query, t);
    let format = query.get("format").map_or("csv", String::as_str);
    let result = match read(state, app, &rows.select(t, Some(EXPORT_ROWS)), Vec::new()) {
        Ok(r) => r,
        Err(e) => return bad_request(e),
    };
    match format {
        "json" => {
            let list: Vec<Json> = result
                .rows
                .iter()
                .map(|r| {
                    Json::Object(result.columns.iter().cloned().zip(r.iter().map(crate::sql::value_to_json)).collect())
                })
                .collect();
            download(
                serde_json::to_string_pretty(&list).unwrap_or_default(),
                "application/json; charset=utf-8",
                &format!("{}.json", t.name),
            )
        }
        "sql" => download(inserts(&t.name, &result), "application/sql; charset=utf-8", &format!("{}.sql", t.name)),
        _ => download(to_csv(&result), "text/csv; charset=utf-8", &format!("{}.csv", t.name)),
    }
}

/// The whole base as SQL: the tables a table points to before it, each one's
/// DDL and rows.
fn dump(state: &State, app: &App, base: &Base) -> Response<HttpBody> {
    let mut order: Vec<&TableInfo> = Vec::new();
    let mut left: Vec<&TableInfo> = base.tables.iter().collect();
    while !left.is_empty() {
        let ready = left.iter().position(|t| {
            base.rels
                .iter()
                .filter(|r| r.from == t.name && !r.guessed && r.to != t.name)
                .all(|r| order.iter().any(|o| o.name == r.to) || !left.iter().any(|l| l.name == r.to))
        });
        let i = ready.unwrap_or(0);
        order.push(left.remove(i));
    }
    let mut out = format!("-- Nuage DB: {} ({} tables)\n\n", app.name, base.tables.len());
    for info in order {
        let Ok(t) = Table::load(state, app, base, &info.name) else { continue };
        out.push_str(&t.ddl(&base.rels));
        let sql = Rows::default().select(&t, Some(EXPORT_ROWS));
        if let Ok(r) = read(state, app, &sql, Vec::new()) {
            out.push_str(&inserts(&t.name, &r));
        }
        out.push('\n');
    }
    download(out, "application/sql; charset=utf-8", &format!("{}.sql", app.name))
}

fn download(body: String, kind: &'static str, file: &str) -> Response<HttpBody> {
    let mut res = Response::new(full(body));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let safe: String =
        file.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

/// Rows as CSV (RFC 4180: CRLF, quotes doubled), NULL as an empty field.
fn to_csv(r: &SqlResult) -> String {
    let field = |s: &str| {
        if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_owned() }
    };
    let mut out = r.columns.iter().map(|c| field(c)).collect::<Vec<_>>().join(",");
    out.push_str("\r\n");
    for row in &r.rows {
        out.push_str(&row.iter().map(|v| field(&text_of(v).unwrap_or_default())).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

/// The separator of a CSV: of `,`, `;` and tab, the most frequent on its first line.
fn separator(text: &str, asked: &str) -> char {
    match asked {
        "," => ',',
        ";" => ';',
        "tab" => '\t',
        _ => {
            let first = text.lines().next().unwrap_or_default();
            [',', ';', '\t'].into_iter().max_by_key(|c| first.matches(*c).count()).unwrap_or(',')
        }
    }
}

/// CSV read (quotes, doubled quotes, line breaks inside quotes, CRLF).
fn parse_csv(text: &str, sep: char) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                other => field.push(other),
            }
        } else if c == '"' && field.is_empty() {
            quoted = true;
        } else if c == sep {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            if row.iter().any(|f| !f.is_empty()) || row.len() > 1 {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// A `multipart/form-data` body as fields (a file as its text).
pub(super) fn multipart(content_type: &str, body: &[u8]) -> Option<HashMap<String, String>> {
    let boundary = content_type
        .split(';')
        .map(str::trim)
        .find_map(|p| p.strip_prefix("boundary="))
        .map(|b| b.trim_matches('"').to_owned())?;
    if !content_type.trim_start().to_ascii_lowercase().starts_with("multipart/form-data") {
        return None;
    }
    let text = String::from_utf8_lossy(body);
    let delimiter = format!("--{boundary}");
    let mut out = HashMap::new();
    for part in text.split(delimiter.as_str()).skip(1) {
        if part.starts_with("--") {
            break;
        }
        let part = part.strip_prefix("\r\n").unwrap_or(part);
        let Some((head, value)) = part.split_once("\r\n\r\n") else { continue };
        let value = value.strip_suffix("\r\n").unwrap_or(value);
        let name = head
            .split(';')
            .map(str::trim)
            .find_map(|p| p.strip_prefix("name="))
            .map(|n| n.trim_matches('"').to_owned());
        if let Some(name) = name {
            out.insert(name, value.to_owned());
        }
    }
    Some(out)
}

fn import_form(cx: &Cx, app: &App, t: &Table, error: Option<&str>) -> String {
    let link = table_base(app, &t.name);
    let mut out = error.map(|e| note(false, e)).unwrap_or_default();
    let names: Vec<&str> = t.info.columns.iter().map(String::as_str).collect();
    let _ = write!(
        out,
        r#"<div class="panel import"><h3>{} {}</h3><p class="muted">{}</p><p><code>{}</code></p><form method="post" action="{link}/import" enctype="multipart/form-data">{}<input type="hidden" name="action" value="preview"><p><label><span>{}</span><input type="file" name="file" accept=".csv,.tsv,.txt,text/csv"></label></p><p><label><span>{}</span><textarea name="csv" spellcheck="false" placeholder="{}"></textarea></label></p><div class="row"><label class="check"><input type="checkbox" name="header" checked> {}</label><label><span>{}</span><select name="sep"><option value="auto">{}</option><option value=",">,</option><option value=";">;</option><option value="tab">tab</option></select></label><button>{} {}</button></div></form></div>"#,
        icon("upload"),
        cx.t("Import CSV"),
        cx.t("A CSV file, or CSV pasted. Its first line names the columns; columns of the table it does not name take their default."),
        esc(&names.join(",")),
        cx.field(),
        cx.t("File"),
        cx.t("Or paste it"),
        esc(&names.join(",")),
        cx.t("The first line names the columns"),
        cx.t("Separator"),
        cx.t("guessed"),
        icon("search"),
        cx.t("Preview"),
    );
    out
}

/// The CSV of a form, read: which column of the table each of its columns
/// fills, and its rows.
fn read_import(t: &Table, form: &Query) -> Answer<Csv> {
    let file = form.get("file").filter(|f| !f.trim().is_empty());
    let text = file.or_else(|| form.get("csv")).map(String::as_str).unwrap_or_default();
    if text.trim().is_empty() {
        return Err("no CSV: choose a file, or paste it".into());
    }
    let sep = separator(text, form.get("sep").map_or("auto", String::as_str));
    let mut rows = parse_csv(text, sep);
    let header = form.get("header").is_some_and(|h| h == "on");
    let columns: Vec<Option<String>> = if header {
        if rows.is_empty() {
            return Err("the CSV is empty".into());
        }
        rows.remove(0)
            .iter()
            .map(|h| {
                let h = h.trim();
                t.info.columns.iter().find(|c| c.eq_ignore_ascii_case(h)).cloned()
            })
            .collect()
    } else {
        let width = rows.first().map_or(0, Vec::len);
        (0..width).map(|i| t.info.columns.get(i).cloned()).collect()
    };
    if !columns.iter().any(Option::is_some) {
        return Err("no column of the CSV names a column of the table".into());
    }
    if rows.len() > IMPORT_ROWS {
        return Err(format!("{} rows: an import takes {IMPORT_ROWS} at most", rows.len()));
    }
    Ok((columns, rows))
}

fn import_post(state: &State, cx: &Cx, app: &App, base: &Base, t: &Table, form: &Query) -> Response<HttpBody> {
    let link = table_base(app, &t.name);
    let frame = |status: u16, body: String| {
        let main = format!("{}{body}", table_head(cx, app, base, t, "import", &Query::new()));
        page(state, cx, app, &t.name, status, &shell(cx, app, base, Some(&t.name), "", &main))
    };
    let (columns, rows) = match read_import(t, form) {
        Ok(x) => x,
        Err(e) => return frame(400, import_form(cx, app, t, Some(&e))),
    };
    let used: Vec<(usize, String)> = columns.iter().enumerate().filter_map(|(i, c)| c.clone().map(|c| (i, c))).fold(
        Vec::new(),
        |mut acc, (i, c)| {
            if !acc.iter().any(|(_, x)| *x == c) {
                acc.push((i, c));
            }
            acc
        },
    );
    if form.get("action").map(String::as_str) != Some("import") {
        // The preview.
        let csv =
            form.get("file").filter(|f| !f.trim().is_empty()).or_else(|| form.get("csv")).cloned().unwrap_or_default();
        let mut out =
            format!(r#"<div class="panel import"><h3>{} {}</h3><p class="chips">"#, icon("search"), cx.t("Preview"));
        for c in &columns {
            match c {
                Some(c) => {
                    let _ = write!(out, r#"<span class="stat ok-col">✓ {}</span>"#, esc(c));
                }
                None => {
                    let _ = write!(out, r#"<span class="stat no-col">✗ {}</span>"#, cx.t("left out"));
                }
            }
        }
        let _ = write!(out, r#"</p><div class="gridwrap"><table class="grid-table"><thead><tr>"#);
        for (_, c) in &used {
            let _ = write!(out, "<th>{} {}</th>", esc(c), type_badge(sql_type(t.kind(c))));
        }
        out.push_str("</tr></thead><tbody>");
        for row in rows.iter().take(10) {
            out.push_str("<tr>");
            for (i, _) in &used {
                let v = row.get(*i).map_or("", String::as_str);
                if v.is_empty() {
                    out.push_str(r#"<td><span class="null">NULL</span></td>"#);
                } else {
                    let _ = write!(out, "<td>{}</td>", esc(&short(v, CELL_CHARS)));
                }
            }
            out.push_str("</tr>");
        }
        let _ = write!(
            out,
            r#"</tbody></table></div><form method="post" action="{link}/import" class="actions">{}<input type="hidden" name="action" value="import"><input type="hidden" name="sep" value="{}"><input type="hidden" name="header" value="{}"><textarea name="csv" hidden>{}</textarea><button>{} {}</button><a class="btn ghost" href="{link}?view=import">{}</a></form></div>"#,
            cx.field(),
            esc(form.get("sep").map_or("auto", String::as_str)),
            if form.get("header").is_some_and(|h| h == "on") { "on" } else { "off" },
            esc(&csv),
            icon("upload"),
            esc(&cx.tf("Import {} row(s)", &[&rows.len()])),
            cx.t("Back"),
        );
        return frame(200, out);
    }
    // The import: one transaction, an INSERT for every chunk of rows.
    let kinds: Vec<(ColumnType, bool)> = used
        .iter()
        .map(|(_, c)| {
            let col = t.columns().into_iter().find(|x| x.name == *c);
            (t.kind(c), col.is_some_and(|x| x.nullable))
        })
        .collect();
    let names: Vec<String> = used.iter().map(|(_, c)| ident(c)).collect();
    let mut statements = Vec::new();
    for chunk in rows.chunks(IMPORT_CHUNK) {
        let mut groups = Vec::with_capacity(chunk.len());
        let mut params = Vec::with_capacity(chunk.len() * used.len());
        for row in chunk {
            let marks: Vec<String> = kinds.iter().map(|(k, _)| typed(*k)).collect();
            groups.push(format!("({})", marks.join(", ")));
            for ((i, _), (kind, nullable)) in used.iter().zip(&kinds) {
                let v = row.get(*i).cloned().unwrap_or_default();
                params.push(if v.is_empty() && !(*kind == ColumnType::Text && !nullable) {
                    Value::Null
                } else {
                    Value::Text(v)
                });
            }
        }
        statements.push((
            format!("INSERT INTO {} ({}) VALUES {}", ident(&t.name), names.join(", "), groups.join(", ")),
            params,
        ));
    }
    match write(state, app, &statements) {
        Ok(r) => redirect(&format!("{link}?ok=imported&n={}", r.iter().map(|r| r.rows_affected).sum::<u64>())),
        Err(e) => frame(400, import_form(cx, app, t, Some(&cx.tf("Nothing was imported: {}", &[&e])))),
    }
}

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

/// A POST under `/tables` (`rest`: what follows it).
pub(super) fn post(state: &State, cx: &Cx, app: &App, rest: &str, form: &Query) -> Response<HttpBody> {
    let parts: Vec<String> = rest.split('/').filter(|p| !p.is_empty()).map(url_decode).collect();
    let base = match Base::load(app) {
        Ok(b) => b,
        Err(e) => return page(state, cx, app, cx.t("Error"), 500, &note(false, &e)),
    };
    if parts.as_slice() == ["new"] {
        let made = create_sql(form).and_then(|sql| write(state, app, &[(sql, Vec::new())]));
        let name = form.get("table").map(|s| s.trim().to_owned()).unwrap_or_default();
        return match made {
            Ok(_) => redirect(&format!("{}?view=structure&ok=created", table_base(app, &name))),
            Err(e) => {
                let body = shell(cx, app, &base, None, "", &new_table_form(cx, app, form, Some(&e)));
                page(state, cx, app, cx.t("New table"), 400, &body)
            }
        };
    }
    let Some(name) = parts.first() else { return redirect(&format!("{}/tables", app_base(&app.name))) };
    let t = match Table::load(state, app, &base, name) {
        Ok(t) => t,
        Err(e) => return page(state, cx, app, cx.t("Error"), 404, &note(false, &e)),
    };
    let link = table_base(app, &t.name);
    let action: Vec<&str> = parts.iter().skip(1).map(String::as_str).collect();
    let field = |k: &str| form.get(k).map(|s| s.trim().to_owned()).unwrap_or_default();
    let structure_again = |e: &str, typed: &Query| {
        let main = format!(
            "{}{}",
            table_head(cx, app, &base, &t, "structure", &Query::new()),
            structure_body(cx, app, &t, typed, Some(e))
        );
        page(state, cx, app, &t.name, 400, &shell(cx, app, &base, Some(&t.name), "", &main))
    };
    match action.as_slice() {
        ["row"] => save_row(state, cx, app, &base, &t, form),
        ["import"] => import_post(state, cx, app, &base, &t, form),
        ["rows", "delete"] => {
            let Some(pk) = t.pk() else {
                return page(state, cx, app, &t.name, 400, &note(false, cx.t("This table has no primary key.")));
            };
            let keys: Vec<Value> = form
                .iter()
                .filter(|(k, _)| {
                    k.strip_prefix('k').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                })
                .map(|(_, v)| Value::Text(v.clone()))
                .collect();
            let back = form.get("back").map(|b| back_query(b)).unwrap_or_default();
            if keys.is_empty() {
                return redirect(&format!("{link}?{back}"));
            }
            if field("confirm") != "yes" {
                return page(state, cx, app, &t.name, 400, &note(false, cx.t("Tick “I am sure” to delete.")));
            }
            let marks = vec![typed(pk.kind); keys.len()].join(", ");
            let sql = format!("DELETE FROM {} WHERE {} IN ({marks})", ident(&t.name), ident(pk.name));
            match write(state, app, &[(sql, keys)]) {
                Ok(r) => {
                    let n: u64 = r.iter().map(|r| r.rows_affected).sum();
                    redirect(&format!("{link}?{back}&ok=deleted&n={n}"))
                }
                Err(e) => page(state, cx, app, &t.name, 400, &note(false, &e)),
            }
        }
        ["column"] => {
            let ty = field("type");
            let col = field("name");
            let outcome = if !TYPES.contains(&ty.as_str()) || ty == "BIGSERIAL" {
                Err(format!("unknown type {ty}"))
            } else if col.is_empty() {
                Err("the column needs a name".to_owned())
            } else {
                let mut sql = format!("ALTER TABLE {} ADD COLUMN {} {ty}", ident(&t.name), ident(&col));
                if form.contains_key("required") {
                    sql.push_str(" NOT NULL");
                }
                let def = field("default");
                if !def.is_empty() {
                    let _ = write!(sql, " DEFAULT {def}");
                }
                write(state, app, &[(sql, Vec::new())])
            };
            match outcome {
                Ok(_) => redirect(&format!("{link}?view=structure&ok=column")),
                Err(e) => structure_again(&e, form),
            }
        }
        ["index"] => {
            let mut columns: Vec<(usize, String)> = form
                .iter()
                .filter_map(|(k, v)| {
                    k.strip_prefix("col").and_then(|n| n.parse::<usize>().ok()).map(|n| (n, v.clone()))
                })
                .collect();
            columns.sort();
            let index = {
                let given = field("name");
                if given.is_empty() {
                    format!("{}_{}_idx", t.name, columns.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join("_"))
                } else {
                    given
                }
            };
            let outcome = if columns.is_empty() {
                Err("choose the columns of the index".to_owned())
            } else {
                let list: Vec<String> = columns.iter().map(|(_, c)| ident(c)).collect();
                let sql = format!(
                    "CREATE {}INDEX {} ON {} ({})",
                    if form.contains_key("unique") { "UNIQUE " } else { "" },
                    ident(&index),
                    ident(&t.name),
                    list.join(", ")
                );
                write(state, app, &[(sql, Vec::new())])
            };
            match outcome {
                Ok(_) => redirect(&format!("{link}?view=structure&ok=index")),
                Err(e) => structure_again(&e, &Query::new()),
            }
        }
        ["index", "drop"] => {
            match write(state, app, &[(format!("DROP INDEX {}", ident(&field("name"))), Vec::new())]) {
                Ok(_) => redirect(&format!("{link}?view=structure&ok=unindexed")),
                Err(e) => structure_again(&e, &Query::new()),
            }
        }
        ["empty" | "drop"] => {
            let drop = action == ["drop"];
            if field("confirm") != t.name {
                return structure_again(&cx.tf("Type {} to confirm: nothing was changed.", &[&t.name]), &Query::new());
            }
            let sql =
                if drop { format!("DROP TABLE {}", ident(&t.name)) } else { format!("DELETE FROM {}", ident(&t.name)) };
            match write(state, app, &[(sql, Vec::new())]) {
                Ok(_) if drop => {
                    redirect(&format!("{}/tables?ok=dropped&table={}", app_base(&app.name), url_encode(&t.name)))
                }
                Ok(r) => redirect(&format!("{link}?ok=emptied&n={}", r.iter().map(|r| r.rows_affected).sum::<u64>())),
                Err(e) => structure_again(&e, &Query::new()),
            }
        }
        _ => page(state, cx, app, cx.t("Not found"), 404, &note(false, cx.t("Not found"))),
    }
}

/// The query string a form came back from, kept to what a page of rows
/// understands (no header can be injected through it).
fn back_query(back: &str) -> String {
    back.split('&')
        .filter(|kv| {
            let key = kv.split('=').next().unwrap_or_default();
            matches!(key, "view" | "where" | "order" | "dir" | "size" | "page")
        })
        .map(|kv| kv.chars().filter(|c| !c.is_control() && *c != ' ').collect::<String>())
        .collect::<Vec<_>>()
        .join("&")
}

/// Saves the row of a row's form: an `UPDATE` when it has a key, else an `INSERT`.
fn save_row(state: &State, cx: &Cx, app: &App, base: &Base, t: &Table, form: &Query) -> Response<HttpBody> {
    let link = table_base(app, &t.name);
    let cols = t.columns();
    let Some(pk) = t.pk() else {
        return page(state, cx, app, &t.name, 400, &note(false, cx.t("This table has no primary key.")));
    };
    let key = form.get("key").filter(|k| !k.is_empty()).cloned();
    let again = |e: &str| {
        let back: Query = key.iter().map(|k| ("key".to_owned(), k.clone())).collect();
        let main = format!(
            "{}{}",
            table_head(cx, app, base, t, "row", &Query::new()),
            row_page(state, cx, app, base, t, &back, Some((e, form)))
        );
        page(state, cx, app, &t.name, 400, &shell(cx, app, base, Some(&t.name), "", &main))
    };
    let mut sets: Vec<(String, Option<String>)> = Vec::new();
    for (i, c) in cols.iter().enumerate() {
        if c.kind == ColumnType::Bytes || (c.primary_key && key.is_some()) {
            continue;
        }
        let null = form.get(&format!("n{i}")).is_some_and(|v| v == "on");
        let text = form.get(&format!("c{i}")).cloned().unwrap_or_default();
        if key.is_none() && !null && text.is_empty() && (c.auto_increment || c.default.is_some() || c.nullable) {
            continue;
        }
        let value = if null || (text.is_empty() && c.kind != ColumnType::Text) { None } else { Some(text) };
        if value.is_none() && !c.nullable {
            return again(&cx.tf("{} needs a value.", &[&c.name]));
        }
        sets.push((c.name.clone(), value));
    }
    let kind = |name: &str| cols.iter().find(|c| c.name == name).map_or(ColumnType::Text, |c| c.kind);
    let value = |v: &Option<String>| v.clone().map_or(Value::Null, Value::Text);
    if key.is_some() && sets.is_empty() {
        return redirect(&format!("{link}/row?key={}", url_encode(key.as_deref().unwrap_or_default())));
    }
    let (sql, params) = match &key {
        Some(k) => {
            let list: Vec<String> = sets.iter().map(|(c, _)| format!("{} = {}", ident(c), typed(kind(c)))).collect();
            let mut params: Vec<Value> = sets.iter().map(|(_, v)| value(v)).collect();
            params.push(Value::Text(k.clone()));
            (
                format!(
                    "UPDATE {} SET {} WHERE {} = {}",
                    ident(&t.name),
                    list.join(", "),
                    ident(pk.name),
                    typed(pk.kind)
                ),
                params,
            )
        }
        None if sets.is_empty() => {
            (format!("INSERT INTO {} DEFAULT VALUES RETURNING {}", ident(&t.name), ident(pk.name)), Vec::new())
        }
        None => {
            let names: Vec<String> = sets.iter().map(|(c, _)| ident(c)).collect();
            let marks: Vec<String> = sets.iter().map(|(c, _)| typed(kind(c))).collect();
            (
                format!(
                    "INSERT INTO {} ({}) VALUES ({}) RETURNING {}",
                    ident(&t.name),
                    names.join(", "),
                    marks.join(", "),
                    ident(pk.name)
                ),
                sets.iter().map(|(_, v)| value(v)).collect(),
            )
        }
    };
    match write(state, app, &[(sql, params)]) {
        Ok(r) => match &key {
            Some(k) => redirect(&format!("{link}/row?key={}&ok=saved", url_encode(k))),
            None => {
                let new_key = r.first().and_then(|r| r.rows.first()).and_then(|row| row.first()).and_then(text_of);
                match new_key {
                    Some(k) => redirect(&format!("{link}/row?key={}&ok=inserted", url_encode(&k))),
                    None => redirect(&format!("{link}?ok=inserted")),
                }
            }
        },
        Err(e) => again(&e),
    }
}

// ---------------------------------------------------------------------------
// The query tab
// ---------------------------------------------------------------------------

fn history() -> &'static Mutex<HashMap<String, VecDeque<String>>> {
    static HISTORY_OF: OnceLock<Mutex<HashMap<String, VecDeque<String>>>> = OnceLock::new();
    HISTORY_OF.get_or_init(Default::default)
}

/// Remembers `sql` among the last queries of `app`.
pub(super) fn remember(app: &str, sql: &str) {
    let sql = sql.trim();
    if sql.is_empty() {
        return;
    }
    if let Ok(mut all) = history().lock() {
        let list = all.entry(app.to_owned()).or_default();
        list.retain(|q| q != sql);
        list.push_front(sql.to_owned());
        list.truncate(HISTORY);
    }
}

/// What the query tab adds around its form: the tables, the last queries.
pub(super) fn query_aside(cx: &Cx, app: &App) -> String {
    let base = app_base(&app.name);
    let mut out = String::new();
    if let Ok(tables) = Embedded::from_engine(app.engine.clone()).tables()
        && !tables.is_empty()
    {
        let _ = write!(
            out,
            r#"<details class="aside"><summary>{} {}</summary><p class="chips">"#,
            icon("table"),
            cx.t("Tables")
        );
        for t in tables {
            let sql = format!("SELECT * FROM {} LIMIT 50", ident(&t.name));
            let _ =
                write!(out, r#"<a class="chip" href="{base}/query?sql={}">{}</a> "#, url_encode(&sql), esc(&t.name));
        }
        out.push_str("</p></details>");
    }
    let last: Vec<String> =
        history().lock().ok().and_then(|h| h.get(&app.name).cloned()).map(Vec::from).unwrap_or_default();
    if !last.is_empty() {
        let _ = write!(
            out,
            r#"<details class="aside" open><summary>{} {}</summary><ol class="history">"#,
            icon("rows"),
            cx.t("Last queries")
        );
        for q in last {
            let _ = write!(
                out,
                r#"<li><a href="{base}/query?sql={}"><code>{}</code></a></li>"#,
                url_encode(&q),
                esc(&short(&q, 120))
            );
        }
        out.push_str("</ol></details>");
    }
    out
}

/// After the rows of a query: how long it took, an export, and charts when it
/// is a label and a number.
pub(super) fn after_rows(cx: &Cx, app: &App, sql: &str, r: &SqlResult, started: Instant) -> String {
    let mut out = format!(
        r#"<form method="post" action="{}/query/export" class="row export"><span class="muted">{}</span>{}<input type="hidden" name="sql" value="{}"><button class="ghost-btn">{} {}</button></form>"#,
        app_base(&app.name),
        esc(&cx.tf("{} ms", &[&started.elapsed().as_millis()])),
        cx.field(),
        esc(sql),
        icon("download"),
        cx.t("Export as CSV"),
    );
    out.push_str(&chart(cx, r));
    out
}

/// Charts of a result of a label and a number (its last column).
fn chart(cx: &Cx, r: &SqlResult) -> String {
    if r.columns.len() < 2 || r.rows.is_empty() || r.rows.len() > 200 {
        return String::new();
    }
    let number = |v: Option<&Value>| match v {
        Some(Value::I32(n)) => Some(f64::from(*n)),
        Some(Value::I64(n)) => Some(*n as f64),
        Some(Value::F64(f)) => Some(*f),
        _ => None,
    };
    let points: Option<Vec<(String, f64)>> = r
        .rows
        .iter()
        .map(|row| number(row.last()).map(|v| (row.first().and_then(text_of).unwrap_or_else(|| "NULL".into()), v)))
        .collect();
    let Some(points) = points else { return String::new() };
    let title = cx.tf(
        "Chart: {} by {}",
        &[&r.columns.last().cloned().unwrap_or_default(), &r.columns.first().cloned().unwrap_or_default()],
    );
    viz::charts("q", &title, [cx.t("Bars"), cx.t("Line"), cx.t("Ring")], &points)
}

/// `POST /query/export`: the rows of a query that reads, as CSV.
pub(super) fn export_query(state: &State, app: &App, sql: &str) -> Response<HttpBody> {
    match read(state, app, sql, Vec::new()) {
        Ok(r) => download(to_csv(&r), "text/csv; charset=utf-8", &format!("{}-query.csv", app.name)),
        Err(e) => bad_request(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_pieces() {
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(typed(ColumnType::Text), "?");
        assert_eq!(typed(ColumnType::BigInt), "CAST(? AS BIGINT)");
        assert_eq!(default_sql("0", ColumnType::Int), "0");
        assert_eq!(default_sql("now()", ColumnType::TimestampTz), "now()");
        assert_eq!(default_sql("fr", ColumnType::Text), "'fr'");
        assert_eq!(default_sql("l'été", ColumnType::Text), "'l''été'");
        assert_eq!(short("a\nb", 9), "a b");
        assert_eq!(short("abcdef", 3), "abc…");
        assert_eq!(literal(&Value::Text("l'a".into())), "'l''a'");
        assert_eq!(literal(&Value::F64(1.5)), "1.5");
        assert_eq!(literal(&Value::Null), "NULL");
        assert_eq!(literal_text("12", ColumnType::BigInt), "12");
        assert_eq!(literal_text("x'", ColumnType::BigInt), "'x'''");
    }

    #[test]
    fn a_new_table() {
        let form: Query = [
            ("table", "orders"),
            ("name0", "id"),
            ("type0", "BIGSERIAL"),
            ("pk", "0"),
            ("name1", "label"),
            ("type1", "TEXT"),
            ("req1", "on"),
            ("def1", "'x'"),
            ("name2", " "),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        assert_eq!(
            create_sql(&form).unwrap(),
            r#"CREATE TABLE "orders" ("id" BIGSERIAL PRIMARY KEY, "label" TEXT NOT NULL DEFAULT 'x')"#
        );
        let mut bad = form.clone();
        bad.insert("type1".into(), "TEXT); DROP TABLE x; --".into());
        assert!(create_sql(&bad).is_err());
    }

    #[test]
    fn the_back_query_keeps_only_what_it_knows() {
        assert_eq!(back_query("view=data&where=a%20%3E%201&evil=x&page=2"), "view=data&where=a%20%3E%201&page=2");
        assert_eq!(back_query("page=1\r\nSet-Cookie: x"), "page=1Set-Cookie:x");
    }

    #[test]
    fn csv_out_and_in() {
        let r = SqlResult {
            columns: vec!["a".into(), "b".into()],
            rows: vec![vec![Value::I64(1), Value::Text("x, \"y\"".into())], vec![Value::Null, Value::Bool(true)]],
            rows_affected: 0,
            last_insert_id: None,
            returns_rows: true,
        };
        let text = to_csv(&r);
        assert_eq!(text, "a,b\r\n1,\"x, \"\"y\"\"\"\r\n,true\r\n");
        assert_eq!(parse_csv(&text, ','), vec![vec!["a", "b"], vec!["1", "x, \"y\""], vec!["", "true"]]);
        assert_eq!(separator("a;b;c\n1;2;3", "auto"), ';');
        assert_eq!(separator("a\tb", "auto"), '\t');
        assert_eq!(
            parse_csv("\u{feff}a;b\n\"line\nbreak\";2\n\n", ';'),
            vec![vec!["a", "b"], vec!["line\nbreak", "2"]]
        );
    }

    #[test]
    fn a_multipart_form() {
        let body = "--XX\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\nabc\r\n--XX\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.csv\"\r\nContent-Type: text/csv\r\n\r\nid,name\r\n1,x\r\n\r\n--XX--\r\n";
        let form = multipart("multipart/form-data; boundary=XX", body.as_bytes()).unwrap();
        assert_eq!(form["csrf"], "abc");
        assert_eq!(form["file"], "id,name\r\n1,x\r\n");
        assert!(multipart("application/x-www-form-urlencoded", b"a=b").is_none());
    }

    #[test]
    fn families_of_tables() {
        // The tables of a real application.
        let names = "_memoire_migrations activity_intentions admin_login_challenges admin_security_events admin_users apple_notifications_seen apple_purchase_links apple_revoked_transactions apple_transactions apple_used_nonces banned_identities blocked_ips cafe_messages cafe_queue_entries cafe_sessions cafe_verdicts circle_memberships circle_pings circles content_likes crossing_optins crossings device_tokens email_opens failed_login_attempts goal_checkins host_table_messages host_table_seats host_tables in_app_purchases intention_changes journal_entries like_quota_uses likes login_logs match_member_states match_mutes match_notes match_pins matches meeting_plans message_reactions messages notification_preferences oauth_providers passports profile_bookmarks profile_passes profile_photos profile_prompts profile_red_flags profile_views profiles radar_likes radar_messages radar_pings radar_rooms revoked_tokens rewind_grants saved_escapades seaql_migrations spark_answers spark_queue_entries spark_sessions spark_validations subscriptions thread_questions uploaded_image_variants uploaded_images user_blocks user_reports user_subscriptions users waitlist_entries warm_intros wellbeing_settings";
        let names: Vec<&str> = names.split(' ').collect();
        let groups = families(&names);
        let of =
            |f: &str| groups.iter().find(|(k, _)| k.as_deref() == Some(f)).map(|(_, v)| v.clone()).unwrap_or_default();
        assert_eq!(of("match"), ["match_member_states", "match_mutes", "match_notes", "match_pins", "matches"]);
        assert_eq!(of("profile").len(), 7, "{:?}", of("profile"));
        assert_eq!(of("user"), ["user_blocks", "user_reports", "user_subscriptions", "users"]);
        assert_eq!(of("migrations"), ["_memoire_migrations", "seaql_migrations"]);
        assert_eq!(of("circle"), ["circle_memberships", "circle_pings", "circles"]);
        assert_eq!(of("apple").len(), 5);
        let (last, others) = groups.last().unwrap();
        assert!(last.is_none() && others.contains(&"passports") && others.contains(&"activity_intentions"));
        assert_eq!(groups.iter().map(|(_, v)| v.len()).sum::<usize>(), names.len(), "every table, once");
        // No family: one list.
        assert_eq!(families(&["items", "orders"]), vec![(None, vec!["items", "orders"])]);
        // A family of plurals: categories with category_links.
        assert_eq!(families(&["categories", "category_links"])[0].0.as_deref(), Some("category"));
    }

    #[test]
    fn relations_declared_and_guessed() {
        let info = |name: &str, cols: Json| TableInfo {
            name: name.into(),
            rows: 0,
            bytes: 0,
            columns: cols.as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_owned()).collect(),
            schema: serde_json::json!({ "columns": cols }),
            indexes: Vec::new(),
        };
        let tables = vec![
            info("clients", serde_json::json!([{"name": "id", "primaryKey": true}])),
            info("categories", serde_json::json!([{"name": "id", "primaryKey": true}])),
            info(
                "orders",
                serde_json::json!([
                    {"name": "id", "primaryKey": true},
                    {"name": "buyer", "references": {"table": "clients", "column": "id"}},
                    {"name": "client_id"},
                    {"name": "category_id"},
                    {"name": "nothing_id"}
                ]),
            ),
        ];
        let rels = relations(&tables);
        assert_eq!(rels.len(), 3, "{rels:?}");
        assert!(rels.iter().any(|r| r.from_col == "buyer" && r.to == "clients" && !r.guessed));
        assert!(rels.iter().any(|r| r.from_col == "client_id" && r.to == "clients" && r.guessed));
        assert!(rels.iter().any(|r| r.from_col == "category_id" && r.to == "categories"));
    }
}

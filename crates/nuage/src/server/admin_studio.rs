//! The console's data studio, under `/admin/apps/<name>/tables`: what a
//! database tool does, for each application, in plain forms (no JavaScript,
//! on a phone too).
//!
//! * `/tables`: the tables (searched by name), a new table;
//! * `/tables/<t>`: its rows (a `WHERE` filter, sorted by a column, pages of
//!   25 to 500, rows chosen and deleted), its structure (a column added, an
//!   index made or dropped, the table emptied or dropped behind its typed
//!   name), the profile of its columns (filled, distinct, smallest, largest,
//!   most frequent values, in bars), its DDL, and its rows exported (CSV,
//!   JSON);
//! * `/tables/<t>/row`: one row, changed, duplicated, deleted, or a new one;
//! * the query tab: the last queries, `EXPLAIN`, the result exported as CSV
//!   and drawn as bars.
//!
//! Every write is SQL with parameters (values typed with `CAST(? AS ...)`),
//! one transaction, after the form's CSRF token; a read checks that what it
//! runs is one statement that changes nothing.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use hyper::header::{self, HeaderValue};
use hyper::{Response, StatusCode};
use memoire_orm::{ColumnType, TableSchema, Value};
use serde_json::Value as Json;

use super::{Cx, app_base, app_page, bytes, esc, html, note, redirect, schema_of, url_decode, url_encode};
use crate::embedded::Embedded;
use crate::engine::MAIN;
use crate::server::apps::App;
use crate::server::{HttpBody, State, full};
use crate::sql::{Script, SqlResult};

/// The sizes a page of rows can have.
const PAGE_SIZES: [u64; 5] = [25, 50, 100, 250, 500];
/// Rows of a page when none is asked.
const PAGE_SIZE: u64 = 50;
/// The most rows an export holds.
const EXPORT_ROWS: u64 = 100_000;
/// The columns of a new table's form.
const NEW_COLUMNS: usize = 10;
/// Queries the query tab remembers, for each application.
const HISTORY: usize = 20;
/// The profile reads the most frequent values of tables up to this size.
const PROFILE_ROWS: i64 = 200_000;
/// Characters of a value in the grid.
const CELL_CHARS: usize = 80;

type Answer<T> = std::result::Result<T, String>;
type Query = HashMap<String, String>;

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

/// A value as text (NULL: none).
fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::Bytes(b) => Some(format!("\\x{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())),
        other => crate::sql::value::to_text(other),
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

/// A table, as the studio needs it.
struct Table {
    name: String,
    schema: &'static TableSchema,
    /// As `GET /v1/tables` describes it.
    desc: Json,
    rows: i64,
    bytes: i64,
}

impl Table {
    fn load(state: &State, app: &App, name: &str) -> Answer<Table> {
        let db = Embedded::from_engine(app.engine.clone());
        let schema = schema_of(state, &db, name).map_err(|e| e.to_string())?;
        let info = db
            .tables()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|t| t.name == name)
            .ok_or_else(|| format!("table `{name}` does not exist"))?;
        Ok(Table {
            name: info.name.clone(),
            schema,
            desc: crate::server::table_json(&info),
            rows: info.rows,
            bytes: info.bytes,
        })
    }

    fn pk(&self) -> Option<&'static memoire_orm::ColumnDef> {
        self.schema.columns.get(self.schema.primary_key)
    }

    fn kind(&self, column: &str) -> ColumnType {
        self.schema.columns.iter().find(|c| c.name == column).map_or(ColumnType::Text, |c| c.kind)
    }

    /// The columns as the table stores them, in order: name, type, nullable,
    /// key, auto-increment, unique, default.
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
        self.desc
            .get("indexes")
            .and_then(Json::as_array)
            .map(|list| {
                list.iter()
                    .map(|i| {
                        let name = i.get("name").and_then(Json::as_str).map(str::to_owned);
                        let cols = i
                            .get("columns")
                            .and_then(Json::as_array)
                            .map(|c| c.iter().filter_map(Json::as_str).map(str::to_owned).collect())
                            .unwrap_or_default();
                        (name, cols, i.get("unique").and_then(Json::as_bool).unwrap_or(false))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `CREATE TABLE` and its `CREATE INDEX`.
    fn ddl(&self) -> String {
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

    /// The query string of these rows (`page` replaced when given).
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
// Pages
// ---------------------------------------------------------------------------

/// `/admin/apps/<app>/tables/<table>`.
fn table_base(app: &App, table: &str) -> String {
    format!("{}/tables/{}", app_base(&app.name), url_encode(table))
}

fn page(state: &State, cx: &Cx, app: &App, title: &str, status: u16, body: &str) -> Response<HttpBody> {
    html(status, app_page(state, cx, app, "/tables", title, &format!(r#"<div class="studio">{body}</div>"#)))
}

/// A GET under `/tables` (`rest`: what follows it).
pub(super) fn get(state: &State, cx: &Cx, app: &App, rest: &str, query: &Query) -> Response<HttpBody> {
    let parts: Vec<String> = rest.split('/').filter(|p| !p.is_empty()).map(url_decode).collect();
    let done = done_note(cx, query);
    match parts.as_slice() {
        [] => page(state, cx, app, cx.t("Tables"), 200, &format!("{done}{}", tables_body(cx, app, query))),
        [new] if new == "new" => {
            page(state, cx, app, cx.t("New table"), 200, &new_table_form(cx, app, &Query::new(), None))
        }
        [table] => match Table::load(state, app, table) {
            Ok(t) => {
                let view = query.get("view").map_or("data", String::as_str);
                let body = match view {
                    "structure" => structure_body(cx, app, &t, &Query::new(), None),
                    "profile" => profile_body(state, cx, app, &t, query),
                    "ddl" => ddl_body(cx, &t),
                    _ => data_body(state, cx, app, &t, query),
                };
                page(state, cx, app, &t.name, 200, &format!("{}{done}{body}", table_head(cx, app, &t, view, query)))
            }
            Err(e) => page(state, cx, app, cx.t("Error"), 404, &note(false, &e)),
        },
        [table, row] if row == "row" => match Table::load(state, app, table) {
            Ok(t) => {
                let body = row_page(state, cx, app, &t, query, None);
                page(state, cx, app, &t.name, 200, &format!("{}{done}{body}", table_head(cx, app, &t, "row", query)))
            }
            Err(e) => page(state, cx, app, cx.t("Error"), 404, &note(false, &e)),
        },
        [table, file] if file == "export" => match Table::load(state, app, table) {
            Ok(t) => export(state, app, &t, query),
            Err(e) => page(state, cx, app, cx.t("Error"), 404, &note(false, &e)),
        },
        _ => page(state, cx, app, cx.t("Not found"), 404, &note(false, cx.t("Not found"))),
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
        Some("created") => cx.t("Table created.").to_owned(),
        Some("dropped") => cx.tf("Table {} dropped.", &[&query.get("table").map_or("", String::as_str)]),
        _ => return String::new(),
    };
    note(true, &text)
}

fn tables_body(cx: &Cx, app: &App, query: &Query) -> String {
    let l = cx.l;
    let db = Embedded::from_engine(app.engine.clone());
    let tables = match db.tables() {
        Ok(t) => t,
        Err(e) => return note(false, &e.to_string()),
    };
    let search = query.get("q").map(|q| q.trim().to_lowercase()).unwrap_or_default();
    let base = app_base(&app.name);
    let rows: i64 = tables.iter().map(|t| t.rows).sum();
    let size: i64 = tables.iter().map(|t| t.bytes).sum();
    let mut out = format!(
        r#"<p class="summary"><span class="pill"><b>{}</b> {}</span><span class="pill"><b>{}</b> {}</span><span class="pill"><b>{}</b> {}</span></p>"#,
        tables.len(),
        cx.t("Tables"),
        rows,
        cx.t("Rows"),
        esc(&bytes(l, size.max(0) as u64)),
        cx.t("Size"),
    );
    let _ = write!(
        out,
        r#"<div class="toolbar"><form method="get" action="{base}/tables" class="row"><input type="search" name="q" value="{}" placeholder="{}" aria-label="{}"><button>{}</button></form>
<p class="row actions"><a class="btn" href="{base}/tables/new">{}</a><a class="btn ghost" href="{base}/query">{}</a></p></div>"#,
        esc(&search),
        cx.t("Search a table"),
        cx.t("Search a table"),
        cx.t("Search"),
        cx.t("New table"),
        cx.t("SQL editor"),
    );
    let shown: Vec<_> =
        tables.iter().filter(|t| search.is_empty() || t.name.to_lowercase().contains(&search)).collect();
    if tables.is_empty() {
        let _ = write!(
            out,
            r#"<p class="muted">{}</p>"#,
            cx.t("No table yet: make one, or send CREATE TABLE in the SQL editor.")
        );
        return out;
    }
    if shown.is_empty() {
        let _ = write!(out, r#"<p class="muted">{}</p>"#, cx.t("No table matches."));
        return out;
    }
    let _ = write!(
        out,
        r#"<div class="scroll"><table><thead><tr><th>{}</th><th class="num">{}</th><th class="num">{}</th><th class="num">{}</th><th>{}</th></tr></thead><tbody>"#,
        cx.t("Table"),
        cx.t("Rows"),
        cx.t("Size"),
        cx.t("Columns"),
        cx.t("Open")
    );
    for t in shown {
        let link = table_base(app, &t.name);
        let _ = write!(
            out,
            r#"<tr><td><a href="{link}"><code>{}</code></a></td><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td><td class="links"><a href="{link}">{}</a> · <a href="{link}?view=structure">{}</a> · <a href="{link}?view=profile">{}</a></td></tr>"#,
            esc(&t.name),
            t.rows,
            esc(&bytes(l, t.bytes.max(0) as u64)),
            t.columns.len(),
            cx.t("Rows"),
            cx.t("Structure"),
            cx.t("Profile"),
        );
    }
    out.push_str("</tbody></table></div>");
    out
}

/// The name of the table, its views as tabs, and what it holds.
fn table_head(cx: &Cx, app: &App, t: &Table, view: &str, query: &Query) -> String {
    let base = table_base(app, &t.name);
    let rows = Rows::of(query, t);
    let mut out = format!(
        r#"<p class="crumbs"><a href="{}/tables">{}</a> / <code>{}</code> <span class="pill">{}</span> <span class="pill">{}</span></p><nav class="tabs sub">"#,
        app_base(&app.name),
        cx.t("Tables"),
        esc(&t.name),
        esc(&cx.tf("{} row(s)", &[&t.rows])),
        esc(&bytes(cx.l, t.bytes.max(0) as u64)),
    );
    for (v, label) in [("data", "Rows"), ("structure", "Structure"), ("profile", "Profile"), ("ddl", "DDL")] {
        let current = if v == view || (v == "data" && view == "row") { r#" aria-current="page""# } else { "" };
        let _ = write!(out, r#"<a href="{base}?{}"{current}>{}</a>"#, rows.at(0).query(v), cx.t(label));
    }
    out.push_str("</nav>");
    out
}

fn data_body(state: &State, cx: &Cx, app: &App, t: &Table, query: &Query) -> String {
    let rows = Rows::of(query, t);
    let base = table_base(app, &t.name);
    let cols = t.columns();
    let pk = t.pk().map(|c| c.name.to_owned()).unwrap_or_default();
    let mut out = String::new();
    // The toolbar: filter, order, size.
    let example = cols
        .iter()
        .find(|c| c.kind.is_integer() || c.kind.is_float())
        .map(|c| format!("{} > 10", ident(&c.name)))
        .into_iter()
        .chain(cols.iter().find(|c| c.kind == ColumnType::Text).map(|c| format!("{} ILIKE '%a%'", ident(&c.name))))
        .collect::<Vec<_>>()
        .join(" AND ");
    let _ = write!(
        out,
        r#"<form method="get" action="{base}" class="toolbar filters"><input type="hidden" name="view" value="data">
<label class="grow"><span>WHERE</span><input name="where" value="{}" placeholder="{}" spellcheck="false" autocapitalize="off"></label>
<label><span>{}</span><select name="order">"#,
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
            format!(r#"<a class="btn ghost" href="{base}">{}</a>"#, cx.t("Reset"))
        }
    );
    // What runs.
    let total = match read(state, app, &rows.count(t), Vec::new()) {
        Ok(r) => {
            r.rows.first().and_then(|r| r.first()).and_then(text_of).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0)
        }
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
    let export = rows.at(0).query("data");
    let sql_link = format!("{}/query?sql={}", app_base(&app.name), url_encode(&rows.select(t, None)));
    let _ = write!(
        out,
        r#"<p class="row actions"><a class="btn" href="{base}/row">+ {}</a><a class="btn ghost" href="{base}/export?{export}&amp;format=csv">CSV</a><a class="btn ghost" href="{base}/export?{export}&amp;format=json">JSON</a><a class="btn ghost" href="{sql_link}">{}</a></p>"#,
        cx.t("Add a row"),
        cx.t("Open in the SQL editor"),
    );
    out.push_str(&pager(cx, &base, &rows, total, pages));
    if result.rows.is_empty() {
        let _ = write!(
            out,
            r#"<p class="muted">{}</p>"#,
            if total == 0 && rows.filter.is_empty() { cx.t("This table is empty.") } else { cx.t("No row matches.") }
        );
        return out;
    }
    // The grid: a form, to delete the rows chosen.
    let pk_at = result.columns.iter().position(|c| *c == pk);
    let _ = write!(
        out,
        r#"<form method="post" action="{base}/rows/delete">{}<input type="hidden" name="back" value="{}"><div class="scroll"><table class="grid-table"><thead><tr><th class="pick"><span class="sr">{}</span></th>"#,
        cx.field(),
        esc(&rows.query("data")),
        cx.t("Choose"),
    );
    for c in &result.columns {
        let sorted = rows.sorted(c);
        let arrow = match (rows.order.as_deref().unwrap_or(&pk) == c, rows.desc) {
            (true, false) => " ↑",
            (true, true) => " ↓",
            _ => "",
        };
        let _ = write!(out, r#"<th><a href="{base}?{}">{}{arrow}</a></th>"#, sorted.query("data"), esc(c));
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
            let shown = match v {
                Value::Null => r#"<span class="muted">NULL</span>"#.to_owned(),
                Value::Bytes(b) => esc(&cx.tf("{} bytes", &[&b.len()])),
                other => esc(&short(&text_of(other).unwrap_or_default(), CELL_CHARS)),
            };
            match (&key, Some(j) == pk_at) {
                (Some(k), true) => {
                    let _ =
                        write!(out, r#"<td><a href="{base}/row?key={}" class="key">{shown} ✎</a></td>"#, url_encode(k));
                }
                _ => {
                    let _ = write!(out, "<td>{shown}</td>");
                }
            }
        }
        out.push_str("</tr>");
    }
    let _ = write!(
        out,
        r#"</tbody></table></div><p class="row danger-zone"><label class="check"><input type="checkbox" name="confirm" value="yes" required> {}</label><button class="danger">{}</button></p></form>"#,
        cx.t("I am sure"),
        cx.t("Delete the rows chosen"),
    );
    out.push_str(&pager(cx, &base, &rows, total, pages));
    out
}

fn pager(cx: &Cx, base: &str, rows: &Rows, total: u64, pages: u64) -> String {
    let at = rows.page.min(pages - 1);
    let link = |page: u64, label: &str, enabled: bool| {
        if enabled {
            format!(r#"<a class="btn ghost" href="{base}?{}">{label}</a>"#, rows.at(page).query("data"))
        } else {
            format!(r#"<span class="btn ghost off">{label}</span>"#)
        }
    };
    let first_row = if total == 0 { 0 } else { at * rows.size + 1 };
    let last_row = ((at + 1) * rows.size).min(total);
    format!(
        r#"<p class="pager">{}{}<span>{}<br><small class="muted">{}</small></span>{}{}</p>"#,
        link(0, "«", at > 0).replacen("class=\"btn ghost", "class=\"edge btn ghost", 1),
        link(at.saturating_sub(1), &format!("‹ {}", cx.t("Previous")), at > 0),
        esc(&cx.tf("Page {} of {}", &[&(at + 1), &pages])),
        esc(&cx.tf("rows {}–{} of {}", &[&first_row, &last_row, &total])),
        link(at + 1, &format!("{} ›", cx.t("Next")), at + 1 < pages),
        link(pages - 1, "»", at + 1 < pages).replacen("class=\"btn ghost", "class=\"edge btn ghost", 1),
    )
}

/// One row: its form (changed, duplicated, deleted), or a new one.
fn row_page(state: &State, cx: &Cx, app: &App, t: &Table, query: &Query, error: Option<(&str, &Query)>) -> String {
    let base = table_base(app, &t.name);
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
        r#"<h2>{}</h2><form method="post" action="{base}/row" class="rowform">{}<input type="hidden" name="key" value="{}">"#,
        esc(&title),
        cx.field(),
        esc(key.as_deref().unwrap_or_default()),
    );
    for (i, c) in cols.iter().enumerate() {
        let value = values.get(&c.name).cloned();
        let shown = value.clone().flatten();
        let is_null = matches!(value, Some(None));
        let mut flags = vec![sql_type(c.kind).to_ascii_lowercase()];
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
        let _ = write!(
            out,
            r#"<div class="field"><label for="c{i}"><code>{}</code> <small class="muted">{}</small></label>"#,
            esc(&c.name),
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
        } else if c.kind == ColumnType::Json
            || (c.kind == ColumnType::Text && shown.as_ref().is_some_and(|s| s.len() > 60 || s.contains('\n')))
        {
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
                r#"<label class="check null"><input type="checkbox" name="n{i}"{}> NULL</label>"#,
                if is_null { " checked" } else { "" }
            );
        }
        out.push_str("</div>");
    }
    let _ = write!(
        out,
        r#"<p class="row actions"><button>{}</button><a class="btn ghost" href="{base}">{}</a>{}</p></form>"#,
        if editing { cx.t("Save") } else { cx.t("Add the row") },
        cx.t("Back to the rows"),
        match &key {
            Some(k) =>
                format!(r#"<a class="btn ghost" href="{base}/row?copy={}">{}</a>"#, url_encode(k), cx.t("Duplicate")),
            None => String::new(),
        }
    );
    if let Some(k) = &key {
        let _ = write!(
            out,
            r#"<form method="post" action="{base}/rows/delete" class="row danger-zone">{}<input type="hidden" name="k0" value="{}"><label class="check"><input type="checkbox" name="confirm" value="yes" required> {}</label><button class="danger">{}</button></form>"#,
            cx.field(),
            esc(k),
            cx.t("I am sure"),
            cx.t("Delete this row"),
        );
    }
    out
}

fn structure_body(cx: &Cx, app: &App, t: &Table, typed: &Query, error: Option<&str>) -> String {
    let base = table_base(app, &t.name);
    let cols = t.columns();
    let mut out = error.map(|e| note(false, e)).unwrap_or_default();
    let _ = write!(
        out,
        r#"<div class="scroll"><table><thead><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr></thead><tbody>"#,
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
            r#"<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td>{}</td><td><code>{}</code></td></tr>"#,
            esc(&c.name),
            sql_type(c.kind),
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
        r#"<h2>{}</h2><form method="post" action="{base}/column" class="row">{}<label><span>{}</span><input name="name" value="{}" required autocapitalize="off" spellcheck="false"></label><label><span>{}</span><select name="type">"#,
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
        r#"</select></label><label><span>{}</span><input name="default" value="{}" placeholder="0, 'fr', now()" spellcheck="false" autocapitalize="off"></label><label class="check"><input type="checkbox" name="required"{}> {}</label><button>{}</button></form><p class="muted">{}</p>"#,
        cx.t("Default (SQL)"),
        field("default"),
        if typed.get("required").is_some() { " checked" } else { "" },
        cx.t("required (NOT NULL)"),
        cx.t("Add"),
        cx.t("A required column needs a default when the table has rows."),
    );
    // Indexes.
    let _ = write!(out, "<h2>{}</h2>", cx.t("Indexes"));
    let indexes = t.indexes();
    if indexes.is_empty() {
        let _ = write!(out, r#"<p class="muted">{}</p>"#, cx.t("No index."));
    } else {
        out.push_str(r#"<div class="scroll"><table><tbody>"#);
        for (name, columns, unique) in &indexes {
            let _ = write!(
                out,
                r#"<tr><td><code>{}</code></td><td><code>({})</code></td><td>{}</td><td>"#,
                esc(name.as_deref().unwrap_or("—")),
                esc(&columns.join(", ")),
                if *unique { cx.t("unique") } else { "" },
            );
            if let Some(n) = name {
                let _ = write!(
                    out,
                    r#"<form method="post" action="{base}/index/drop">{}<input type="hidden" name="name" value="{}"><button class="plain danger-text">{}</button></form>"#,
                    cx.field(),
                    esc(n),
                    cx.t("Drop")
                );
            }
            out.push_str("</td></tr>");
        }
        out.push_str("</tbody></table></div>");
    }
    let _ = write!(
        out,
        r#"<form method="post" action="{base}/index" class="indexform">{}<p class="row"><label><span>{}</span><input name="name" placeholder="{}_idx" autocapitalize="off" spellcheck="false"></label><label class="check"><input type="checkbox" name="unique"> {}</label></p><p class="checks">"#,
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
    let _ = write!(out, r#"</p><button>{}</button></form>"#, cx.t("Create the index"));
    // The table itself.
    let _ = write!(
        out,
        r#"<h2>{}</h2><div class="dangers"><form method="post" action="{base}/empty" class="row">{}<label><span>{}</span><input name="confirm" autocapitalize="off" spellcheck="false" placeholder="{}"></label><button class="danger">{}</button></form>
<form method="post" action="{base}/drop" class="row">{}<label><span>{}</span><input name="confirm" autocapitalize="off" spellcheck="false" placeholder="{}"></label><button class="danger">{}</button></form></div>"#,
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

fn ddl_body(cx: &Cx, t: &Table) -> String {
    format!(
        r#"<p class="muted">{}</p><pre class="ddl">{}</pre>"#,
        cx.t("The SQL that makes this table again (select it to copy it)."),
        esc(&t.ddl())
    )
}

/// The profile of the columns: filled, distinct, smallest, largest, and the
/// most frequent values (of the rows the filter keeps).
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
    out.push_str(r#"<div class="profile">"#);
    for (i, c) in cols.iter().enumerate() {
        let at = 1 + i * 4;
        let filled = number(stats.get(at));
        let distinct = number(stats.get(at + 1));
        let show = |v: Option<&Value>| v.and_then(text_of).map_or_else(|| "—".to_owned(), |s| short(&s, 40));
        let pct = if total == 0 { 0.0 } else { filled as f64 / total as f64 * 100.0 };
        let _ = write!(
            out,
            r#"<section class="card col"><h3><code>{}</code> <small class="muted">{}</small></h3><p class="bar" aria-hidden="true"><span style="width:{pct:.1}%"></span></p><dl class="mini"><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd></dl>"#,
            esc(&c.name),
            sql_type(c.kind).to_ascii_lowercase(),
            cx.t("Filled"),
            esc(&format!("{filled} / {total} ({pct:.0} %)")),
            cx.t("Distinct"),
            distinct,
            cx.t("Smallest"),
            esc(&show(stats.get(at + 2))),
            cx.t("Largest"),
            esc(&show(stats.get(at + 3))),
        );
        if tops && distinct > 0 && distinct < filled && c.kind != ColumnType::Json {
            let q = ident(&c.name);
            let sql = format!(
                "SELECT {q}, count(*) FROM {}{} GROUP BY {q} ORDER BY 2 DESC LIMIT 5",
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
                        r#"<li><span class="label">{}</span><span class="track"><span style="width:{:.1}%"></span></span><span class="n">{n}</span></li>"#,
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
        r#"<p class="crumbs"><a href="{base}/tables">{}</a> / {}</p><form method="post" action="{base}/tables/new" class="newtable">{}<p><label><span>{}</span><input name="table" value="{}" required autocapitalize="off" spellcheck="false" placeholder="orders"></label></p><div class="scroll"><table><thead><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr></thead><tbody>"#,
        cx.t("Tables"),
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
        r#"</tbody></table></div><p class="muted">{}</p><p class="row actions"><button>{}</button><a class="btn ghost" href="{base}/query">{}</a></p></form>"#,
        cx.t("Empty rows are left out. BIGSERIAL: a number the database gives each new row."),
        cx.t("Create the table"),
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

fn export(state: &State, app: &App, t: &Table, query: &Query) -> Response<HttpBody> {
    let rows = Rows::of(query, t);
    let json = query.get("format").is_some_and(|f| f == "json");
    let result = match read(state, app, &rows.select(t, Some(EXPORT_ROWS)), Vec::new()) {
        Ok(r) => r,
        Err(e) => {
            let mut res = Response::new(full(e));
            *res.status_mut() = StatusCode::BAD_REQUEST;
            return res;
        }
    };
    let (body, kind, ext) = if json {
        let list: Vec<Json> = result
            .rows
            .iter()
            .map(|r| {
                Json::Object(result.columns.iter().cloned().zip(r.iter().map(crate::sql::value_to_json)).collect())
            })
            .collect();
        (serde_json::to_string_pretty(&list).unwrap_or_default(), "application/json; charset=utf-8", "json")
    } else {
        (to_csv(&result), "text/csv; charset=utf-8", "csv")
    };
    download(body, kind, &format!("{}.{ext}", t.name))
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

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

/// A POST under `/tables` (`rest`: what follows it).
pub(super) fn post(state: &State, cx: &Cx, app: &App, rest: &str, form: &Query) -> Response<HttpBody> {
    let parts: Vec<String> = rest.split('/').filter(|p| !p.is_empty()).map(url_decode).collect();
    if parts.as_slice() == ["new"] {
        let made = create_sql(form).and_then(|sql| write(state, app, &[(sql, Vec::new())]));
        let name = form.get("table").map(|s| s.trim().to_owned()).unwrap_or_default();
        return match made {
            Ok(_) => redirect(&format!("{}?view=structure&ok=created", table_base(app, &name))),
            Err(e) => page(state, cx, app, cx.t("New table"), 400, &new_table_form(cx, app, form, Some(&e))),
        };
    }
    let Some(name) = parts.first() else { return redirect(&format!("{}/tables", app_base(&app.name))) };
    let t = match Table::load(state, app, name) {
        Ok(t) => t,
        Err(e) => return page(state, cx, app, cx.t("Error"), 404, &note(false, &e)),
    };
    let base = table_base(app, &t.name);
    let action: Vec<&str> = parts.iter().skip(1).map(String::as_str).collect();
    let field = |k: &str| form.get(k).map(|s| s.trim().to_owned()).unwrap_or_default();
    match action.as_slice() {
        ["row"] => save_row(state, cx, app, &t, form),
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
                return redirect(&format!("{base}?{back}"));
            }
            if field("confirm") != "yes" {
                return page(state, cx, app, &t.name, 400, &note(false, cx.t("Tick “I am sure” to delete.")));
            }
            let marks = vec![typed(pk.kind); keys.len()].join(", ");
            let sql = format!("DELETE FROM {} WHERE {} IN ({marks})", ident(&t.name), ident(pk.name));
            match write(state, app, &[(sql, keys)]) {
                Ok(r) => {
                    let n: u64 = r.iter().map(|r| r.rows_affected).sum();
                    redirect(&format!("{base}?{back}&ok=deleted&n={n}"))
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
                Ok(_) => redirect(&format!("{base}?view=structure&ok=column")),
                Err(e) => {
                    let body = format!(
                        "{}{}",
                        table_head(cx, app, &t, "structure", &Query::new()),
                        structure_body(cx, app, &t, form, Some(&e))
                    );
                    page(state, cx, app, &t.name, 400, &body)
                }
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
                Ok(_) => redirect(&format!("{base}?view=structure&ok=index")),
                Err(e) => {
                    let body = format!(
                        "{}{}",
                        table_head(cx, app, &t, "structure", &Query::new()),
                        structure_body(cx, app, &t, &Query::new(), Some(&e))
                    );
                    page(state, cx, app, &t.name, 400, &body)
                }
            }
        }
        ["index", "drop"] => {
            match write(state, app, &[(format!("DROP INDEX {}", ident(&field("name"))), Vec::new())]) {
                Ok(_) => redirect(&format!("{base}?view=structure&ok=unindexed")),
                Err(e) => {
                    let body = format!(
                        "{}{}",
                        table_head(cx, app, &t, "structure", &Query::new()),
                        structure_body(cx, app, &t, &Query::new(), Some(&e))
                    );
                    page(state, cx, app, &t.name, 400, &body)
                }
            }
        }
        ["empty" | "drop"] => {
            let drop = action == ["drop"];
            if field("confirm") != t.name {
                let e = cx.tf("Type {} to confirm: nothing was changed.", &[&t.name]);
                let body = format!(
                    "{}{}",
                    table_head(cx, app, &t, "structure", &Query::new()),
                    structure_body(cx, app, &t, &Query::new(), Some(&e))
                );
                return page(state, cx, app, &t.name, 400, &body);
            }
            let sql =
                if drop { format!("DROP TABLE {}", ident(&t.name)) } else { format!("DELETE FROM {}", ident(&t.name)) };
            match write(state, app, &[(sql, Vec::new())]) {
                Ok(r) if drop => {
                    let _ = r;
                    redirect(&format!("{}/tables?ok=dropped&table={}", app_base(&app.name), url_encode(&t.name)))
                }
                Ok(r) => redirect(&format!("{base}?ok=emptied&n={}", r.iter().map(|r| r.rows_affected).sum::<u64>())),
                Err(e) => {
                    let body = format!(
                        "{}{}",
                        table_head(cx, app, &t, "structure", &Query::new()),
                        structure_body(cx, app, &t, &Query::new(), Some(&e))
                    );
                    page(state, cx, app, &t.name, 400, &body)
                }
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
fn save_row(state: &State, cx: &Cx, app: &App, t: &Table, form: &Query) -> Response<HttpBody> {
    let base = table_base(app, &t.name);
    let cols = t.columns();
    let Some(pk) = t.pk() else {
        return page(state, cx, app, &t.name, 400, &note(false, cx.t("This table has no primary key.")));
    };
    let key = form.get("key").filter(|k| !k.is_empty()).cloned();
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
            let e = cx.tf("{} needs a value.", &[&c.name]);
            let back: Query = key.iter().map(|k| ("key".to_owned(), k.clone())).collect();
            let body = format!(
                "{}{}",
                table_head(cx, app, t, "row", &Query::new()),
                row_page(state, cx, app, t, &back, Some((&e, form)))
            );
            return page(state, cx, app, &t.name, 400, &body);
        }
        sets.push((c.name.clone(), value));
    }
    let kind = |name: &str| cols.iter().find(|c| c.name == name).map_or(ColumnType::Text, |c| c.kind);
    let value = |v: &Option<String>| v.clone().map_or(Value::Null, Value::Text);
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
    if key.is_some() && sets.is_empty() {
        return redirect(&format!("{base}/row?key={}", url_encode(key.as_deref().unwrap_or_default())));
    }
    match write(state, app, &[(sql, params)]) {
        Ok(r) => match &key {
            Some(k) => redirect(&format!("{base}/row?key={}&ok=saved", url_encode(k))),
            None => {
                let new_key = r.first().and_then(|r| r.rows.first()).and_then(|row| row.first()).and_then(text_of);
                match new_key {
                    Some(k) => redirect(&format!("{base}/row?key={}&ok=inserted", url_encode(&k))),
                    None => redirect(&format!("{base}?ok=inserted")),
                }
            }
        },
        Err(e) => {
            let back: Query = key.iter().map(|k| ("key".to_owned(), k.clone())).collect();
            let body = format!(
                "{}{}",
                table_head(cx, app, t, "row", &Query::new()),
                row_page(state, cx, app, t, &back, Some((&e, form)))
            );
            page(state, cx, app, &t.name, 400, &body)
        }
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
        let _ = write!(out, r#"<details class="aside"><summary>{}</summary><p class="chips">"#, cx.t("Tables"));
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
            r#"<details class="aside" open><summary>{}</summary><ol class="history">"#,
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

/// After the rows of a query: how long it took, an export, and bars when it
/// is a label and a number.
pub(super) fn after_rows(cx: &Cx, app: &App, sql: &str, r: &SqlResult, started: Instant) -> String {
    let mut out = format!(
        r#"<form method="post" action="{}/query/export" class="row export"><span class="muted">{}</span>{}<input type="hidden" name="sql" value="{}"><button class="ghost-btn">{}</button></form>"#,
        app_base(&app.name),
        esc(&cx.tf("{} ms", &[&started.elapsed().as_millis()])),
        cx.field(),
        esc(sql),
        cx.t("Export as CSV"),
    );
    out.push_str(&chart(cx, r));
    out
}

/// Horizontal bars of a result of a label and a number (its last column).
fn chart(cx: &Cx, r: &SqlResult) -> String {
    if r.columns.len() < 2 || r.rows.is_empty() || r.rows.len() > 60 {
        return String::new();
    }
    let number = |v: Option<&Value>| match v {
        Some(Value::I32(n)) => Some(f64::from(*n)),
        Some(Value::I64(n)) => Some(*n as f64),
        Some(Value::F64(f)) => Some(*f),
        _ => None,
    };
    let values: Option<Vec<f64>> = r.rows.iter().map(|row| number(row.last())).collect();
    let Some(values) = values else { return String::new() };
    let max = values.iter().copied().fold(0.0_f64, |a, b| a.max(b.abs()));
    if max <= 0.0 {
        return String::new();
    }
    let mut out = format!(
        r#"<details class="chart" open><summary>{}</summary><ul class="bars">"#,
        esc(&cx.tf(
            "Chart: {} by {}",
            &[&r.columns.last().cloned().unwrap_or_default(), &r.columns.first().cloned().unwrap_or_default()]
        ))
    );
    for (row, v) in r.rows.iter().zip(&values) {
        let label = row.first().and_then(text_of).map_or_else(|| "NULL".to_owned(), |s| short(&s, 32));
        let _ = write!(
            out,
            r#"<li><span class="label">{}</span><span class="track"><span style="width:{:.1}%"></span></span><span class="n">{}</span></li>"#,
            esc(&label),
            v.abs() / max * 100.0,
            esc(&text_of(row.last().unwrap_or(&Value::Null)).unwrap_or_default())
        );
    }
    out.push_str("</ul></details>");
    out
}

/// `POST /query/export`: the rows of a query that reads, as CSV.
pub(super) fn export_query(state: &State, app: &App, sql: &str) -> Response<HttpBody> {
    match read(state, app, sql, Vec::new()) {
        Ok(r) => download(to_csv(&r), "text/csv; charset=utf-8", &format!("{}-query.csv", app.name)),
        Err(e) => {
            let mut res = Response::new(full(e));
            *res.status_mut() = StatusCode::BAD_REQUEST;
            res
        }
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
    fn csv() {
        let r = SqlResult {
            columns: vec!["a".into(), "b".into()],
            rows: vec![vec![Value::I64(1), Value::Text("x, \"y\"".into())], vec![Value::Null, Value::Bool(true)]],
            rows_affected: 0,
            last_insert_id: None,
            returns_rows: true,
        };
        assert_eq!(to_csv(&r), "a,b\r\n1,\"x, \"\"y\"\"\"\r\n,true\r\n");
    }
}

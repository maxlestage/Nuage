//! The data workspace: the tables of an application, opened with one of its
//! tokens (not the management token), as a database tool shows them: a
//! navigator, grids to read and change rows, the structure and the DDL of a
//! table, a SQL editor.
//!
//! This module holds what the workspace knows and the SQL it writes, without
//! a window: [`ui`] draws it. Every statement it writes takes its values as
//! parameters (`?`), never spliced into the text; names are quoted.

pub mod ui;

use serde::Deserialize;
use serde_json::Value as Json;

/// A table, as `GET /v1/tables` describes it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct TableDesc {
    pub name: String,
    pub rows: i64,
    pub bytes: i64,
    /// The column of its primary key (every table has one: `rowid` when none was declared).
    #[serde(rename = "primaryKey")]
    pub primary_key: Option<String>,
    /// Its stored columns, in order.
    pub columns: Vec<ColumnDesc>,
    pub indexes: Vec<IndexDesc>,
}

/// A column of a table.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ColumnDesc {
    pub name: String,
    /// `bool`, `smallint`, `int`, `bigint`, `real`, `double`, `text`, `bytes`,
    /// `uuid`, `timestamp`, `timestamptz`, `date`, `time`, `json`.
    #[serde(rename = "type")]
    pub kind: String,
    pub nullable: bool,
    #[serde(rename = "primaryKey")]
    pub primary_key: bool,
    #[serde(rename = "autoIncrement")]
    pub auto_increment: bool,
    pub unique: bool,
    pub default: Json,
}

/// An index of a table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct IndexDesc {
    /// The name `CREATE INDEX` gave it; `None` for one a model declared.
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub unique: bool,
}

/// What one statement gave, as `POST /v1/sql` answers it (rows as arrays).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct SqlOutcome {
    /// The names of its columns, when it returns rows.
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Json>>,
    /// Rows written, for a statement that writes.
    pub rows_affected: Option<u64>,
    pub last_insert_id: Json,
}

impl SqlOutcome {
    /// It returns rows (a `SELECT`, a `RETURNING`), even none.
    pub fn has_rows(&self) -> bool {
        !self.columns.is_empty()
    }
}

impl TableDesc {
    pub fn column(&self, name: &str) -> Option<&ColumnDesc> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// The position of its primary key among its columns.
    pub fn key_index(&self) -> Option<usize> {
        let key = self.primary_key.as_deref()?;
        self.columns.iter().position(|c| c.name == key)
    }
}

/// `name` as a quoted SQL identifier.
pub fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// How a value is shown in a grid: `NULL` for none, texts as they are, the
/// rest as JSON writes it.
pub fn cell_text(v: &Json) -> String {
    match v {
        Json::Null => "NULL".to_owned(),
        Json::String(s) => s.clone(),
        Json::Bool(b) => b.to_string(),
        Json::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// What is put in the field when a cell is edited: its text, empty for `NULL`.
pub fn edit_text(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        other => cell_text(other),
    }
}

/// Why a typed value does not fit its column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BadValue {
    /// Not a whole number.
    Integer,
    /// Not a number.
    Number,
    /// Not true or false.
    Boolean,
    /// Not JSON.
    Json,
    /// Empty where `NULL` is not allowed.
    Required,
}

/// What `text`, typed in a cell of `column`, sends as a parameter. An empty
/// text is `NULL` (refused where the column requires a value), except in a
/// column of text, where it is an empty text when the column requires one.
pub fn parse_input(text: &str, column: &ColumnDesc) -> Result<Json, BadValue> {
    let t = text.trim();
    let is_text = matches!(column.kind.as_str(), "text" | "uuid" | "bytes");
    if t.is_empty() && !(is_text && !column.nullable) {
        return if column.nullable { Ok(Json::Null) } else { Err(BadValue::Required) };
    }
    if t.eq_ignore_ascii_case("null") && column.nullable && !is_text {
        return Ok(Json::Null);
    }
    match column.kind.as_str() {
        "smallint" | "int" | "bigint" => t.parse::<i64>().map(Json::from).map_err(|_| BadValue::Integer),
        "real" | "double" => {
            let n: f64 = t.replace(',', ".").parse().map_err(|_| BadValue::Number)?;
            serde_json::Number::from_f64(n).map(Json::Number).ok_or(BadValue::Number)
        }
        "bool" => match t.to_ascii_lowercase().as_str() {
            "true" | "t" | "1" | "yes" | "y" | "oui" | "o" | "vrai" | "sí" | "si" | "verdadero" => {
                Ok(Json::Bool(true))
            }
            "false" | "f" | "0" | "no" | "n" | "non" | "faux" | "falso" => Ok(Json::Bool(false)),
            _ => Err(BadValue::Boolean),
        },
        "json" => serde_json::from_str::<Json>(t).map(|j| Json::String(j.to_string())).map_err(|_| BadValue::Json),
        // Text as typed (spaces kept), dates and times as the server reads them.
        _ => Ok(Json::String(if is_text { text.to_owned() } else { t.to_owned() })),
    }
}

/// A page of a table, sorted and filtered: `filter` is the SQL condition the
/// person typed (as in a database tool), `order` a column and descending.
pub fn select_page(table: &TableDesc, filter: &str, order: Option<(&str, bool)>, limit: u64, offset: u64) -> String {
    let mut sql = format!("SELECT * FROM {}", ident(&table.name));
    let filter = filter.trim().trim_end_matches(';').trim();
    if !filter.is_empty() {
        sql.push_str(&format!(" WHERE {filter}"));
    }
    let by = order.map(|(c, desc)| (c.to_owned(), desc)).or_else(|| table.primary_key.clone().map(|k| (k, false)));
    if let Some((column, desc)) = by {
        sql.push_str(&format!(" ORDER BY {}{}", ident(&column), if desc { " DESC" } else { "" }));
    }
    sql.push_str(&format!(" LIMIT {limit} OFFSET {offset}"));
    sql
}

/// How many rows the filter keeps.
pub fn count_rows(table: &TableDesc, filter: &str) -> String {
    let filter = filter.trim().trim_end_matches(';').trim();
    let mut sql = format!("SELECT count(*) FROM {}", ident(&table.name));
    if !filter.is_empty() {
        sql.push_str(&format!(" WHERE {filter}"));
    }
    sql
}

/// `UPDATE` of the row whose key is `key`: one `?` per changed column, then the key.
pub fn update_row(table: &TableDesc, key: &Json, changes: &[(String, Json)]) -> Option<(String, Vec<Json>)> {
    let pk = table.primary_key.as_deref()?;
    if changes.is_empty() {
        return None;
    }
    let sets: Vec<String> = changes.iter().map(|(c, _)| format!("{} = ?", ident(c))).collect();
    let mut params: Vec<Json> = changes.iter().map(|(_, v)| v.clone()).collect();
    params.push(key.clone());
    Some((format!("UPDATE {} SET {} WHERE {} = ?", ident(&table.name), sets.join(", "), ident(pk)), params))
}

/// `INSERT` of a row: the columns given, the others take their default.
pub fn insert_row(table: &TableDesc, values: &[(String, Json)]) -> (String, Vec<Json>) {
    if values.is_empty() {
        return (format!("INSERT INTO {} DEFAULT VALUES", ident(&table.name)), Vec::new());
    }
    let names: Vec<String> = values.iter().map(|(c, _)| ident(c)).collect();
    let marks = vec!["?"; values.len()].join(", ");
    (
        format!("INSERT INTO {} ({}) VALUES ({marks})", ident(&table.name), names.join(", ")),
        values.iter().map(|(_, v)| v.clone()).collect(),
    )
}

/// `DELETE` of the row whose key is `key`.
pub fn delete_row(table: &TableDesc, key: &Json) -> Option<(String, Vec<Json>)> {
    let pk = table.primary_key.as_deref()?;
    Some((format!("DELETE FROM {} WHERE {} = ?", ident(&table.name), ident(pk)), vec![key.clone()]))
}

/// The SQL type of a column's type.
pub fn sql_type(column: &ColumnDesc) -> &'static str {
    match (column.kind.as_str(), column.auto_increment) {
        ("int" | "smallint", true) => "SERIAL",
        ("bigint", true) => "BIGSERIAL",
        ("bool", _) => "BOOLEAN",
        ("smallint", _) => "SMALLINT",
        ("int", _) => "INTEGER",
        ("bigint", _) => "BIGINT",
        ("real", _) => "REAL",
        ("double", _) => "DOUBLE PRECISION",
        ("bytes", _) => "BYTEA",
        ("uuid", _) => "UUID",
        ("timestamp", _) => "TIMESTAMP",
        ("timestamptz", _) => "TIMESTAMPTZ",
        ("date", _) => "DATE",
        ("time", _) => "TIME",
        ("json", _) => "JSON",
        _ => "TEXT",
    }
}

/// A column's default, as SQL: a function call (`now()`) as it is, a text quoted.
fn default_sql(v: &Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) if s.ends_with("()") || s.eq_ignore_ascii_case("current_timestamp") => Some(s.clone()),
        Json::String(s) if s.starts_with('\'') => Some(s.clone()),
        Json::String(s) => Some(format!("'{}'", s.replace('\'', "''"))),
        Json::Bool(b) => Some(if *b { "TRUE" } else { "FALSE" }.to_owned()),
        other => Some(other.to_string()),
    }
}

/// The `CREATE TABLE` (and `CREATE INDEX`) that makes the table again.
pub fn ddl(table: &TableDesc) -> String {
    let mut lines: Vec<String> = table
        .columns
        .iter()
        .map(|c| {
            let mut line = format!("  {} {}", ident(&c.name), sql_type(c));
            if c.primary_key {
                line.push_str(" PRIMARY KEY");
            } else if !c.nullable {
                line.push_str(" NOT NULL");
            }
            if c.unique && !c.primary_key {
                line.push_str(" UNIQUE");
            }
            if let Some(d) = default_sql(&c.default).filter(|_| !c.auto_increment) {
                line.push_str(&format!(" DEFAULT {d}"));
            }
            line
        })
        .collect();
    // Unique indexes of several columns, unnamed (a model's): a table constraint.
    for i in table.indexes.iter().filter(|i| i.name.is_none() && i.unique && i.columns.len() > 1) {
        lines.push(format!("  UNIQUE ({})", i.columns.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", ")));
    }
    let mut out = format!("CREATE TABLE {} (\n{}\n);", ident(&table.name), lines.join(",\n"));
    for i in &table.indexes {
        let single_unique = i.unique && i.columns.len() == 1;
        let declared = i.name.is_none() && (single_unique || i.unique);
        let columns = i.columns.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", ");
        match &i.name {
            Some(name) => out.push_str(&format!(
                "\nCREATE {}INDEX {} ON {} ({columns});",
                if i.unique { "UNIQUE " } else { "" },
                ident(name),
                ident(&table.name)
            )),
            // An index a model declared on one column (`#[memoire(index)]`).
            None if !declared => {
                let name = format!("{}_{}_idx", table.name, i.columns.join("_"));
                out.push_str(&format!("\nCREATE INDEX {} ON {} ({columns});", ident(&name), ident(&table.name)));
            }
            None => {}
        }
    }
    out
}

/// The statement changes something: the SQL editor asks before running it.
pub fn writes(sql: &str) -> bool {
    sql.split(';').any(|statement| {
        let words: String =
            statement.lines().map(|l| l.split("--").next().unwrap_or_default()).collect::<Vec<_>>().join(" ");
        let first = words.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
        !first.is_empty()
            && !matches!(first.as_str(), "select" | "with" | "explain" | "values" | "(" | "begin" | "commit")
    })
}

/// Rows as CSV (RFC 4180): a header line, then one line per row.
pub fn to_csv(columns: &[String], rows: &[Vec<Json>]) -> String {
    fn field(text: &str) -> String {
        if text.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_owned()
        }
    }
    let mut out = columns.iter().map(|c| field(c)).collect::<Vec<_>>().join(",");
    out.push_str("\r\n");
    for row in rows {
        let line: Vec<String> =
            row.iter().map(|v| if v.is_null() { String::new() } else { field(&cell_text(v)) }).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

/// Rows as a JSON array of objects.
pub fn to_json(columns: &[String], rows: &[Vec<Json>]) -> String {
    let list: Vec<Json> =
        rows.iter().map(|row| Json::Object(columns.iter().cloned().zip(row.iter().cloned()).collect())).collect();
    serde_json::to_string_pretty(&Json::Array(list)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use serde_json::json;

    fn items() -> TableDesc {
        serde_json::from_value(json!({
            "name": "items", "rows": 2, "bytes": 10, "primaryKey": "id",
            "columns": [
                {"name": "id", "type": "bigint", "nullable": false, "primaryKey": true, "autoIncrement": true},
                {"name": "sku", "type": "text", "nullable": false, "unique": true},
                {"name": "price", "type": "double", "nullable": true, "default": 0},
                {"name": "on", "type": "bool", "nullable": true},
                {"name": "at", "type": "timestamptz", "nullable": true, "default": "now()"},
                {"name": "meta", "type": "json", "nullable": true}
            ],
            "indexes": [
                {"name": null, "columns": ["sku"], "unique": true},
                {"name": "items_price", "columns": ["price"], "unique": false}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn statements() {
        let t = items();
        assert_eq!(select_page(&t, "", None, 100, 0), r#"SELECT * FROM "items" ORDER BY "id" LIMIT 100 OFFSET 0"#);
        assert_eq!(
            select_page(&t, " price > 1; ", Some(("sku", true)), 50, 100),
            r#"SELECT * FROM "items" WHERE price > 1 ORDER BY "sku" DESC LIMIT 50 OFFSET 100"#
        );
        assert_eq!(count_rows(&t, "on"), r#"SELECT count(*) FROM "items" WHERE on"#);
        let (sql, params) =
            update_row(&t, &json!(7), &[("sku".into(), json!("a\"b")), ("price".into(), Json::Null)]).unwrap();
        assert_eq!(sql, r#"UPDATE "items" SET "sku" = ?, "price" = ? WHERE "id" = ?"#);
        assert_eq!(params, vec![json!("a\"b"), Json::Null, json!(7)]);
        assert!(update_row(&t, &json!(7), &[]).is_none());
        assert_eq!(insert_row(&t, &[]).0, r#"INSERT INTO "items" DEFAULT VALUES"#);
        let (sql, params) = insert_row(&t, &[("sku".into(), json!("x")), ("price".into(), json!(2.5))]);
        assert_eq!((sql.as_str(), params.len()), (r#"INSERT INTO "items" ("sku", "price") VALUES (?, ?)"#, 2));
        assert_eq!(delete_row(&t, &json!(3)).unwrap().0, r#"DELETE FROM "items" WHERE "id" = ?"#);
        assert_eq!(ident(r#"a"b"#), r#""a""b""#);
    }

    #[test]
    fn values_typed_in_cells() {
        let t = items();
        let col = |n: &str| t.column(n).unwrap().clone();
        assert_eq!(parse_input("42", &col("id")), Ok(json!(42)));
        assert_eq!(parse_input("4.2", &col("id")), Err(BadValue::Integer));
        assert_eq!(parse_input("3,5", &col("price")), Ok(json!(3.5)));
        assert_eq!(parse_input("", &col("price")), Ok(Json::Null));
        assert_eq!(parse_input("null", &col("price")), Ok(Json::Null));
        assert_eq!(parse_input("abc", &col("price")), Err(BadValue::Number));
        assert_eq!(parse_input("oui", &col("on")), Ok(json!(true)));
        assert_eq!(parse_input("peut-être", &col("on")), Err(BadValue::Boolean));
        // A required text: empty is an empty text; spaces are kept.
        assert_eq!(parse_input("", &col("sku")), Ok(json!("")));
        assert_eq!(parse_input(" a ", &col("sku")), Ok(json!(" a ")));
        assert_eq!(parse_input("null", &col("sku")), Ok(json!("null")), "a text named null is a text");
        assert_eq!(parse_input("{\"a\": 1}", &col("meta")), Ok(json!("{\"a\":1}")));
        assert_eq!(parse_input("{", &col("meta")), Err(BadValue::Json));
        let required = ColumnDesc { kind: "int".into(), nullable: false, ..ColumnDesc::default() };
        assert_eq!(parse_input(" ", &required), Err(BadValue::Required));
        assert_eq!(cell_text(&Json::Null), "NULL");
        assert_eq!(edit_text(&Json::Null), "");
        assert_eq!(cell_text(&json!({"a": [1]})), r#"{"a":[1]}"#);
    }

    #[test]
    fn ddl_of_a_table() {
        let ddl = ddl(&items());
        assert!(ddl.starts_with("CREATE TABLE \"items\" (\n  \"id\" BIGSERIAL PRIMARY KEY,\n"), "{ddl}");
        assert!(ddl.contains("\"sku\" TEXT NOT NULL UNIQUE"), "{ddl}");
        assert!(ddl.contains("\"price\" DOUBLE PRECISION DEFAULT 0"), "{ddl}");
        assert!(ddl.contains("\"at\" TIMESTAMPTZ DEFAULT now()"), "{ddl}");
        assert!(ddl.contains("CREATE INDEX \"items_price\" ON \"items\" (\"price\");"), "{ddl}");
    }

    #[test]
    fn what_writes() {
        for sql in [
            "SELECT 1",
            "  select * from t",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "EXPLAIN SELECT 1",
            "-- note\nSELECT 1",
        ] {
            assert!(!writes(sql), "{sql}");
        }
        for sql in [
            "UPDATE t SET a = 1",
            "delete from t",
            "SELECT 1; DROP TABLE t",
            "insert into t values (1)",
            "CREATE TABLE t (a INT)",
        ] {
            assert!(writes(sql), "{sql}");
        }
    }

    #[test]
    fn exports() {
        let cols = vec!["a".to_owned(), "b".to_owned()];
        let rows = vec![vec![json!(1), json!("x,\"y\"")], vec![Json::Null, json!(true)]];
        assert_eq!(to_csv(&cols, &rows), "a,b\r\n1,\"x,\"\"y\"\"\"\r\n,true\r\n");
        let j: Json = serde_json::from_str(&to_json(&cols, &rows)).unwrap();
        assert_eq!(j, json!([{"a": 1, "b": "x,\"y\""}, {"a": null, "b": true}]));
    }
}

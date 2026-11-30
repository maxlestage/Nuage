//! The content of an application, in its panel of the dashboard: its tables (searched by
//! name), then a table's rows page by page, a row whole, and the table's structure. Read
//! only, from `GET /api/browse/<app>` and `GET /api/browse/<app>/<table>?page=N`, with the
//! session that opened the dashboard.

use active::prelude::*;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::i18n::{Texts, fill};
use crate::icons::{Icon, icon};
use crate::status;

/// A column of a table, as `/api/browse/<app>` describes it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default = "yes")]
    pub nullable: bool,
    #[serde(rename = "primaryKey", default)]
    pub primary_key: bool,
    #[serde(default)]
    pub unique: bool,
}

fn yes() -> bool {
    true
}

/// An index of a table.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Index {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub unique: bool,
}

/// A table of the application.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Table {
    pub name: String,
    #[serde(default)]
    pub rows: u64,
    #[serde(default)]
    pub columns: Vec<Column>,
    #[serde(default)]
    pub indexes: Vec<Index>,
}

/// The answer of `GET /api/browse/<app>`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Tables {
    pub tables: Vec<Table>,
}

/// A page of rows.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Page {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Json>>,
    #[serde(default)]
    pub page: u64,
    #[serde(rename = "pageSize", default = "page_size")]
    pub page_size: u64,
    #[serde(default)]
    pub total: u64,
}

fn page_size() -> u64 {
    50
}

impl Page {
    /// How many pages the table has (one, when empty).
    pub fn pages(&self) -> u64 {
        self.total.div_ceil(self.page_size.max(1)).max(1)
    }

    /// The number of the first row shown and of the last, from 1.
    pub fn range(&self) -> (u64, u64) {
        let first = self.page * self.page_size;
        (first + 1, first + self.rows.len() as u64)
    }
}

/// Something read from the server.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Load<T> {
    #[default]
    Idle,
    Loading,
    Ready(T),
    /// No session (it ended), or one that may not read this application.
    Denied,
    Failed(String),
}

/// What a table shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Rows,
    Structure,
}

/// The state of the explorer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Explorer {
    /// The application whose content is shown.
    pub app: String,
    pub tables: Load<Vec<Table>>,
    /// The table open, if any.
    pub table: Option<String>,
    pub view: View,
    pub page: u64,
    pub rows: Load<Page>,
    /// The row shown whole, by its place in the page.
    pub row: Option<usize>,
}

/// A value as text: `None` for NULL; JSON objects and arrays compact.
pub fn cell_text(v: &Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// `text` cut at `max` characters, with an ellipsis, on one line.
pub fn short(text: &str, max: usize) -> String {
    let line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if line.chars().count() <= max {
        return line;
    }
    let mut out: String = line.chars().take(max).collect();
    out.push('…');
    out
}

/// The tables whose name has `search` in it, whatever the case.
pub fn matching<'a>(tables: &'a [Table], search: &str) -> Vec<&'a Table> {
    let search = search.trim().to_lowercase();
    tables.iter().filter(|t| search.is_empty() || t.name.to_lowercase().contains(&search)).collect()
}

/// The message of an error answer of the server, or the body.
pub fn error_message(body: &str) -> String {
    serde_json::from_str::<Json>(body)
        .ok()
        .and_then(|j| j.get("error").and_then(|e| e.get("message")).and_then(Json::as_str).map(str::to_owned))
        .unwrap_or_else(|| short(body, 200))
}

/// Shows the content of `app`, read again.
pub fn open_app(ex: State<Explorer>, app: String) {
    ex.set(Explorer { app: app.clone(), tables: Load::Loading, ..Explorer::default() });
    load_tables(ex, app);
}

/// Opens `table` on its first page.
pub fn open_table(ex: State<Explorer>, table: String) {
    ex.update(|e| {
        e.table = Some(table.clone());
        e.view = View::Rows;
        e.page = 0;
        e.row = None;
        e.rows = Load::Loading;
    });
    to_top();
    load_rows(ex);
}

/// Goes to page `page` of the open table.
pub fn go_to_page(ex: State<Explorer>, page: u64) {
    ex.update(|e| {
        e.page = page;
        e.row = None;
        e.rows = Load::Loading;
    });
    to_top();
    load_rows(ex);
}

fn back_to_tables(ex: State<Explorer>) {
    ex.update(|e| {
        e.table = None;
        e.row = None;
        e.rows = Load::Idle;
    });
    to_top();
}

fn show_row(ex: State<Explorer>, row: Option<usize>) {
    ex.update(|e| e.row = row);
    to_top();
}

/// The panel scrolled back to its top (a new page, a row).
fn to_top() {
    #[cfg(target_arch = "wasm32")]
    if let Ok(Some(el)) = crate::client::document().query_selector(".sheet-body") {
        el.set_scroll_top(0);
    }
}

#[cfg(target_arch = "wasm32")]
fn encode(s: &str) -> String {
    String::from(js_sys::encode_uri_component(s))
}

#[cfg(target_arch = "wasm32")]
fn load_tables(ex: State<Explorer>, app: String) {
    wasm_bindgen_futures::spawn_local(async move {
        let answer = crate::client::live::get(&format!("/api/browse/{}", encode(&app))).await;
        let load = match answer {
            Ok((200, body)) => match serde_json::from_str::<Tables>(&body) {
                Ok(t) => Load::Ready(t.tables),
                Err(e) => Load::Failed(e.to_string()),
            },
            Ok((401 | 403, _)) => Load::Denied,
            Ok((_, body)) => Load::Failed(error_message(&body)),
            Err(()) => Load::Failed(String::new()),
        };
        ex.update(|e| {
            if e.app == app {
                e.tables = load;
            }
        });
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn load_tables(_ex: State<Explorer>, _app: String) {}

#[cfg(target_arch = "wasm32")]
fn load_rows(ex: State<Explorer>) {
    let (app, table, page) = ex.with(|e| (e.app.clone(), e.table.clone(), e.page));
    let Some(table) = table else { return };
    wasm_bindgen_futures::spawn_local(async move {
        let url = format!("/api/browse/{}/{}?page={page}", encode(&app), encode(&table));
        let load = match crate::client::live::get(&url).await {
            Ok((200, body)) => match serde_json::from_str::<Page>(&body) {
                Ok(p) => Load::Ready(p),
                Err(e) => Load::Failed(e.to_string()),
            },
            Ok((401 | 403, _)) => Load::Denied,
            Ok((_, body)) => Load::Failed(error_message(&body)),
            Err(()) => Load::Failed(String::new()),
        };
        // Only if it is still what is asked for.
        ex.update(|e| {
            if e.app == app && e.table.as_deref() == Some(table.as_str()) && e.page == page {
                e.rows = load;
            }
        });
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn load_rows(_ex: State<Explorer>) {}

fn muted(text: &str) -> Node {
    p().class("muted explore-note").text(text.to_string()).into()
}

fn failed(tx: &'static Texts, message: &str, retry: impl Fn() + 'static) -> Node {
    div()
        .class("explore-failed")
        .child(p().class("explore-note").text(format!("{} {}", tx.ex_failed, message).trim().to_string()))
        .child(
            button().attr("type", "button").class("btn btn-ghost btn-sm").text(tx.ex_retry).on_click(move |_| retry()),
        )
        .into()
}

fn denied(tx: &'static Texts, login: &str) -> Node {
    div()
        .class("explore-failed")
        .child(p().class("explore-note").text(tx.ex_login))
        .child(a().class("btn btn-primary btn-sm").href(login.to_string()).text(tx.login_button))
        .into()
}

/// The explorer: a search field (kept across renders, so typing keeps the focus) and
/// what is shown.
pub fn explorer(tx: &'static Texts, ex: State<Explorer>, search: State<String>, login: String) -> Node {
    let listing = move || ex.with(|e| e.table.is_none() && matches!(&e.tables, Load::Ready(t) if t.len() > 6));
    div()
        .class("explore")
        .child(
            input()
                .attr("type", "search")
                .class("explore-search")
                .attr("placeholder", tx.ex_search)
                .attr("aria-label", tx.ex_search)
                .attr("autocomplete", "off")
                .attr("spellcheck", "false")
                .bool_attr("hidden", move || !listing())
                .bind_value(search),
        )
        .child(div().class("explore-body").children_dyn(move || {
            let query = search.get();
            ex.with(|e| match &e.table {
                None => tables_view(tx, ex, e, &query, &login),
                Some(name) => table_view(tx, ex, e, name, &login),
            })
        }))
        .into()
}

fn tables_view(tx: &'static Texts, ex: State<Explorer>, e: &Explorer, search: &str, login: &str) -> Vec<Node> {
    let app = e.app.clone();
    match &e.tables {
        Load::Idle | Load::Loading => vec![muted(tx.ex_loading)],
        Load::Denied => vec![denied(tx, login)],
        Load::Failed(m) => vec![failed(tx, m, move || open_app(ex, app.clone()))],
        Load::Ready(tables) if tables.is_empty() => vec![muted(tx.ex_no_tables)],
        Load::Ready(tables) => {
            let shown = matching(tables, search);
            let mut out = vec![p().class("muted explore-count").text(fill(tx.ex_tables_count, tables.len())).into()];
            if shown.is_empty() {
                out.push(muted(tx.ex_no_match));
                return out;
            }
            out.push(
                ul().class("explore-tables")
                    .children(
                        shown
                            .into_iter()
                            .map(|t| {
                                let name = t.name.clone();
                                li().child(
                                    button()
                                        .attr("type", "button")
                                        .class("explore-table")
                                        .child(span().class("mono explore-table-name").text(t.name.clone()))
                                        .child(span().class("muted explore-table-rows").text(format!(
                                            "{} {}",
                                            status::group(t.rows),
                                            tx.ex_rows_unit
                                        )))
                                        .child(icon(Icon::ArrowRight))
                                        .on_click(move |_| open_table(ex, name.clone())),
                                )
                                .into()
                            })
                            .collect::<Vec<Node>>(),
                    )
                    .into(),
            );
            out.push(p().class("sheet-help").text(tx.ex_read_only).into());
            out
        }
    }
}

fn table_view(tx: &'static Texts, ex: State<Explorer>, e: &Explorer, name: &str, login: &str) -> Vec<Node> {
    let desc = match &e.tables {
        Load::Ready(t) => t.iter().find(|t| t.name == name).cloned(),
        _ => None,
    };
    let tab = |label: &'static str, view: View| -> Node {
        button()
            .attr("type", "button")
            .class("chip")
            .class_if("is-active", move || ex.with(|e| e.view == view))
            .attr("aria-pressed", if e.view == view { "true" } else { "false" })
            .text(label)
            .on_click(move |_| ex.update(|e| e.view = view))
            .into()
    };
    let mut out: Vec<Node> = vec![
        div()
            .class("explore-head")
            .child(
                button()
                    .attr("type", "button")
                    .class("btn btn-ghost btn-sm explore-back")
                    .child(span().attr("aria-hidden", "true").text("← "))
                    .text(tx.ex_back)
                    .on_click(move |_| back_to_tables(ex)),
            )
            .child(h3().class("explore-title mono").text(name.to_string()))
            .into(),
        div()
            .class("chips")
            .attr("role", "group")
            .child(tab(tx.ex_rows, View::Rows))
            .child(tab(tx.ex_structure, View::Structure))
            .into(),
    ];
    match e.view {
        View::Structure => out.extend(structure(tx, desc.as_ref())),
        View::Rows => out.extend(rows_view(tx, ex, e, login)),
    }
    out
}

fn structure(tx: &'static Texts, desc: Option<&Table>) -> Vec<Node> {
    let Some(t) = desc else { return vec![muted(tx.ex_loading)] };
    let head = el("tr").children(
        [tx.ex_column, tx.ex_type, tx.ex_key]
            .iter()
            .map(|h| el("th").text(h.to_string()).into())
            .collect::<Vec<Node>>(),
    );
    let body: Vec<Node> = t
        .columns
        .iter()
        .map(|c| {
            let mut key = Vec::new();
            if c.primary_key {
                key.push(tx.ex_primary);
            } else if c.unique {
                key.push(tx.ex_unique);
            }
            if !c.nullable && !c.primary_key {
                key.push(tx.ex_required);
            }
            el("tr")
                .child(el("td").class("mono").text(c.name.clone()))
                .child(el("td").class("mono muted").text(c.kind.clone()))
                .child(el("td").text(key.join(" · ")))
                .into()
        })
        .collect();
    let mut out = vec![
        div()
            .class("sheet-table-wrap")
            .child(el("table").class("sheet-table").child(el("thead").child(head)).child(el("tbody").children(body)))
            .into(),
    ];
    if !t.indexes.is_empty() {
        out.push(h3().class("sheet-h3").text(tx.ex_indexes).into());
        out.push(
            ul().class("explore-indexes")
                .children(
                    t.indexes
                        .iter()
                        .map(|i| {
                            let mut text = format!("{} ({})", i.name.clone().unwrap_or_default(), i.columns.join(", "));
                            if i.unique {
                                text.push_str(&format!(" · {}", tx.ex_unique));
                            }
                            li().class("mono").text(text.trim().to_string()).into()
                        })
                        .collect::<Vec<Node>>(),
                )
                .into(),
        );
    }
    out
}

fn rows_view(tx: &'static Texts, ex: State<Explorer>, e: &Explorer, login: &str) -> Vec<Node> {
    let page = match &e.rows {
        Load::Idle | Load::Loading => return vec![muted(tx.ex_loading)],
        Load::Denied => return vec![denied(tx, login)],
        Load::Failed(m) => {
            let at = e.page;
            return vec![failed(tx, m, move || go_to_page(ex, at))];
        }
        Load::Ready(p) => p,
    };
    if page.rows.is_empty() && page.page == 0 {
        return vec![muted(tx.ex_empty_table)];
    }
    if let Some(i) = e.row.filter(|i| *i < page.rows.len()) {
        return one_row(tx, ex, page, i);
    }
    let head = el("tr")
        .children(page.columns.iter().map(|c| el("th").class("mono").text(c.clone()).into()).collect::<Vec<Node>>());
    let body: Vec<Node> = page
        .rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            el("tr")
                .class("explore-row")
                .attr("tabindex", "0")
                .attr("role", "button")
                .children(
                    row.iter()
                        .map(|v| match cell_text(v) {
                            Some(t) => el("td").text(short(&t, 60)).into(),
                            None => el("td").class("is-null").text("NULL").into(),
                        })
                        .collect::<Vec<Node>>(),
                )
                .on_click(move |_| show_row(ex, Some(i)))
                .on("keydown", move |ev| {
                    if ev.key() == "Enter" || ev.key() == " " {
                        ev.prevent_default();
                        show_row(ex, Some(i));
                    }
                })
                .into()
        })
        .collect();
    vec![
        pager(tx, ex, page),
        p().class("muted explore-note").text(tx.ex_tap_row).into(),
        div()
            .class("sheet-table-wrap")
            .child(
                el("table")
                    .class("sheet-table explore-grid")
                    .child(el("thead").child(head))
                    .child(el("tbody").children(body)),
            )
            .into(),
        pager(tx, ex, page),
    ]
}

fn pager(tx: &'static Texts, ex: State<Explorer>, page: &Page) -> Node {
    let (first, last) = page.range();
    let (at, pages) = (page.page, page.pages());
    let range = if page.rows.is_empty() {
        format!("{} {} {}", status::group(page.total), tx.ex_rows_unit, "")
    } else {
        format!(
            "{}–{} {} {} {}",
            status::group(first),
            status::group(last),
            tx.ex_of,
            status::group(page.total),
            tx.ex_rows_unit
        )
    };
    div()
        .class("explore-pager")
        .child(
            button()
                .attr("type", "button")
                .class("btn btn-ghost btn-sm")
                .bool_attr("disabled", move || at == 0)
                .text(format!("‹ {}", tx.ex_prev))
                .on_click(move |_| {
                    if at > 0 {
                        go_to_page(ex, at - 1)
                    }
                }),
        )
        .child(
            span()
                .class("explore-pager-text")
                .child(strong().text(format!("{} {} {} {}", tx.ex_page, at + 1, tx.ex_of, pages)))
                .child(span().class("muted").text(range.trim().to_string())),
        )
        .child(
            button()
                .attr("type", "button")
                .class("btn btn-ghost btn-sm")
                .bool_attr("disabled", move || at + 1 >= pages)
                .text(format!("{} ›", tx.ex_next))
                .on_click(move |_| {
                    if at + 1 < pages {
                        go_to_page(ex, at + 1)
                    }
                }),
        )
        .into()
}

fn one_row(tx: &'static Texts, ex: State<Explorer>, page: &Page, i: usize) -> Vec<Node> {
    let number = page.page * page.page_size + i as u64 + 1;
    let row = page.rows.get(i).cloned().unwrap_or_default();
    let count = page.rows.len();
    let fields: Vec<Node> = page
        .columns
        .iter()
        .zip(row.iter())
        .map(|(c, v)| {
            let value = match cell_text(v) {
                Some(t) => dd().class("explore-value").text(t),
                None => dd().class("explore-value is-null").text("NULL"),
            };
            div().child(dt().class("mono").text(c.clone())).child(value).into()
        })
        .collect();
    vec![
        div()
            .class("explore-head")
            .child(
                button()
                    .attr("type", "button")
                    .class("btn btn-ghost btn-sm explore-back")
                    .child(span().attr("aria-hidden", "true").text("← "))
                    .text(tx.ex_back_rows)
                    .on_click(move |_| show_row(ex, None)),
            )
            .child(h3().class("explore-title").text(format!("{} {}", tx.ex_row, status::group(number))))
            .into(),
        dl().class("facts sheet-facts explore-fields").children(fields).into(),
        div()
            .class("explore-pager")
            .child(
                button()
                    .attr("type", "button")
                    .class("btn btn-ghost btn-sm")
                    .bool_attr("disabled", move || i == 0)
                    .text(format!("‹ {}", tx.ex_prev_row))
                    .on_click(move |_| {
                        if i > 0 {
                            show_row(ex, Some(i - 1))
                        }
                    }),
            )
            .child(
                button()
                    .attr("type", "button")
                    .class("btn btn-ghost btn-sm")
                    .bool_attr("disabled", move || i + 1 >= count)
                    .text(format!("{} ›", tx.ex_next_row))
                    .on_click(move |_| {
                        if i + 1 < count {
                            show_row(ex, Some(i + 1))
                        }
                    }),
            )
            .into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_answers() {
        let t: Tables = serde_json::from_value(json!({"application": "shop", "tables": [{
            "name": "items", "rows": 3, "bytes": 10, "primaryKey": "id",
            "columns": [{"name": "id", "type": "bigint", "nullable": false, "primaryKey": true, "autoIncrement": true, "unique": false, "default": null}],
            "indexes": [{"name": null, "columns": ["sku"], "unique": true}]
        }]}))
        .unwrap();
        let items = &t.tables[0];
        assert_eq!((items.name.as_str(), items.rows), ("items", 3));
        assert!(items.columns[0].primary_key && !items.columns[0].nullable);
        assert_eq!(items.indexes[0].columns, ["sku"]);
        let p: Page = serde_json::from_value(json!({
            "table": "items", "columns": ["id", "sku"], "rows": [[51, "a"], [52, null]],
            "page": 1, "pageSize": 50, "total": 120
        }))
        .unwrap();
        assert_eq!((p.pages(), p.range()), (3, (51, 52)));
        let empty = Page { page_size: 50, ..Page::default() };
        assert_eq!((empty.pages(), empty.range()), (1, (1, 0)));
    }

    #[test]
    fn values_as_text() {
        assert_eq!(cell_text(&Json::Null), None);
        assert_eq!(cell_text(&json!("é")).as_deref(), Some("é"));
        assert_eq!(cell_text(&json!(1.5)).as_deref(), Some("1.5"));
        assert_eq!(cell_text(&json!({"a": [1]})).as_deref(), Some(r#"{"a":[1]}"#));
        assert_eq!(short("abcdef", 3), "abc…");
        assert_eq!(short("a\nb", 10), "a b");
        assert_eq!(short("ééé", 3), "ééé");
    }

    #[test]
    fn searches_and_errors() {
        let tables: Vec<Table> = ["users", "Orders", "user_tokens"]
            .iter()
            .map(|n| Table { name: (*n).into(), ..Table::default() })
            .collect();
        let names = |s: &str| matching(&tables, s).iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(" USER "), ["users", "user_tokens"]);
        assert_eq!(names("order"), ["Orders"]);
        assert_eq!(names("").len(), 3);
        assert_eq!(error_message(r#"{"error":{"kind":"x","message":"no such table"}}"#), "no such table");
        assert_eq!(error_message("Bad gateway"), "Bad gateway");
    }

    #[test]
    fn renders_on_the_server() {
        let ex = use_state(Explorer {
            app: "shop".into(),
            tables: Load::Ready(vec![Table { name: "items".into(), rows: 1411, ..Table::default() }]),
            ..Explorer::default()
        });
        let html = explorer(&crate::i18n::FR, ex, use_state(String::new()), "/admin".into()).render();
        assert!(html.contains("items") && html.contains("1\u{202f}411 lignes"), "{html}");
        ex.update(|e| {
            e.table = Some("items".into());
            e.rows = Load::Ready(Page {
                columns: vec!["id".into(), "note".into()],
                rows: vec![vec![json!(1), Json::Null]],
                page: 0,
                page_size: 50,
                total: 1,
            });
        });
        let html = explorer(&crate::i18n::FR, ex, use_state(String::new()), "/admin".into()).render();
        assert!(html.contains("Page 1 sur 1") && html.contains("NULL") && html.contains("Toutes les tables"), "{html}");
    }
}

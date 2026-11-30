//! `/api/browse/*`: what the live dashboard (`/app`) shows of an application's
//! data, read only. `GET /api/browse/<app>` lists its tables (as
//! `GET /v1/tables`); `GET /api/browse/<app>/<table>?page=N&size=M` gives a page
//! of a table's rows, in the order of its primary key.
//!
//! Who may read is who may see the application on the dashboard: a console
//! session or the management token, any application; an application's token,
//! its own.

use std::sync::Arc;

use hyper::body::Incoming;
use hyper::{Method, Request, Response};
use memoire_orm::ast::SelectAst;
use memoire_orm::{Order, Query};
use serde_json::{Value as Json, json};

use super::apps::App;
use super::limits::unblocked;
use super::status::{View, access};
use super::{HttpBody, State, error_response, json_response, unauthorized};
use crate::embedded::Embedded;

/// Rows of a page, when the request names no size.
pub(crate) const PAGE_SIZE: u64 = 50;
/// The most rows of a page.
pub(crate) const MAX_PAGE_SIZE: u64 = 200;

fn refused(status: u16, kind: &str, message: &str) -> Response<HttpBody> {
    json_response(status, &json!({ "error": { "kind": kind, "message": message } }))
}

/// `%XX` decoded (a table name in a path).
fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A number of the query string.
fn number(req: &Request<Incoming>, name: &str) -> Option<u64> {
    req.uri()
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
        .and_then(|(_, v)| v.parse().ok())
}

pub(crate) async fn route(state: &Arc<State>, req: Request<Incoming>, path: &str) -> Response<HttpBody> {
    if req.method() != Method::GET {
        return refused(405, "method_not_allowed", "the data of the dashboard is read with GET");
    }
    let Some(view) = access(state, &req) else {
        return unauthorized("the data needs a console session, the management token or the application's token");
    };
    let parts: Vec<String> =
        path.trim_start_matches("/api/browse").split('/').filter(|p| !p.is_empty()).map(decode).collect();
    let (name, table) = match parts.as_slice() {
        [name] => (name.clone(), None),
        [name, table] => (name.clone(), Some(table.clone())),
        _ => return refused(404, "not_found", "use /api/browse/<application> or /api/browse/<application>/<table>"),
    };
    let app: Arc<App> = match &view {
        View::All => match state.apps.get(&name) {
            Some(app) => app,
            None => return refused(404, "not_found", "no such application"),
        },
        View::App(own) if own.name == name => own.clone(),
        View::App(_) => return refused(403, "forbidden", "this token opens another application"),
        View::Public => {
            return unauthorized("the data needs a console session, the management token or the application's token");
        }
    };
    let page = number(&req, "page").unwrap_or(0);
    let size = number(&req, "size").unwrap_or(PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let state = state.clone();
    let answer = unblocked(move || match table {
        None => tables(&app),
        Some(table) => rows(&state, &app, &table, page, size),
    })
    .await;
    match answer {
        Ok(Ok(body)) => json_response(200, &body),
        Ok(Err(e)) => error_response(&e),
        Err(e) => error_response(&e),
    }
}

/// `{"application", "tables": [...]}`, each table as `GET /v1/tables` describes it.
fn tables(app: &App) -> crate::Result<Json> {
    let db = Embedded::from_engine(app.engine.clone());
    let list: Vec<Json> = db.tables()?.iter().map(super::table_json).collect();
    Ok(json!({ "application": app.name, "tables": list }))
}

/// `{"table", "columns", "rows", "page", "pageSize", "total"}`: the rows as arrays,
/// in the order of the columns, sorted by the primary key.
fn rows(state: &State, app: &App, name: &str, page: u64, size: u64) -> crate::Result<Json> {
    let db = Embedded::from_engine(app.engine.clone());
    let schema = super::admin::schema_of(state, &db, name)?;
    let total = db.tables()?.iter().find(|t| t.name == name).map_or(0, |t| t.rows.max(0) as u64);
    let mut select = SelectAst::new(schema);
    if let Some(pk) = schema.columns.get(schema.primary_key) {
        select.order = vec![Order {
            expr: memoire_orm::Expr::Column(memoire_orm::ColumnRef {
                table: schema.name,
                name: pk.name,
                index: schema.primary_key,
                kind: pk.kind,
            }),
            desc: false,
            nulls: None,
        }];
    }
    select.limit = Some(size);
    select.offset = Some(page.saturating_mul(size));
    let found = db.fetch_rows(Query::Select(&select))?;
    let columns: Vec<&str> = schema.columns.iter().map(|c| c.name).collect();
    let rows: Vec<Json> =
        found.iter().map(|r| Json::Array(r.iter().map(crate::sql::value_to_json).collect())).collect();
    Ok(json!({
        "table": schema.name,
        "columns": columns,
        "rows": rows,
        "page": page,
        "pageSize": size,
        "total": total,
    }))
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn decodes_names() {
        assert_eq!(decode("order%20items"), "order items");
        assert_eq!(decode("caf%C3%A9"), "café");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("a%zzb"), "a%zzb");
    }
}

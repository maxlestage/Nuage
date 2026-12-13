//! The server end to end: Memoire's client against a local Nuage DB server,
//! the status API, the console and S3 backups.

#![cfg(feature = "server")]
#[path = "common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::HeaderMap;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use memoire_orm::nuage::NuageError;
use memoire_orm::prelude::*;
use memoire_orm::{Query, Value};
use nuage::{Engine, EngineOptions, Server, ServerOptions, SiteResponse};
use tokio::net::{TcpListener, TcpStream};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nuage-server-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn engine(name: &str) -> Arc<Engine> {
    Engine::open(temp_dir(name), EngineOptions { sync: false, ..EngineOptions::default() }).unwrap()
}

fn options() -> ServerOptions {
    ServerOptions {
        token: Some("t0ken".into()),
        admin_password: Some("correct horse".into()),
        ..ServerOptions::default()
    }
}

struct Http {
    status: u16,
    headers: HeaderMap,
    body: String,
}

async fn http(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Http {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(conn);
    let mut req = Request::builder().method(method).uri(path).header("host", addr.to_string());
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = sender.send_request(req.body(Full::new(Bytes::from(body.to_owned()))).unwrap()).await.unwrap();
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    let body = String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes()).into_owned();
    Http { status, headers, body }
}

fn unauthorized(e: &Error) -> bool {
    matches!(e, Error::Database(d) if d.downcast_ref::<NuageError>().is_some_and(NuageError::is_unauthorized))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_and_server_end_to_end() {
    let server = Server::new(engine("e2e"), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let db = NuageDb::connect(&running.url(), "t0ken").await.unwrap();

    // Memoire's backend suite, over HTTP.
    common::run_suite(&db).await.unwrap();
    common::advanced::run(&db).await.unwrap();
    common::lifecycle::run(&db).await.unwrap();

    // Errors come back as Memoire's own.
    use common::{User, user};
    db.drop_table_if_exists::<User>().await.unwrap();
    db.create_table::<User>().await.unwrap();

    // A table's schema travels whole once, then as a reference: the suite above ran that way
    // (the server says in `/v1/info` that it keeps schemas by reference). The server knows the
    // reference of a schema it was sent, and says so of one it never saw.
    let auth = [("authorization", "Bearer t0ken"), ("content-type", "application/json")];
    let info = http(running.local_addr(), "GET", "/v1/info", &auth, "").await;
    assert!(info.body.contains(r#""schemaRefs":true"#), "{}", info.body);
    let by_reference = |reference: &str| {
        let key = memoire_orm::nuage::wire::value_to_json(&Value::I64(1));
        serde_json::json!({ "query": { "findByKey": reference, "key": key } }).to_string()
    };
    let known = memoire_orm::nuage::wire::schema_ref(User::SCHEMA);
    let found = http(running.local_addr(), "POST", "/v1/fetch", &auth, &by_reference(&known)).await;
    assert_eq!((found.status, found.body.as_str()), (200, r#"{"rows":[]}"#));
    let never = http(running.local_addr(), "POST", "/v1/fetch", &auth, &by_reference("users#0000000000000000")).await;
    assert_eq!(never.status, 400, "{}", never.body);
    assert!(never.body.contains("unknown schema reference"), "{}", never.body);
    let mut a = user("a@x.dev", "A", Some(30), 1.0);
    a.insert(&db).await.unwrap();
    let err = user("a@x.dev", "B", None, 0.0).insert(&db).await.unwrap_err();
    assert!(
        matches!(&err, Error::UniqueViolation { table, column } if table == "users" && column == "email"),
        "{err:?}"
    );
    assert!(matches!(db.create_table::<User>().await.unwrap_err(), Error::TableExists(_)));
    // Raw SQL (`db.raw`, `db.raw_execute`): the SQL layer runs it, as `/v1/sql`
    // does, with PostgreSQL's `$1` parameters.
    let n: Vec<i64> =
        db.raw("SELECT count(*) FROM users WHERE email = $1", &[Value::Text("a@x.dev".into())]).await.unwrap();
    assert_eq!(n, vec![1]);
    let names: Vec<String> = db
        .raw(
            "SELECT name FROM users WHERE id NOT IN (SELECT jsonb_array_elements_text($1::jsonb)::bigint)",
            &[Value::Text("[]".into())],
        )
        .await
        .unwrap();
    assert_eq!(names, vec!["A".to_owned()]);
    assert_eq!(
        db.raw_execute(
            "UPDATE users SET name = $1 WHERE email = $2",
            &[Value::Text("A2".into()), Value::Text("a@x.dev".into())]
        )
        .await
        .unwrap(),
        1
    );
    assert!(db.raw::<i64>("SELECT nope FROM nowhere", &[]).await.is_err());
    // Inside a transaction: its writes, seen by it alone until the commit.
    let tx = db.begin().await.unwrap();
    let locked: Vec<i64> =
        tx.raw("SELECT id FROM users WHERE email = $1 FOR UPDATE", &[Value::Text("a@x.dev".into())]).await.unwrap();
    assert_eq!(locked.len(), 1);
    assert_eq!(
        tx.raw_execute("UPDATE users SET name = 'A3' WHERE id = $1", &[memoire_orm::Value::I64(locked[0])])
            .await
            .unwrap(),
        1
    );
    let seen: Vec<String> = tx.raw("SELECT name FROM users", &[]).await.unwrap();
    assert_eq!(seen, vec!["A3".to_owned()]);
    let outside: Vec<String> = db.raw("SELECT name FROM users", &[]).await.unwrap();
    assert_eq!(outside, vec!["A2".to_owned()]);
    tx.rollback().await.unwrap();
    let after: Vec<String> = db.raw("SELECT name FROM users", &[]).await.unwrap();
    assert_eq!(after, vec!["A2".to_owned()]);
    db.raw_execute("UPDATE users SET name = 'A' WHERE email = 'a@x.dev'", &[]).await.unwrap();

    // Batches: all or nothing.
    let b = user("b@x.dev", "B", None, 0.0);
    let dup = user("a@x.dev", "Dup", None, 0.0);
    let (bv, dv) = (b.to_values(), dup.to_values());
    let err = db
        .batch()
        .execute(Query::InsertRow { table: User::SCHEMA, values: &bv })
        .execute(Query::InsertRow { table: User::SCHEMA, values: &dv })
        .run()
        .await
        .unwrap_err();
    assert!(err.is_unique_violation());
    assert_eq!(User::count(&db).await.unwrap(), 1);
    let select = User::query().order_by(User::ID.asc());
    let results = db
        .batch()
        .execute(Query::InsertRow { table: User::SCHEMA, values: &bv })
        .fetch(Query::Select(select.ast()))
        .run()
        .await
        .unwrap();
    assert_eq!(results[0].rows_affected(), 1);
    assert_eq!(results[1].clone().decode::<User>().unwrap().len(), 2);

    // Interactive transactions: isolation and rollback.
    let tx = db.begin().await.unwrap();
    user("c@x.dev", "C", None, 0.0).insert(&tx).await.unwrap();
    assert_eq!(User::count(&tx).await.unwrap(), 3);
    assert_eq!(User::count(&db).await.unwrap(), 2, "not visible before commit");
    tx.rollback().await.unwrap();
    assert_eq!(User::count(&db).await.unwrap(), 2);

    // Branches through the protocol.
    let branch = db.create_branch("preview", None).await.unwrap();
    assert_eq!(branch.name, "preview");
    let preview = db.on_branch("preview");
    user("p@x.dev", "P", None, 0.0).insert(&preview).await.unwrap();
    assert_eq!(User::count(&preview).await.unwrap(), 3);
    assert_eq!(User::count(&db).await.unwrap(), 2);
    let tx = preview.begin().await.unwrap();
    User::delete_many().execute(&tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(User::count(&preview).await.unwrap(), 0);
    assert_eq!(User::count(&db).await.unwrap(), 2);
    assert_eq!(db.branches().await.unwrap().len(), 1);
    db.reset_branch("preview").await.unwrap();
    assert_eq!(User::count(&preview).await.unwrap(), 2);
    assert!(db.delete_branch("preview").await.unwrap());
    assert!(!db.delete_branch("preview").await.unwrap());
    assert!(matches!(User::count(&preview).await.unwrap_err(), Error::NotFound));

    // Authentication.
    assert!(unauthorized(&NuageDb::connect(&running.url(), "wrong").await.unwrap_err()));
    assert!(unauthorized(&NuageDb::builder(&running.url()).connect().await.unwrap_err()));
    running.shutdown().await;

    // Without a token on the server, the API is closed.
    let closed = Server::new(engine("e2e-closed"), ServerOptions::default()).listen("127.0.0.1:0").await.unwrap();
    assert!(unauthorized(&NuageDb::connect(&closed.url(), "anything").await.unwrap_err()));
    closed.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_api() {
    let site = |req: &nuage::SiteRequest| {
        (req.path == "/app").then(|| SiteResponse {
            status: 200,
            content_type: "text/html".into(),
            headers: vec![("cache-control".into(), "no-cache".into())],
            body: b"<h1>dashboard</h1>".to_vec(),
        })
    };
    let server = Server::new(engine("status"), ServerOptions { site: Some(Arc::new(site)), ..options() });
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let db = NuageDb::connect(&running.url(), "t0ken").await.unwrap();
    db.create_table::<common::User>().await.unwrap();
    server.engine().create_branch("preview-42", None).unwrap();

    let health = http(addr, "GET", "/api/health", &[], "").await;
    assert_eq!((health.status, health.body.as_str()), (200, r#"{"status":"ok"}"#));
    assert_eq!(http(addr, "GET", "/api/status", &[], "").await.status, 401);
    assert_eq!(http(addr, "GET", "/api/status/stream", &[], "").await.status, 401);
    // "Does my connection work?": a clear answer either way.
    let ping = http(addr, "GET", "/v1/ping", &[("authorization", "Bearer t0ken")], "").await;
    assert_eq!(ping.status, 200, "{}", ping.body);
    let ping: serde_json::Value = serde_json::from_str(&ping.body).unwrap();
    assert_eq!((ping["application"].as_str(), ping["access"].as_str()), (Some("nuage"), Some("read-write")));
    assert!(ping["message"].as_str().unwrap().starts_with("Connected to Nuage DB"));
    let none = http(addr, "GET", "/v1/ping", &[], "").await;
    assert!(none.status == 401 && none.body.contains("no token"), "{}", none.body);
    let wrong = http(addr, "GET", "/v1/ping", &[("authorization", "Bearer nope")], "").await;
    assert!(wrong.status == 401 && wrong.body.contains("opens no application"), "{}", wrong.body);
    // The description of the API, public, for code generators of every language.
    let openapi = http(addr, "GET", "/v1/openapi.json", &[], "").await;
    assert_eq!(openapi.status, 200);
    let spec: serde_json::Value = serde_json::from_str(&openapi.body).unwrap();
    assert!(spec["openapi"].as_str().unwrap().starts_with("3.") && spec["paths"]["/v1/sql"]["post"].is_object());
    assert_eq!(spec["info"]["version"], nuage::VERSION, "openapi.json follows the version");

    let full = http(addr, "GET", "/api/status", &[("authorization", "Bearer t0ken")], "").await;
    assert_eq!(full.status, 200);
    let j: serde_json::Value = serde_json::from_str(&full.body).unwrap();
    assert_eq!(j["name"], "Nuage DB");
    assert_eq!(j["version"], nuage::VERSION);
    assert_eq!(j["status"], "ok");
    for key in
        ["uptime_s", "started_at", "requests", "connections", "storage", "wal", "backup", "databases", "services"]
    {
        assert!(!j[key].is_null(), "missing {key}");
    }
    for key in ["per_s", "total", "errors_per_s", "p50_ms", "p99_ms"] {
        assert!(j["requests"][key].is_number(), "requests.{key}");
    }
    for key in ["bytes", "pages", "cache_bytes", "cache_capacity_bytes", "cache_hit_rate"] {
        assert!(j["storage"][key].is_number(), "storage.{key}");
    }
    assert!(j["requests"]["total"].as_u64().unwrap() >= 3);
    assert_eq!(j["databases"][0]["name"], "nuage");
    assert_eq!(j["databases"][0]["tables"], 1);
    assert_eq!(j["databases"][0]["branches"][0]["name"], "preview-42");
    assert_eq!(j["databases"][0]["branches"][0]["parent"], "nuage");
    assert_eq!(j["backup"]["enabled"], false);
    let services: Vec<&str> = j["services"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(services, vec!["engine", "http", "wal", "backup", "compaction"]);

    // The site handler serves its pages; `/` falls back to the server's.
    let app = http(addr, "GET", "/app", &[], "").await;
    assert_eq!((app.status, app.body.as_str()), (200, "<h1>dashboard</h1>"));
    assert!(http(addr, "GET", "/", &[], "").await.body.contains("/admin"));

    // Server-Sent Events: at least two `status` events.
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(conn);
    let req = Request::get("/api/status/stream")
        .header("host", addr.to_string())
        .header("authorization", "Bearer t0ken")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let res = sender.send_request(req).await.unwrap();
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut body = res.into_body();
    let mut text = String::new();
    let mut statuses = 0;
    let mut logs = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while statuses < 2 || !text.contains("event: log") {
        let frame =
            tokio::time::timeout_at(deadline, body.frame()).await.expect("two events within 10 s").unwrap().unwrap();
        if let Some(data) = frame.data_ref() {
            text.push_str(&String::from_utf8_lossy(data));
        }
        statuses = text.matches("event: status\n").count();
        if statuses == 1 && logs == 0 {
            // An event to report in the next round.
            server.engine().create_branch("from-stream", None).unwrap();
            logs = 1;
        }
    }
    assert!(text.starts_with("retry: 2000\n\n"), "{text}");
    let first = text.split("event: status\ndata: ").nth(1).unwrap().split("\n\n").next().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(first).unwrap();
    assert_eq!(parsed["name"], "Nuage DB");
    assert!(text.contains("event: log\ndata: ") && text.contains("from-stream"), "{text}");
    drop(body);
    running.shutdown().await;

    // The public subset.
    let public = Server::new(engine("status-public"), ServerOptions { public_status: true, ..options() });
    let running = public.listen("127.0.0.1:0").await.unwrap();
    let j: serde_json::Value =
        serde_json::from_str(&http(running.local_addr(), "GET", "/api/status", &[], "").await.body).unwrap();
    assert_eq!(j["status"], "ok");
    assert!(j["uptime_s"].is_number() && j["started_at"].is_string());
    assert!(j.get("storage").is_none() && j.get("databases").is_none() && j.get("backup").is_none());
    assert!(j["services"][0].get("detail").is_none());
    running.shutdown().await;
}

/// A console client: keeps the cookies and reads the CSRF token of pages.
struct Console {
    addr: SocketAddr,
    cookies: HashMap<String, String>,
}

impl Console {
    async fn request(&mut self, method: &str, path: &str, form: &[(&str, &str)]) -> Http {
        let cookie = self.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
        let body: String = form
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}={}",
                    v.bytes()
                        .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
                        .collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        let mut headers = vec![("content-type", "application/x-www-form-urlencoded")];
        if !cookie.is_empty() {
            headers.push(("cookie", cookie.as_str()));
        }
        let res = http(self.addr, method, path, &headers, &body).await;
        for c in res.headers.get_all("set-cookie") {
            let c = c.to_str().unwrap();
            assert!(c.contains("HttpOnly") && c.contains("Secure") && c.contains("SameSite=Strict"), "{c}");
            let (k, v) = c.split(';').next().unwrap().split_once('=').unwrap();
            if v.is_empty() {
                self.cookies.remove(k);
            } else {
                self.cookies.insert(k.to_owned(), v.to_owned());
            }
        }
        res
    }
}

fn csrf(page: &str) -> String {
    page.split(r#"name="csrf" value=""#).nth(1).unwrap().split('"').next().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn console() {
    let server = Server::new(engine("console"), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let db = NuageDb::connect(&running.url(), "t0ken").await.unwrap();
    use common::{User, user};
    db.create_table::<User>().await.unwrap();
    for (e, n, a) in [("ada@x.dev", "Ada", 36), ("bob@x.dev", "Bob", 17), ("cy@x.dev", "Cy", 52)] {
        user(e, n, Some(a), 1.0).insert(&db).await.unwrap();
    }
    let mut c = Console { addr: running.local_addr(), cookies: HashMap::new() };

    // Login required.
    let res = c.request("GET", "/admin", &[]).await;
    assert_eq!((res.status, res.headers["location"].to_str().unwrap()), (303, "/admin/login?next=%2Fadmin"));
    assert_eq!(c.request("POST", "/admin/query", &[("sql", "DELETE FROM users")]).await.status, 401);
    // The status API too wants a session or the token.
    assert_eq!(c.request("GET", "/api/status", &[]).await.status, 401);

    // A login form without its CSRF token, then a wrong password.
    let login = c.request("GET", "/admin/login", &[]).await;
    let token = csrf(&login.body);
    assert_eq!(c.request("POST", "/admin/login", &[("password", "correct horse")]).await.status, 403);
    let login = c.request("GET", "/admin/login", &[]).await;
    let token2 = csrf(&login.body);
    assert_ne!(token, token2);
    assert_eq!(c.request("POST", "/admin/login", &[("csrf", &token2), ("password", "wrong")]).await.status, 401);
    let login = c.request("GET", "/admin/login", &[]).await;
    let res = c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    assert_eq!(res.status, 303);
    assert!(c.cookies.contains_key("nuage_session"));

    let overview = c.request("GET", "/admin", &[]).await;
    assert_eq!(overview.status, 200);
    assert!(overview.body.contains("Applications") && overview.body.contains(r#"href="/admin/apps/nuage""#));
    let app = c.request("GET", "/admin/apps/nuage", &[]).await;
    assert!(app.body.contains("Size on disk") && app.body.contains("NUAGE_URL="), "{}", app.body);
    assert!(app.body.contains("NUAGE_PG_PORT=5432"), "PostgreSQL is off here: the console says how to turn it on");
    assert!(app.body.contains("✓ Connected: last connection"), "the console shows the last connection");
    // The language: EN, FR, ES or as the browser, like the theme.
    assert!(app.body.contains(r#"class="lg-auto""#) && app.body.contains(r#"class="lg-fr""#));
    c.request("GET", "/admin/apps/nuage?lang=fr", &[]).await;
    let fr = c.request("GET", "/admin/apps/nuage", &[]).await;
    assert!(fr.body.contains(r#"lang="fr""#) && !fr.body.contains(r#"data-lang-choice="auto" lang"#), "French, chosen");
    c.request("GET", "/admin/apps/nuage?lang=auto", &[]).await;
    let auto = c.request("GET", "/admin/apps/nuage", &[]).await;
    assert!(auto.body.contains(r#"data-lang-choice="auto""#), "as the browser again");
    // The theme: light, dark or as the device, kept in a cookie.
    assert!(
        app.body.contains(r#"class="th-dark""#) && !app.body.contains("<html data-theme="),
        "as the device by default"
    );
    let chosen = c.request("GET", "/admin/apps/nuage?theme=dark", &[]).await;
    assert_eq!(chosen.status, 303);
    let dark = c.request("GET", "/admin/apps/nuage", &[]).await;
    assert!(dark.body.contains(r#"<html data-theme="dark" "#), "the dark theme is kept");
    c.request("GET", "/admin/apps/nuage?theme=auto", &[]).await;
    assert!(
        !c.request("GET", "/admin/apps/nuage", &[]).await.body.contains("<html data-theme="),
        "back to the device's"
    );
    for language in [
        "JavaScript",
        "Python",
        "PHP",
        "Go",
        "Ruby",
        "Java",
        "C#",
        "Rust",
        "Swift",
        "Dart / Flutter",
        "Kotlin",
        "Elixir",
        "curl",
    ] {
        assert!(app.body.contains(&format!("<summary>{language}</summary>")), "{language}");
    }
    assert_eq!(c.request("GET", "/api/status", &[]).await.status, 200, "the session opens the status API");
    let csrf_token = csrf(&overview.body);
    // The pages of before the applications lead to the first one's.
    let moved = c.request("GET", "/admin/tables", &[]).await;
    assert_eq!((moved.status, moved.headers["location"].to_str().unwrap()), (303, "/admin/apps/nuage/tables"));
    let tables = c.request("GET", "/admin/apps/nuage/tables", &[]).await;
    assert!(tables.body.contains("users") && tables.body.contains(">3<"));
    let rows = c.request("GET", "/admin/apps/nuage/tables/users", &[]).await;
    assert!(rows.body.contains("ada@x.dev") && rows.body.contains("cy@x.dev"));

    // Forms without the CSRF token are refused.
    assert_eq!(c.request("POST", "/admin/query", &[("sql", "DELETE FROM users")]).await.status, 403);
    assert_eq!(
        c.request("POST", "/admin/query", &[("csrf", "forged"), ("sql", "DELETE FROM users")]).await.status,
        403
    );
    assert_eq!(User::count(&db).await.unwrap(), 3);

    // The query console: reads at once...
    let res = c
        .request(
            "POST",
            "/admin/query",
            &[("csrf", &csrf_token), ("sql", "SELECT name, age FROM users WHERE age >= 18 ORDER BY name")],
        )
        .await;
    assert_eq!(res.status, 200);
    assert!(
        res.body.contains("2 row(s)")
            && res.body.contains("Ada")
            && res.body.contains("Cy")
            && !res.body.contains(">Bob<")
    );
    // ...writes after a confirmation.
    let res =
        c.request("POST", "/admin/query", &[("csrf", &csrf_token), ("sql", "DELETE FROM users WHERE age < 18")]).await;
    assert!(res.body.contains("1 row(s) would be affected") && res.body.contains("Confirm"));
    assert_eq!(User::count(&db).await.unwrap(), 3, "nothing before the confirmation");
    let res = c
        .request(
            "POST",
            "/admin/query",
            &[("csrf", &csrf_token), ("sql", "DELETE FROM users WHERE age < 18"), ("confirm", "yes")],
        )
        .await;
    assert!(res.body.contains("1 row(s) affected"), "{}", res.body);
    assert_eq!(User::count(&db).await.unwrap(), 2);
    let res = c.request("POST", "/admin/query", &[("csrf", &csrf_token), ("sql", "SELECT * FROM nowhere")]).await;
    assert_eq!(res.status, 400);

    // Branches.
    let res = c
        .request("POST", "/admin/apps/nuage/branches", &[("csrf", &csrf_token), ("name", "review-1"), ("from", "")])
        .await;
    assert!(res.body.contains("Branch review-1 created"), "{}", res.body);
    assert_eq!(db.branches().await.unwrap().len(), 1);
    let res = c.request("POST", "/admin/apps/nuage/branches/review-1/delete", &[("csrf", &csrf_token)]).await;
    assert!(res.body.contains("Branch review-1 deleted"));
    assert!(db.branches().await.unwrap().is_empty());

    // Storage actions.
    let res = c.request("POST", "/admin/apps/nuage/storage/checkpoint", &[("csrf", &csrf_token)]).await;
    assert!(res.body.contains("Checkpoint at"));
    // (The old address still works for forms.)
    let res = c.request("POST", "/admin/storage/integrity", &[("csrf", &csrf_token)]).await;
    assert!(res.body.contains("checksum"), "{}", res.body);

    // Log out: the session is gone.
    c.request("POST", "/admin/logout", &[("csrf", &csrf_token)]).await;
    assert_eq!(c.request("GET", "/admin", &[]).await.status, 303);

    // After the login, back to where the site sent the user: only paths of
    // this site, never another origin (no open redirect).
    c.cookies.clear();
    let res = c.request("GET", "/admin?next=%2Ffr%2Fapp%2F", &[]).await;
    assert_eq!(res.headers["location"].to_str().unwrap(), "/admin/login?next=%2Ffr%2Fapp%2F");
    for (next, expected) in [
        ("/fr/app/", "/fr/app/"),
        ("/fr/app/?tab=wal", "/fr/app/?tab=wal"),
        ("https://evil.example/", "/admin"),
        ("//evil.example/", "/admin"),
        ("/\\evil.example/", "/admin"),
        ("javascript:alert(1)", "/admin"),
    ] {
        let login = c
            .request(
                "GET",
                &format!(
                    "/admin/login?next={}",
                    next.replace('/', "%2F").replace('?', "%3F").replace('=', "%3D").replace(':', "%3A")
                ),
                &[],
            )
            .await;
        let res = c
            .request(
                "POST",
                "/admin/login",
                &[("csrf", &csrf(&login.body)), ("password", "correct horse"), ("next", next)],
            )
            .await;
        assert_eq!((res.status, res.headers["location"].to_str().unwrap()), (303, expected), "next={next}");
    }
    // Already logged in: `/admin?next=` goes straight there.
    let res = c.request("GET", "/admin?next=%2Fapp", &[]).await;
    assert_eq!((res.status, res.headers["location"].to_str().unwrap()), (303, "/app"));
    // Too many failures from one address: refused for a while.
    let mut statuses = Vec::new();
    for _ in 0..6 {
        let login = c.request("GET", "/admin/login", &[]).await;
        statuses.push(
            c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "nope")]).await.status,
        );
    }
    assert_eq!(statuses.last(), Some(&429), "{statuses:?}");
    let login = c.request("GET", "/admin/login", &[]).await;
    let res = c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    assert_eq!(res.status, 429, "even the right password waits");

    running.shutdown().await;

    // No password: no console.
    let off = Server::new(engine("console-off"), ServerOptions { admin_password: None, ..options() });
    let running = off.listen("127.0.0.1:0").await.unwrap();
    assert_eq!(http(running.local_addr(), "GET", "/admin", &[], "").await.status, 503);
    running.shutdown().await;
}

/// A minimal S3 server in memory with one bucket, `bucket` (it checks that
/// requests are signed, not the signatures themselves).
async fn fake_s3() -> (SocketAddr, Arc<Mutex<HashMap<String, Vec<u8>>>>) {
    let objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let store = objects.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let store = store.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let store = store.clone();
                    async move {
                        // Signed in a header, or in the query (a presigned link).
                        let signed = req
                            .headers()
                            .get("authorization")
                            .is_some_and(|v| v.to_str().unwrap().starts_with("AWS4-HMAC-SHA256 Credential=key/"))
                            || req.uri().query().is_some_and(|q| {
                                q.contains("X-Amz-Credential=key%2F") && q.contains("&X-Amz-Signature=")
                            });
                        // `/bucket` or `/bucket/<key>`: any other bucket does not exist.
                        let rest = req.uri().path().strip_prefix("/bucket");
                        let bucket = rest.is_some_and(|p| p.is_empty() || p.starts_with('/'));
                        let path = rest.unwrap_or_default().trim_start_matches('/').to_owned();
                        let query = req.uri().query().unwrap_or_default().to_owned();
                        let method = req.method().clone();
                        let body = req.into_body().collect().await.unwrap().to_bytes().to_vec();
                        let (status, out) = if !signed {
                            (403, b"<Error><Code>AccessDenied</Code></Error>".to_vec())
                        } else if !bucket {
                            (404, b"<Error><Code>NoSuchBucket</Code></Error>".to_vec())
                        } else {
                            let mut objects = store.lock().unwrap();
                            match method.as_str() {
                                "PUT" => {
                                    objects.insert(path, body);
                                    (200, Vec::new())
                                }
                                "GET" if path.is_empty() => {
                                    let prefix = query
                                        .split('&')
                                        .find_map(|kv| kv.strip_prefix("prefix="))
                                        .unwrap_or_default()
                                        .replace("%2F", "/");
                                    let mut keys: Vec<&String> =
                                        objects.keys().filter(|k| k.starts_with(&prefix)).collect();
                                    keys.sort();
                                    let xml: String = keys
                                        .iter()
                                        .map(|k| {
                                            format!(
                                                "<Contents><Key>{k}</Key><Size>{}</Size><ETag>&quot;e&quot;</ETag></Contents>",
                                                objects[*k].len()
                                            )
                                        })
                                        .collect();
                                    (
                                        200,
                                        format!(
                                            "<ListBucketResult>{xml}<IsTruncated>false</IsTruncated></ListBucketResult>"
                                        )
                                        .into_bytes(),
                                    )
                                }
                                "GET" => match objects.get(&path) {
                                    Some(b) => (200, b.clone()),
                                    None => (404, b"<Error><Code>NoSuchKey</Code></Error>".to_vec()),
                                },
                                "DELETE" => {
                                    objects.remove(&path);
                                    (204, Vec::new())
                                }
                                _ => (405, Vec::new()),
                            }
                        };
                        let mut res = Response::new(Full::new(Bytes::from(out)));
                        *res.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
                        Ok::<_, std::convert::Infallible>(res)
                    }
                });
                let _ =
                    hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
            });
        }
    });
    (addr, objects)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_backup_and_restore() {
    use nuage::s3::{S3Options, S3Store};
    use nuage::{BackupOptions, BackupStore, Embedded};
    let (addr, objects) = fake_s3().await;
    let s3 = |secret: &str| {
        Arc::new(
            S3Store::new(S3Options {
                endpoint: format!("http://{addr}"),
                bucket: "bucket".into(),
                region: "us-east-1".into(),
                prefix: "prod/".into(),
                access_key_id: "key".into(),
                secret_access_key: secret.into(),
            })
            .unwrap(),
        )
    };
    let store = s3("secret");
    store.put("a/one", b"1").unwrap();
    store.put("a/two", b"22").unwrap();
    assert_eq!(store.get("a/two").unwrap(), Some(b"22".to_vec()));
    assert_eq!(store.get("a/none").unwrap(), None);
    assert_eq!(store.list("a/").unwrap(), vec!["a/one", "a/two"]);
    store.delete("a/one").unwrap();
    assert_eq!(store.list("a/").unwrap(), vec!["a/two"]);
    assert!(objects.lock().unwrap().contains_key("prod/a/two"));

    let src = temp_dir("s3-src");
    let dst = temp_dir("s3-dst");
    {
        let db = Embedded::open_with(
            &src,
            EngineOptions { backup: Some(BackupOptions::new(store.clone())), ..EngineOptions::default() },
        )
        .unwrap();
        db.create_table::<common::User>().await.unwrap();
        common::user("s3@x.dev", "S3", None, 0.0).insert(&db).await.unwrap();
        let engine = db.engine().clone();
        tokio::task::spawn_blocking(move || engine.backup_now(true)).await.unwrap().unwrap();
        common::user("s3b@x.dev", "S3b", None, 0.0).insert(&db).await.unwrap();
        let engine = db.engine().clone();
        tokio::task::spawn_blocking(move || {
            engine.checkpoint().unwrap();
            engine.backup_now(false)
        })
        .await
        .unwrap()
        .unwrap();
    }
    assert!(objects.lock().unwrap().contains_key("prod/manifest.json"));
    let db = Embedded::open_with(
        &dst,
        EngineOptions { backup: Some(BackupOptions::new(s3("secret"))), ..EngineOptions::default() },
    )
    .unwrap();
    assert!(db.engine().backup_status().restored);
    assert_eq!(common::User::count(&db).await.unwrap(), 2);
    let gone = Arc::downgrade(db.engine());
    drop(db);
    tokio::task::spawn_blocking(move || all_closed(&[gone])).await.unwrap();

    // The bucket first, a folder second, kept in step: each one alone restores it all.
    let (src, folder) = (temp_dir("s3-two-src"), temp_dir("s3-two-folder"));
    let two = |bucket: Arc<S3Store>| -> Arc<dyn BackupStore> {
        Arc::new(nuage::MirrorStore::new(bucket, Arc::new(nuage::DirectoryStore::new(&folder))))
    };
    let at = |store: Arc<dyn BackupStore>| EngineOptions {
        backup: Some(BackupOptions::new(store)),
        ..EngineOptions::default()
    };
    let in_two = Arc::new(
        S3Store::new(S3Options {
            endpoint: format!("http://{addr}"),
            bucket: "bucket".into(),
            region: "us-east-1".into(),
            prefix: "two/".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
        })
        .unwrap(),
    );
    let gone = {
        let db = Embedded::open_with(&src, at(two(in_two.clone()))).unwrap();
        db.create_table::<common::User>().await.unwrap();
        common::user("one@two.dev", "One", None, 0.0).insert(&db).await.unwrap();
        let engine = db.engine().clone();
        tokio::task::spawn_blocking(move || engine.backup_now(true)).await.unwrap().unwrap();
        common::user("two@two.dev", "Two", None, 0.0).insert(&db).await.unwrap();
        let engine = db.engine().clone();
        tokio::task::spawn_blocking(move || {
            engine.checkpoint().unwrap();
            engine.backup_now(false)
        })
        .await
        .unwrap()
        .unwrap();
        let status = db.engine().backup_status();
        assert!(status.last_ok, "{status:?}");
        assert_eq!(status.target, Some(format!("s3://bucket/two/ and {}", folder.display())));
        Arc::downgrade(db.engine())
    };
    tokio::task::spawn_blocking(move || all_closed(&[gone])).await.unwrap();
    let wal = |key: &str| key.starts_with("two/wal/");
    assert!(objects.lock().unwrap().keys().any(|k| wal(k)) && folder.join("wal").exists());
    let places: [(&str, Arc<dyn BackupStore>); 3] = [
        ("bucket", in_two.clone()),
        ("folder", Arc::new(nuage::DirectoryStore::new(&folder))),
        ("both", two(in_two.clone())),
    ];
    for (name, store) in places {
        let dst = temp_dir(&format!("s3-two-restored-{name}"));
        let db = Embedded::open_with(&dst, at(store)).unwrap();
        let status = db.engine().backup_status();
        assert!(status.restored, "{name}");
        assert_eq!(common::User::count(&db).await.unwrap(), 2, "{name}");
        if name == "both" {
            // In step: the first.
            assert_eq!(status.restored_from.as_deref(), Some("s3://bucket/two/"));
        }
        let gone = Arc::downgrade(db.engine());
        drop(db);
        tokio::task::spawn_blocking(move || all_closed(&[gone])).await.unwrap();
        let _ = std::fs::remove_dir_all(&dst);
    }
    for d in [src, folder, temp_dir("s3-src"), temp_dir("s3-dst")] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store in the bucket `bucket` at `addr`, under `prod/`.
fn s3_at(addr: SocketAddr) -> nuage::s3::S3Store {
    nuage::s3::S3Store::new(nuage::s3::S3Options {
        endpoint: format!("http://{addr}"),
        bucket: "bucket".into(),
        region: "us-east-1".into(),
        prefix: "prod/".into(),
        access_key_id: "key".into(),
        secret_access_key: "secret".into(),
    })
    .unwrap()
}

/// A bucket that takes connections and never answers. It reads what it is
/// sent, and says on the channel each time a client hangs up.
fn stalled_s3() -> (SocketAddr, std::sync::mpsc::Receiver<()>) {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (hung_up, closed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (mut stream, hung_up) = (stream.unwrap(), hung_up.clone());
            std::thread::spawn(move || {
                let mut buf = [0; 4096];
                while stream.read(&mut buf).is_ok_and(|n| n > 0) {}
                let _ = hung_up.send(());
            });
        }
    });
    (addr, closed)
}

/// A bucket that accepts the connection and then says nothing cannot hold a
/// backup round, a restore or the shutdown: every request fails once the
/// store's timeout has passed, and gives its connection up.
#[test]
fn a_stalled_bucket_times_out() {
    use nuage::BackupStore;
    let (addr, closed) = stalled_s3();
    let store = s3_at(addr).with_timeout(Duration::from_millis(200));
    let calls: [(&str, &dyn Fn() -> Option<String>); 4] = [
        ("GET prod/a/one", &|| store.get("a/one").err().map(|e| e.to_string())),
        ("PUT prod/a/one", &|| store.put("a/one", b"1").err().map(|e| e.to_string())),
        ("LIST", &|| store.list("a/").err().map(|e| e.to_string())),
        ("DELETE prod/a/one", &|| store.delete("a/one").err().map(|e| e.to_string())),
    ];
    for (what, call) in calls {
        let started = std::time::Instant::now();
        let e = call().unwrap_or_else(|| panic!("{what}: a bucket that does not answer is an error"));
        assert!(started.elapsed() < Duration::from_secs(1), "{what} took {:?}", started.elapsed());
        assert!(e.contains(&format!("{what}: s3://bucket/prod/ did not answer within 0.2 seconds")), "{e}");
        closed.recv_timeout(Duration::from_secs(1)).expect("the connection of a request that timed out is closed");
    }
}

/// A bucket on a slow line: it reads the body of a request 16 KiB at a time
/// and sends its answer (1000 bytes) 100 bytes at a time, `pause` before each
/// piece. For a key ending in `half`, it stops after half the answer and keeps
/// the connection.
fn slow_s3(pause: Duration) -> SocketAddr {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let half = head.lines().next().is_some_and(|line| line.contains("half "));
                let mut left: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map_or(0, |n| n.trim().parse().unwrap());
                let mut piece = [0; 16 * 1024];
                while left > 0 {
                    std::thread::sleep(pause);
                    match stream.read(&mut piece[..left.min(16 * 1024)]) {
                        Ok(n) if n > 0 => left -= n,
                        _ => return,
                    }
                }
                if stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n").is_err() {
                    return;
                }
                for (i, piece) in [b'x'; 1000].chunks(100).enumerate() {
                    if half && i == 5 {
                        while stream.read(&mut [0; 64]).is_ok_and(|n| n > 0) {}
                        return;
                    }
                    std::thread::sleep(pause);
                    if stream.write_all(piece).is_err() {
                        return;
                    }
                }
            });
        }
    });
    addr
}

/// The time limit cuts a bucket that has stopped, never one that is slow
/// while bytes keep moving: an upload goes on while the connection takes its
/// pieces, its answer has one more second per 64 KiB that may still be on
/// its way (4 at most), and an answer may take as long as it needs while
/// each piece comes in time.
#[test]
fn a_slow_bucket_is_not_cut_while_bytes_keep_moving() {
    use nuage::BackupStore;
    let store = s3_at(slow_s3(Duration::from_millis(60))).with_timeout(Duration::from_millis(300));

    // 256 KiB taken 16 KiB at a time: about a second before the answer starts,
    // more than the timeout and less than its 4 extra seconds.
    let started = std::time::Instant::now();
    store.put("a/big", &vec![7; 256 * 1024]).unwrap();
    assert!(started.elapsed() > Duration::from_millis(900), "{:?}", started.elapsed());

    // Ten pieces 60 ms apart: twice the timeout in all.
    let started = std::time::Instant::now();
    assert_eq!(store.get("a/big").unwrap(), Some(vec![b'x'; 1000]));
    assert!(started.elapsed() > Duration::from_millis(550), "{:?}", started.elapsed());

    // An answer that stops halfway is an error, and says so.
    let e = store.get("a/half").unwrap_err().to_string();
    assert!(e.contains("GET prod/a/half: s3://bucket/prod/ stopped answering for 0.3 seconds"), "{e}");
}

/// A bucket that does not exist (a mistyped name) is an error, never an empty
/// backup: an empty disk does not start an empty database from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bucket_that_does_not_exist_is_not_an_empty_backup() {
    use nuage::{BackupOptions, BackupStore};
    let (addr, objects) = fake_s3().await;
    let other = || {
        nuage::s3::S3Store::new(nuage::s3::S3Options {
            endpoint: format!("http://{addr}"),
            bucket: "other".into(),
            region: "us-east-1".into(),
            prefix: "prod/".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
        })
        .unwrap()
    };
    let e = other().get("manifest.json").unwrap_err().to_string();
    assert!(e.contains("GET prod/manifest.json: the bucket `other` does not exist (HTTP 404 NoSuchBucket)"), "{e}");
    let dir = temp_dir("no-bucket");
    let options = EngineOptions { backup: Some(BackupOptions::new(Arc::new(other()))), ..EngineOptions::default() };
    let e = Engine::open(&dir, options).unwrap_err().to_string();
    assert!(e.contains("the bucket `other` does not exist"), "{e}");
    assert!(!dir.join("nuage.db").exists() && !dir.join("encryption.json").exists(), "nothing was created");
    // In the bucket that exists, a missing object is no error.
    assert_eq!(s3_at(addr).get("manifest.json").unwrap(), None);
    assert!(objects.lock().unwrap().is_empty());
}

/// A place in a bucket holds the backup of one database: the same database,
/// restored onto an empty disk, goes on backing up there; another one, even
/// with the same key, writes nothing there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bucket_holds_the_backup_of_one_database() {
    use nuage::{BackupOptions, Embedded, Encryption};
    let (addr, objects) = fake_s3().await;
    let with = || EngineOptions {
        backup: Some(BackupOptions::new(Arc::new(s3_at(addr)))),
        encryption: Some(Encryption::from_key([1; 32])),
        sync: false,
        ..EngineOptions::default()
    };
    // Waits until a dropped database is closed: nothing writes to its backup after that.
    let closed = |engine: std::sync::Weak<Engine>| {
        for _ in 0..400 {
            if engine.upgrade().is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the database is still open");
    };
    let dirs = ["one", "restored", "again", "other"].map(|name| temp_dir(&format!("s3-db-{name}")));
    let gone = {
        let db = Embedded::open_with(&dirs[0], with()).unwrap();
        db.create_table::<common::User>().await.unwrap();
        common::user("one@x.dev", "One", None, 0.0).insert(&db).await.unwrap();
        let engine = db.engine().clone();
        tokio::task::spawn_blocking(move || engine.backup_now(true)).await.unwrap().unwrap();
        Arc::downgrade(db.engine())
    };
    tokio::task::spawn_blocking(move || closed(gone)).await.unwrap();
    let gone = {
        let db = Embedded::open_with(&dirs[1], with()).unwrap();
        assert!(db.engine().backup_status().restored);
        common::user("two@x.dev", "Two", None, 0.0).insert(&db).await.unwrap();
        let engine = db.engine().clone();
        tokio::task::spawn_blocking(move || engine.backup_now(true)).await.unwrap().unwrap();
        Arc::downgrade(db.engine())
    };
    tokio::task::spawn_blocking(move || closed(gone)).await.unwrap();
    let before = objects.lock().unwrap().clone();
    assert!(before.contains_key("prod/encryption.json"));
    // Another database (a new one, told not to restore), pointed at the same place.
    let gone = {
        let backup = BackupOptions { restore_when_empty: false, ..BackupOptions::new(Arc::new(s3_at(addr))) };
        let db = Embedded::open_with(&dirs[3], EngineOptions { backup: Some(backup), ..with() }).unwrap();
        let engine = db.engine().clone();
        let e = tokio::task::spawn_blocking(move || engine.backup_now(true)).await.unwrap().unwrap_err().to_string();
        assert!(e.contains("s3://bucket/prod/ holds the backup of another database"), "{e}");
        Arc::downgrade(db.engine())
    };
    tokio::task::spawn_blocking(move || closed(gone)).await.unwrap();
    assert!(*objects.lock().unwrap() == before, "nothing written, nothing removed");
    let db = Embedded::open_with(&dirs[2], with()).unwrap();
    assert!(db.engine().backup_status().restored);
    assert_eq!(common::User::count(&db).await.unwrap(), 2);
    drop(db);
    for d in dirs {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Waits until every engine is closed: nothing writes to their backups after that.
fn all_closed(engines: &[std::sync::Weak<Engine>]) {
    for _ in 0..400 {
        if engines.iter().all(|e| e.upgrade().is_none()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("a database is still open");
}

/// With a restore required, a place in a bucket that holds no backup (an
/// empty prefix, or `prod` written for `prod/`) does not start an empty
/// database: nothing is made on the disk and nothing is sent to the bucket.
/// The place that holds the backup restores it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restore_required_finds_the_backup_or_starts_nothing() {
    use nuage::{BackupOptions, Embedded, Encryption};
    let (addr, objects) = fake_s3().await;
    let with = |prefix: &str| {
        let store = nuage::s3::S3Store::new(nuage::s3::S3Options {
            endpoint: format!("http://{addr}"),
            bucket: "bucket".into(),
            region: "us-east-1".into(),
            prefix: prefix.into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
        })
        .unwrap();
        EngineOptions {
            backup: Some(BackupOptions::new(Arc::new(store))),
            encryption: Some(Encryption::from_key([1; 32])),
            sync: false,
            ..EngineOptions::default()
        }
    };
    let (src, dir) = (temp_dir("required-s3-src"), temp_dir("required-s3-dir"));
    let e = Engine::open_existing(&dir, with("prod/")).unwrap_err().to_string();
    assert!(e.contains("s3://bucket/prod/ holds no backup to restore: an empty database is not started here"), "{e}");
    assert!(!dir.exists() && objects.lock().unwrap().is_empty(), "nothing made, nothing sent");
    let gone = {
        let db = Embedded::open_with(&src, with("prod/")).unwrap();
        db.create_table::<common::User>().await.unwrap();
        common::user("one@x.dev", "One", None, 0.0).insert(&db).await.unwrap();
        let engine = db.engine().clone();
        tokio::task::spawn_blocking(move || engine.backup_now(true)).await.unwrap().unwrap();
        Arc::downgrade(db.engine())
    };
    tokio::task::spawn_blocking(move || all_closed(&[gone])).await.unwrap();
    let before = objects.lock().unwrap().clone();
    let e = Engine::open_existing(&dir, with("prod")).unwrap_err().to_string();
    assert!(e.contains("s3://bucket/prod holds no backup to restore"), "{e}");
    assert!(!dir.exists() && *objects.lock().unwrap() == before, "nothing made, nothing sent");
    let db = Embedded::from_engine(Engine::open_existing(&dir, with("prod/")).unwrap());
    assert!(db.engine().backup_status().restored);
    assert_eq!(common::User::count(&db).await.unwrap(), 1);
    drop(db);
    for d in [src, dir] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The `nuage` binary with the settings `vars`, and none of the variables of
/// the tests' own environment that it reads.
fn nuage_binary(vars: &[(&str, &str)]) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_nuage"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("NUAGE_") || name.starts_with("AWS_") || name == "PORT" || name == "SITE_URL" {
            command.env_remove(&key);
        }
    }
    command.envs(vars.iter().copied()).stdin(std::process::Stdio::null());
    command
}

/// Runs the binary, which must stop by itself: its exit code and what it
/// wrote to standard error.
fn stopped(mut command: std::process::Command) -> (Option<i32>, String) {
    use std::io::Read;
    let mut child = command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the server started");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    (status.code(), err)
}

/// Starts the binary and returns what it printed until it listened, then
/// stops it: the lines of its standard output, and its standard error.
fn started(mut command: std::process::Command) -> (Vec<String>, String) {
    use std::io::{BufRead, Read};
    let mut child = command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
            if send.send(line).is_err() {
                return;
            }
        }
    });
    let mut out = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        match lines.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(line) => {
                let listening = line.contains("listening on");
                out.push(line);
                if listening {
                    break;
                }
            }
            Err(_) => {
                let _ = child.kill();
                let mut err = String::new();
                let _ = child.stderr.take().unwrap().read_to_string(&mut err);
                panic!("the server did not start: {out:#?}\n{err}");
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let mut err = String::new();
    let _ = child.stderr.take().unwrap().read_to_string(&mut err);
    (out, err)
}

/// NUAGE_RESTORE_REQUIRED: an empty data directory with nothing to restore
/// stops the binary (exit 1) with what to check, and nothing is made or sent,
/// whether the backup goes to a folder, to a bucket or nowhere. A value
/// mistyped stops it too, and another error says nothing of the setting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_refuses_an_empty_start_when_a_restore_is_required() {
    let (addr, objects) = fake_s3().await;
    // The runs wait for the binary: off the threads that serve the bucket.
    tokio::task::spawn_blocking(move || refused_runs(addr, &objects)).await.unwrap();
}

fn refused_runs(addr: SocketAddr, objects: &Mutex<HashMap<String, Vec<u8>>>) {
    let (data, folder, other) = (temp_dir("bin-required-data"), temp_dir("bin-required-folder"), temp_dir("bin-other"));
    std::fs::create_dir_all(&folder).unwrap();
    let key = "07".repeat(32);
    let (data_dir, folder_dir) = (data.display().to_string(), folder.display().to_string());
    let endpoint = format!("http://{addr}");
    let base = [
        ("NUAGE_ENCRYPTION_KEY", key.as_str()),
        ("NUAGE_DATA_DIR", data_dir.as_str()),
        ("NUAGE_RESTORE_REQUIRED", "true"),
        ("PORT", "0"),
        ("NUAGE_BIND", "127.0.0.1"),
    ];
    let s3 = [
        ("NUAGE_BACKUP_S3_BUCKET", "bucket"),
        ("NUAGE_BACKUP_S3_ENDPOINT", endpoint.as_str()),
        ("NUAGE_BACKUP_S3_PREFIX", "prod"),
        ("NUAGE_BACKUP_S3_ACCESS_KEY_ID", "key"),
        ("NUAGE_BACKUP_S3_SECRET_ACCESS_KEY", "secret"),
    ];
    let run = |extra: &[(&str, &str)]| {
        let vars: Vec<(&str, &str)> = base.iter().chain(extra).copied().collect();
        let (code, err) = stopped(nuage_binary(&vars));
        assert!(!data.exists(), "nothing was made in the data directory: {err}");
        (code, err)
    };
    let (code, err) = run(&[("NUAGE_BACKUP_DIR", folder_dir.as_str())]);
    assert_eq!(code, Some(1), "{err}");
    let refused = format!(
        "Nuage DB storage: this directory is empty and {folder_dir} holds no backup to restore: an empty database \
         is not started here"
    );
    assert!(err.starts_with(&format!("nuage: cannot open the data directory {data_dir}: ")), "{err}");
    assert!(err.contains(&refused), "{err}");
    assert!(
        err.contains(
            "nuage: NUAGE_RESTORE_REQUIRED is set. Nothing was created and nothing was written. Check NUAGE_BACKUP_DIR"
        ),
        "{err}"
    );
    assert!(err.contains("for the first start of a new server, remove NUAGE_RESTORE_REQUIRED"), "{err}");
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "nothing was written to the backup");
    let (code, err) = run(&s3);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("s3://bucket/prod holds no backup to restore"), "{err}");
    assert!(err.contains("Check NUAGE_BACKUP_S3_BUCKET and NUAGE_BACKUP_S3_PREFIX (used as written"), "{err}");
    assert!(objects.lock().unwrap().is_empty(), "nothing was sent to the bucket");
    let (code, err) = run(&[]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("this directory is empty and no backup destination is set"), "{err}");
    assert!(err.contains("No backup destination is set: put the backup settings"), "{err}");
    let (code, err) = run(&[("NUAGE_RESTORE_REQUIRED", "ture"), ("NUAGE_BACKUP_DIR", folder_dir.as_str())]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.starts_with("nuage: configuration error: "), "{err}");
    assert!(err.contains("NUAGE_RESTORE_REQUIRED=`ture`: `true` or `false`"), "{err}");
    // A data directory that holds a database the key does not open: the error
    // is the key's, and the setting has nothing to say about it.
    let options = EngineOptions {
        encryption: Some(nuage::Encryption::from_key([9; 32])),
        sync: false,
        ..EngineOptions::default()
    };
    let gone = Arc::downgrade(&Engine::open(&other, options).unwrap());
    all_closed(&[gone]);
    let other_dir = other.display().to_string();
    let vars = [base[0], ("NUAGE_DATA_DIR", other_dir.as_str()), base[2], base[3], base[4]];
    let (code, err) = stopped(nuage_binary(&vars));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("cannot open the data directory") && !err.contains("Nothing was created"), "{err}");
    for d in [data, folder, other] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Without NUAGE_RESTORE_REQUIRED, an empty start is allowed and said: a new,
/// empty database in the log, and a registered application whose backup
/// holds nothing.
#[test]
fn the_server_says_when_it_starts_empty() {
    let (data, folder) = (temp_dir("bin-empty-data"), temp_dir("bin-empty-folder"));
    let (first, restored) = (temp_dir("bin-apps-first"), temp_dir("bin-apps-restored"));
    let backups = temp_dir("bin-apps-backup");
    std::fs::create_dir_all(&folder).unwrap();
    let key = "07".repeat(32);
    let binary = |data: &std::path::Path, folder: &std::path::Path| {
        let (data, folder) = (data.display().to_string(), folder.display().to_string());
        nuage_binary(&[
            ("NUAGE_ENCRYPTION_KEY", key.as_str()),
            ("NUAGE_DATA_DIR", data.as_str()),
            ("NUAGE_BACKUP_DIR", folder.as_str()),
            ("PORT", "0"),
            ("NUAGE_BIND", "127.0.0.1"),
        ])
    };
    let out = started(binary(&data, &folder)).0.join("\n");
    let new = format!(
        "nuage: warning: the data directory was empty and {} holds no backup: this is a NEW, EMPTY database. \
         If this server had data, stop it now and check NUAGE_BACKUP_DIR (an external disk must be plugged in",
        folder.display()
    );
    assert!(out.contains(&new), "{out}");
    assert!(out.contains("NUAGE_RESTORE_REQUIRED=true refuses to start in this case"), "{out}");
    // The second destination alone (the end of a move without a stop): the settings named are its own.
    let _ = std::fs::remove_dir_all(&data);
    let (data_dir, folder_dir) = (data.display().to_string(), folder.display().to_string());
    let out = started(nuage_binary(&[
        ("NUAGE_ENCRYPTION_KEY", key.as_str()),
        ("NUAGE_DATA_DIR", data_dir.as_str()),
        ("NUAGE_BACKUP2_DIR", folder_dir.as_str()),
        ("PORT", "0"),
        ("NUAGE_BIND", "127.0.0.1"),
    ]))
    .0
    .join("\n");
    assert!(out.contains("stop it now and check NUAGE_BACKUP2_DIR (an external disk must be plugged in"), "{out}");
    assert!(!out.contains("NUAGE_BACKUP_DIR") && !out.contains("NUAGE_BACKUP_*"), "{out}");

    // The application's backup loses its manifest, and the server starts on
    // an empty disk.
    shop_without_its_manifest(&first, &backups);
    let out = started(binary(&restored, &backups)).0.join("\n");
    assert!(out.contains("nuage: the data directory was empty: restored from the backup"), "{out}");
    let shop = format!(
        "nuage: warning: application `shop` is registered but its backup ({}/apps/shop) holds nothing: it starts empty",
        backups.display()
    );
    assert!(out.contains(&shop), "{out}");
    assert!(!out.contains("NEW, EMPTY"), "{out}");
    for d in [data, folder, first, restored, backups] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A server in `first` with an application `shop`, backed up to the folder
/// `backups` with the key of the binary's tests, then closed. Then shop's
/// backup loses its manifest: a copy by hand that missed a file.
fn shop_without_its_manifest(first: &std::path::Path, backups: &std::path::Path) {
    let options = EngineOptions {
        sync: false,
        encryption: Some(nuage::Encryption::from_key([7; 32])),
        backup: Some(nuage::BackupOptions::new(Arc::new(nuage::DirectoryStore::new(backups)))),
        ..EngineOptions::default()
    };
    let engines = {
        let server = Server::new(Engine::open(first, options).unwrap(), ServerOptions::default());
        server.create_app("shop", "").unwrap();
        let engines: Vec<_> = server.apps().iter().filter_map(|a| server.app_engine(&a.name)).collect();
        for engine in &engines {
            engine.backup_now(true).unwrap();
        }
        engines.iter().map(Arc::downgrade).collect::<Vec<_>>()
    };
    all_closed(&engines);
    std::fs::remove_file(backups.join("apps/shop/manifest.json")).unwrap();
}

/// With NUAGE_RESTORE_REQUIRED, the binary does not serve a registered
/// application whose backup holds nothing: it says it cannot be opened, with
/// the engine's sentence, and starts with the others. Nothing is made for it
/// on the disk or sent to its backup.
#[test]
fn the_server_does_not_serve_an_application_it_cannot_restore() {
    let (first, data, backups) = (temp_dir("bin-unserved-first"), temp_dir("bin-unserved"), temp_dir("bin-unserved-b"));
    shop_without_its_manifest(&first, &backups);
    let before = files_in(&backups.join("apps/shop"));
    let key = "07".repeat(32);
    let (data_dir, folder) = (data.display().to_string(), backups.display().to_string());
    let (out, err) = started(nuage_binary(&[
        ("NUAGE_ENCRYPTION_KEY", key.as_str()),
        ("NUAGE_DATA_DIR", data_dir.as_str()),
        ("NUAGE_BACKUP_DIR", folder.as_str()),
        ("NUAGE_RESTORE_REQUIRED", "true"),
        ("PORT", "0"),
        ("NUAGE_BIND", "127.0.0.1"),
    ]));
    let out = out.join("\n");
    assert!(out.contains("nuage: the data directory was empty: restored from the backup"), "{out}");
    assert!(err.contains("nuage: application `shop` cannot be opened, its data is left as it was: "), "{err}");
    let sentence = format!(
        "Nuage DB storage: this directory is empty and {folder}/apps/shop holds no backup to restore: an empty \
         database is not started here"
    );
    assert!(err.contains(&sentence), "{err}");
    assert!(!out.contains("application `shop`"), "it is not served: {out}");
    assert!(!data.join("apps/shop").exists(), "nothing was made for it");
    assert_eq!(files_in(&backups.join("apps/shop")), before, "nothing was sent to its backup");
    for d in [first, data, backups] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The binary, started: it listens on `addr`; `lines` brings what it prints
/// on its standard output.
struct Running {
    child: std::process::Child,
    addr: SocketAddr,
    lines: std::sync::mpsc::Receiver<String>,
}

/// Starts the binary and waits until it listens; returns it, with what it
/// printed until then.
fn running(mut command: std::process::Command) -> (Running, Vec<String>) {
    use std::io::BufRead;
    let child = command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let (send, lines) = std::sync::mpsc::channel();
    let mut server = Running { child, addr: ([0, 0, 0, 0], 0).into(), lines };
    let stdout = server.child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
            if send.send(line).is_err() {
                return;
            }
        }
    });
    let mut out = Vec::new();
    loop {
        let Ok(line) = server.lines.recv_timeout(Duration::from_secs(60)) else {
            let _ = server.child.kill();
            let _ = server.child.wait();
            panic!("the server did not start: {out:#?}");
        };
        out.push(line.clone());
        if let Some(addr) = line.strip_prefix("nuage: listening on ") {
            server.addr = addr.parse().unwrap();
            return (server, out);
        }
    }
}

impl Running {
    /// Stops it as a host does (SIGTERM), and waits for its end: its exit
    /// code, the rest of its standard output, and its standard error.
    #[cfg(unix)]
    fn stop(mut self) -> (Option<i32>, Vec<String>, String) {
        use std::io::Read;
        // SAFETY: the pid is our child's, still running or not yet waited for.
        assert_eq!(unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) }, 0);
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("the server did not stop");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut err = String::new();
        self.child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
        // Every line, up to the end of its output.
        (status.code(), self.lines.iter().collect(), err)
    }
}

/// The binary with two backup folders: it says where the backups go and
/// how an empty disk is restored, and its stop (SIGTERM) sends the last
/// commits to both, so that either one alone restores them. An empty disk
/// is not restored when the second does not answer: the start stops, and
/// says which settings to remove. A restore required with both empty names
/// both settings; two
/// destinations that are one place, or a second that is a folder and a
/// bucket, stop the start.
#[cfg(unix)]
#[test]
fn the_server_backs_up_to_two_destinations() {
    let (data, again, one, two) =
        (temp_dir("bin-two-data"), temp_dir("bin-two-again"), temp_dir("bin-two-one"), temp_dir("bin-two-two"));
    let not_a_folder = temp_dir("bin-two-file");
    for folder in [&one, &two] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(&not_a_folder, b"a file, not a folder").unwrap();
    let key = "07".repeat(32);
    let (one_dir, two_dir, file) =
        (one.display().to_string(), two.display().to_string(), not_a_folder.display().to_string());
    let binary = |data: &std::path::Path, extra: &[(&str, &str)]| {
        let data = data.display().to_string();
        let mut vars = vec![
            ("NUAGE_ENCRYPTION_KEY", key.as_str()),
            ("NUAGE_DATA_DIR", data.as_str()),
            ("NUAGE_TOKEN", "t0ken"),
            ("PORT", "0"),
            ("NUAGE_BIND", "127.0.0.1"),
        ];
        vars.extend_from_slice(extra);
        nuage_binary(&vars)
    };
    let both = [("NUAGE_BACKUP_DIR", one_dir.as_str()), ("NUAGE_BACKUP2_DIR", two_dir.as_str())];

    // A restore required, and nothing in either.
    let (code, err) = stopped(binary(&data, &[&both[..], &[("NUAGE_RESTORE_REQUIRED", "true")]].concat()));
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains(&format!("this directory is empty and neither {one_dir} nor {two_dir} holds a backup to restore"))
    );
    assert!(err.contains("Check NUAGE_BACKUP_DIR (an external disk"), "{err}");
    assert!(err.contains("; and NUAGE_BACKUP2_DIR (an external disk"), "{err}");
    assert!(!data.exists(), "nothing was made");

    let (server, out) = running(binary(&data, &both));
    let out = out.join("\n");
    let line = format!(
        "nuage: backups go to {one_dir} and {two_dir}, kept in step; an empty data directory is restored from the one \
         that reaches furthest"
    );
    assert!(out.contains(&line), "{out}");
    assert!(out.contains(&format!("the data directory was empty and neither {one_dir} nor {two_dir} holds a backup")));
    // A row written just before the stop: only the stop sends it.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let sql = |statement: &str| {
        let body = serde_json::json!({ "sql": statement, "params": [] }).to_string();
        let res = runtime.block_on(http(server.addr, "POST", "/v1/sql", &[("authorization", "Bearer t0ken")], &body));
        assert_eq!(res.status, 200, "{}", res.body);
    };
    sql("CREATE TABLE notes (id BIGINT PRIMARY KEY AUTOINCREMENT, body TEXT)");
    sql("INSERT INTO notes (body) VALUES ('the last one')");
    let (code, rest, err) = server.stop();
    assert_eq!(code, Some(0), "{rest:?}\n{err}");
    assert!(!err.contains("last backup"), "{err}");
    for folder in [&one, &two] {
        let options = EngineOptions {
            sync: false,
            encryption: Some(nuage::Encryption::from_key([7; 32])),
            backup: Some(nuage::BackupOptions::new(Arc::new(nuage::DirectoryStore::new(folder)))),
            ..EngineOptions::default()
        };
        let disk = temp_dir("bin-two-alone");
        let engine = Engine::open(&disk, options).unwrap();
        assert!(engine.backup_status().restored, "{}", folder.display());
        let tables = nuage::Embedded::from_engine(engine.clone()).tables().unwrap();
        assert!(tables.iter().any(|t| t.name == "notes" && t.rows == 1), "{}: {tables:?}", folder.display());
        let gone = Arc::downgrade(&engine);
        drop(engine);
        all_closed(&[gone]);
        let _ = std::fs::remove_dir_all(&disk);
    }

    // The second does not answer: it may hold more than the first, so nothing is restored.
    let (code, err) = stopped(binary(&again, &[both[0], ("NUAGE_BACKUP2_DIR", file.as_str())]));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains(&format!("the second backup destination does not answer ({file}: ")), "{err}");
    assert!(err.contains(&format!("To start from the first alone ({one_dir}), take the second out")), "{err}");
    assert!(err.contains("nuage: that destination is NUAGE_BACKUP2_DIR or NUAGE_BACKUP2_S3_*"), "{err}");
    assert!(!again.exists(), "nothing was made");

    // One place twice, or a second that is two places: no start.
    let (code, err) = stopped(binary(&data, &[both[0], ("NUAGE_BACKUP2_DIR", &format!("{one_dir}/"))]));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains(&format!("the two backup destinations are the same place ({one_dir})")), "{err}");
    let (code, err) = stopped(binary(&data, &[both[1], ("NUAGE_BACKUP2_S3_BUCKET", "bucket")]));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("set NUAGE_BACKUP2_DIR or NUAGE_BACKUP2_S3_BUCKET, not both"), "{err}");
    for d in [data, again, one, two, not_a_folder] {
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&d);
    }
}

/// Every file under `dir`, with its bytes.
fn files_in(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files_in(&path));
        } else {
            out.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    out
}

/// Drops `server` and waits until every engine it opened is closed (call
/// `shutdown` on what it listens on first).
async fn closed(server: Server) {
    let engines: Vec<_> =
        server.apps().iter().filter_map(|a| server.app_engine(&a.name)).map(|e| Arc::downgrade(&e)).collect();
    drop(server);
    tokio::task::spawn_blocking(move || all_closed(&engines)).await.unwrap();
}

/// Opens the existing database in `dir` again once the previous server has let
/// go of it: `closed` waits for the engines to be dropped, but the file itself
/// is released a moment later by the engine's upkeep thread (as `open_when_free`
/// in the engine tests). Any other error fails the test as before.
fn open_existing_when_free(dir: &std::path::Path, options: EngineOptions) -> Arc<Engine> {
    for _ in 0..200 {
        match Engine::open_existing(dir, options.clone()) {
            Ok(engine) => return engine,
            Err(e) if e.to_string().contains("already open") => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => panic!("{e}"),
        }
    }
    panic!("{} stays open", dir.display())
}

/// The options of the engines of the applications' tests below: encrypted,
/// backed up to the folder `backups`.
fn backed_up_to(backups: &std::path::Path) -> EngineOptions {
    let mut backup = nuage::BackupOptions::new(Arc::new(nuage::DirectoryStore::new(backups)));
    backup.snapshot_every = Duration::from_secs(3600);
    EngineOptions {
        sync: false,
        encryption: Some(nuage::Encryption::from_key([7; 32])),
        backup: Some(backup),
        ..EngineOptions::default()
    }
}

/// The status of `GET /v1/info` with `token`, and the application it names.
async fn info(addr: SocketAddr, token: &str) -> (u16, Option<String>) {
    let res = http(addr, "GET", "/v1/info", &[("authorization", &format!("Bearer {token}"))], "").await;
    let body: serde_json::Value = serde_json::from_str(&res.body).unwrap_or_default();
    (res.status, body["application"].as_str().map(str::to_owned))
}

fn names(server: &Server) -> Vec<String> {
    server.apps().into_iter().map(|a| a.name).collect()
}

/// A server whose first engine was opened with `Engine::open_existing` (what
/// NUAGE_RESTORE_REQUIRED does) does not serve a registered application whose
/// directory is empty and whose backup holds nothing: it is in the failed list
/// with the engine's sentence, its token opens nothing, nothing is made for it
/// on the disk or sent to its backup, and the other applications are served.
/// Once its backup is complete again, a restart brings it back; or the
/// console deletes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_application_without_its_backup_is_not_served_empty() {
    use common::{User, user};
    let (dir, backups) = (temp_dir("unserved"), temp_dir("unserved-backup"));
    let (restored, again) = (temp_dir("unserved-restored"), temp_dir("unserved-again"));

    // A server with two applications, each with a row, backed up.
    let server = Server::new(Engine::open(&dir, backed_up_to(&backups)).unwrap(), options());
    assert!(!server.engine().restore_required(), "Engine::open requires nothing");
    let (_, shop) = server.create_app("shop", "").unwrap();
    let (_, blog) = server.create_app("blog", "").unwrap();
    for name in ["shop", "blog"] {
        let db = nuage::Embedded::from_engine(server.app_engine(name).unwrap());
        db.create_table::<User>().await.unwrap();
        user(&format!("one@{name}.dev"), name, None, 1.0).insert(&db).await.unwrap();
    }
    for app in server.apps() {
        server.app_engine(&app.name).unwrap().backup_now(true).unwrap();
    }
    closed(server).await;

    // The copy of the backup missed one file: shop's manifest.
    let manifest = backups.join("apps/shop/manifest.json");
    let kept = std::fs::read(&manifest).unwrap();
    std::fs::remove_file(&manifest).unwrap();
    let before = files_in(&backups.join("apps/shop"));
    let server = Server::new(Engine::open_existing(&restored, backed_up_to(&backups)).unwrap(), options());
    assert!(server.engine().restore_required() && server.engine().backup_status().restored);
    assert_eq!(names(&server), ["nuage", "blog"]);
    let sentence = format!(
        "Nuage DB storage: this directory is empty and {}/apps/shop holds no backup to restore: an empty database \
         is not started here",
        backups.display()
    );
    let failed = server.failed_apps();
    assert!(failed.len() == 1 && failed[0].0 == "shop" && failed[0].1.contains(&sentence), "{failed:?}");
    let said = server.engine().events().0.into_iter().any(|e| {
        e.level == "error" && e.message.contains("application `shop` cannot be opened") && e.message.contains(&sentence)
    });
    assert!(said, "{:?}", server.engine().events().0);
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    assert_eq!(info(addr, &shop).await, (401, None), "its token opens nothing");
    assert_eq!(info(addr, &blog).await, (200, Some("blog".into())));
    let db = NuageDb::connect(&running.url(), &blog).await.unwrap();
    assert_eq!(User::count(&db).await.unwrap(), 1);
    drop(db);
    for app in server.apps() {
        server.app_engine(&app.name).unwrap().backup_now(true).unwrap();
    }
    assert!(!restored.join("apps/shop").exists(), "nothing was made for it");
    assert_eq!(files_in(&backups.join("apps/shop")), before, "nothing was sent to its backup");
    // The console shows why.
    let mut c = Console { addr, cookies: HashMap::new() };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let list = c.request("GET", "/admin", &[]).await;
    assert!(list.body.contains("cannot be opened") && list.body.contains(&sentence), "{}", list.body);
    running.shutdown().await;
    closed(server).await;

    // The copy is completed: a restart brings the application back.
    std::fs::write(&manifest, &kept).unwrap();
    let server = Server::new(Engine::open_existing(&restored, backed_up_to(&backups)).unwrap(), options());
    assert!(server.failed_apps().is_empty(), "{:?}", server.failed_apps());
    assert_eq!(names(&server), ["nuage", "blog", "shop"]);
    assert!(server.app_engine("shop").unwrap().backup_status().restored);
    let running = server.listen("127.0.0.1:0").await.unwrap();
    assert_eq!(info(running.local_addr(), &shop).await, (200, Some("shop".into())));
    let db = NuageDb::connect(&running.url(), &shop).await.unwrap();
    assert_eq!(User::count(&db).await.unwrap(), 1);
    drop(db);
    running.shutdown().await;
    closed(server).await;

    // Or the console deletes it, with what is left of its backup.
    std::fs::remove_file(&manifest).unwrap();
    let server = Server::new(Engine::open_existing(&again, backed_up_to(&backups)).unwrap(), options());
    assert_eq!(server.failed_apps().len(), 1);
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let mut c = Console { addr: running.local_addr(), cookies: HashMap::new() };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let settings = c.request("GET", "/admin/apps/shop/settings", &[]).await;
    assert!(settings.body.contains("could not be opened at startup"), "{}", settings.body);
    let token = csrf(&settings.body);
    let res = c.request("POST", "/admin/apps/shop/delete", &[("csrf", &token), ("confirm", "shop")]).await;
    assert!(res.body.contains("Application shop deleted"), "{}", res.body);
    assert!(server.failed_apps().is_empty() && files_in(&backups.join("apps/shop")).is_empty());
    running.shutdown().await;
    closed(server).await;
    let server = Server::new(Engine::open_existing(&again, backed_up_to(&backups)).unwrap(), options());
    assert!(server.failed_apps().is_empty() && names(&server) == ["nuage", "blog"]);
    closed(server).await;
    for d in [dir, backups, restored, again] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Creating an application is not restoring one: under a server that
/// requires a restore (here restored from its backup onto an empty disk), a
/// new application starts empty and is served. A restart on the same disk
/// keeps it, and once it is backed up, an empty disk gets it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn creating_an_application_works_when_a_restore_is_required() {
    use common::{User, user};
    let (dir, backups) = (temp_dir("required-create"), temp_dir("required-create-backup"));
    let (restored, again) = (temp_dir("required-create-restored"), temp_dir("required-create-again"));
    let server = Server::new(Engine::open(&dir, backed_up_to(&backups)).unwrap(), options());
    server.engine().backup_now(true).unwrap();
    closed(server).await;

    let server = Server::new(Engine::open_existing(&restored, backed_up_to(&backups)).unwrap(), options());
    assert!(server.engine().restore_required() && server.engine().backup_status().restored);
    let (_, shop) = server.create_app("shop", "").unwrap();
    let running = server.listen("127.0.0.1:0").await.unwrap();
    assert_eq!(info(running.local_addr(), &shop).await, (200, Some("shop".into())));
    let db = NuageDb::connect(&running.url(), &shop).await.unwrap();
    db.create_table::<User>().await.unwrap();
    user("one@shop.dev", "One", None, 1.0).insert(&db).await.unwrap();
    drop(db);
    running.shutdown().await;
    closed(server).await;

    // The same disk.
    let server = Server::new(open_existing_when_free(&restored, backed_up_to(&backups)), options());
    assert!(server.failed_apps().is_empty(), "{:?}", server.failed_apps());
    let db = nuage::Embedded::from_engine(server.app_engine("shop").unwrap());
    assert_eq!(User::count(&db).await.unwrap(), 1);
    drop(db);
    for app in server.apps() {
        server.app_engine(&app.name).unwrap().backup_now(true).unwrap();
    }
    closed(server).await;

    // An empty disk.
    let server = Server::new(Engine::open_existing(&again, backed_up_to(&backups)).unwrap(), options());
    assert!(server.failed_apps().is_empty(), "{:?}", server.failed_apps());
    assert!(server.app_engine("shop").unwrap().backup_status().restored);
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let db = NuageDb::connect(&running.url(), &shop).await.unwrap();
    assert_eq!(User::count(&db).await.unwrap(), 1);
    drop(db);
    running.shutdown().await;
    closed(server).await;
    for d in [dir, backups, restored, again] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

const NEEDLE: &str = "ONLY-IN-SHOP";

fn files_with(dir: &std::path::Path, needle: &str) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                files_with(&p, needle)
            } else {
                usize::from(std::fs::read(&p).unwrap().windows(needle.len()).any(|w| w == needle.as_bytes()))
            }
        })
        .sum()
}

fn token_in(page: &str) -> String {
    let at = page.find("<code>nuage_").expect("a token on the page") + "<code>".len();
    page[at..].split('<').next().unwrap().to_owned()
}

/// Several applications on one server: each its own encrypted database,
/// tokens and backups; the console makes, lists and deletes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn applications() {
    applications_backed_up(false).await;
}

/// The same with two backup folders kept in step: each application backs up
/// under `apps/<name>/` of both, deleting one empties both, and an empty disk
/// restores them all from either folder alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn applications_with_two_backup_folders() {
    applications_backed_up(true).await;
}

async fn applications_backed_up(two: bool) {
    use common::{User, user};
    let end = if two { "-two" } else { "" };
    let dir = temp_dir(&format!("apps{end}"));
    let backups = temp_dir(&format!("apps-backup{end}"));
    let second = temp_dir(&format!("apps-second{end}"));
    // Where the backups are: the folder, and the second one with `two`.
    let folders: Vec<std::path::PathBuf> =
        if two { vec![backups.clone(), second.clone()] } else { vec![backups.clone()] };
    let folder = |at: &std::path::Path| -> Arc<dyn nuage::BackupStore> { Arc::new(nuage::DirectoryStore::new(at)) };
    let open_to = |dir: &std::path::Path, store: Arc<dyn nuage::BackupStore>| {
        let mut backup = nuage::BackupOptions::new(store);
        backup.snapshot_every = Duration::from_secs(3600);
        let options = EngineOptions {
            sync: false,
            encryption: Some(nuage::Encryption::from_key([7; 32])),
            backup: Some(backup),
            ..EngineOptions::default()
        };
        // The connections of the previous server let go of it in a moment.
        for _ in 0..100 {
            match Engine::open(dir, options.clone()) {
                Ok(e) => return e,
                Err(e) if e.to_string().contains("already open") => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => panic!("{e}"),
            }
        }
        panic!("{} stays open", dir.display())
    };
    let open = |dir: &std::path::Path| {
        let store =
            if two { Arc::new(nuage::MirrorStore::new(folder(&backups), folder(&second))) } else { folder(&backups) };
        open_to(dir, store)
    };
    let server = Server::new(open(&dir), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let mut c = Console { addr, cookies: HashMap::new() };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let list = c.request("GET", "/admin", &[]).await;
    let token = csrf(&list.body);

    // A new application, from the console: its token is shown once.
    let made =
        c.request("POST", "/admin/apps", &[("csrf", &token), ("name", "shop"), ("description", "La boutique")]).await;
    assert!(made.body.contains("Application shop created"), "{}", made.body);
    let shop_token = token_in(&made.body);
    assert!(made.body.contains(&format!("NUAGE_TOKEN={shop_token}")));
    let refused = c.request("POST", "/admin/apps", &[("csrf", &token), ("name", "shop")]).await;
    assert!(refused.body.contains("already an application"));
    let refused = c.request("POST", "/admin/apps", &[("csrf", &token), ("name", "Not Valid")]).await;
    assert!(refused.body.contains("invalid application name"));
    let (_, blog_token) = server.create_app("blog", "").unwrap();
    // The first one first, then by name.
    assert_eq!(server.apps().iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["nuage", "blog", "shop"]);

    // Each token opens its own database, and only it.
    let first = NuageDb::connect(&running.url(), "t0ken").await.unwrap();
    let shop = NuageDb::connect(&running.url(), &shop_token).await.unwrap();
    let blog = NuageDb::connect(&running.url(), &blog_token).await.unwrap();
    shop.create_table::<User>().await.unwrap();
    for n in 0..5 {
        user(&format!("{NEEDLE}-{n}@x.dev"), NEEDLE, Some(30), 1.0).insert(&shop).await.unwrap();
    }
    blog.create_table::<User>().await.unwrap();
    user("only@blog.dev", "Blog", None, 1.0).insert(&blog).await.unwrap();
    assert_eq!(User::count(&shop).await.unwrap(), 5);
    assert_eq!(User::count(&blog).await.unwrap(), 1);
    assert!(User::count(&first).await.is_err(), "the first application has no `users`");
    assert!(dir.join("apps/shop/nuage.db").exists() && dir.join("apps/shop/encryption.json").exists());
    server.app_engine("shop").unwrap().checkpoint().unwrap();
    assert_eq!(files_with(&dir, NEEDLE), 0, "every application is encrypted");

    // A transaction belongs to its application.
    let tx = http(addr, "POST", "/v1/transactions", &[("authorization", &format!("Bearer {shop_token}"))], "").await;
    let id = serde_json::from_str::<serde_json::Value>(&tx.body).unwrap()["id"].as_str().unwrap().to_owned();
    let other =
        http(addr, "POST", &format!("/v1/transactions/{id}/commit"), &[("authorization", "Bearer t0ken")], "").await;
    assert!(other.status >= 400, "{}", other.body);
    let own = http(
        addr,
        "POST",
        &format!("/v1/transactions/{id}/commit"),
        &[("authorization", &format!("Bearer {shop_token}"))],
        "",
    )
    .await;
    assert_eq!(own.status, 200, "{}", own.body);

    // The status: a session sees every application, a token its own.
    let all: serde_json::Value = serde_json::from_str(&c.request("GET", "/api/status", &[]).await.body).unwrap();
    let names: Vec<&str> = all["databases"].as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["nuage", "blog", "shop"]);
    assert_eq!(all["applications"], 3);
    assert_eq!(all["encryption"]["enabled"], true);
    let shop_status = &all["databases"][2];
    assert_eq!((shop_status["rows"].as_i64(), shop_status["encrypted"].as_bool()), (Some(5), Some(true)));
    assert!(shop_status["requests"]["total"].as_u64().unwrap() >= 6);
    assert_eq!(shop_status["description"], "La boutique");
    let own: serde_json::Value = serde_json::from_str(
        &http(addr, "GET", "/api/status", &[("authorization", &format!("Bearer {shop_token}"))], "").await.body,
    )
    .unwrap();
    assert_eq!(own["databases"].as_array().unwrap().len(), 1);
    assert_eq!(own["databases"][0]["name"], "shop");

    // The console shows them all, and each one's pages.
    let list = c.request("GET", "/admin", &[]).await;
    for name in ["nuage", "shop", "blog", "La boutique", "encrypted"] {
        assert!(list.body.contains(name), "{name}");
    }
    let tables = c.request("GET", "/admin/apps/shop/tables", &[]).await;
    assert!(tables.body.contains("users") && tables.body.contains(">5<") && tables.body.contains("/admin/apps/blog"));
    let res =
        c.request("POST", "/admin/apps/blog/query", &[("csrf", &token), ("sql", "SELECT email FROM users")]).await;
    assert!(res.body.contains("only@blog.dev") && !res.body.contains(NEEDLE), "{}", res.body);

    // Tokens: a new one, and a revoked one opens nothing.
    let page = c.request("POST", "/admin/apps/shop/tokens", &[("csrf", &token)]).await;
    let second_token = token_in(&page.body);
    let first_id = server.apps().iter().find(|a| a.name == "shop").unwrap().tokens[0].id.clone();
    let res = c.request("POST", &format!("/admin/apps/shop/tokens/{first_id}/revoke"), &[("csrf", &token)]).await;
    assert!(res.body.contains("revoked"), "{}", res.body);
    assert_eq!(
        http(addr, "GET", "/v1/info", &[("authorization", &format!("Bearer {shop_token}"))], "").await.status,
        401
    );
    let info = http(addr, "GET", "/v1/info", &[("authorization", &format!("Bearer {second_token}"))], "").await;
    let info: serde_json::Value = serde_json::from_str(&info.body).unwrap();
    assert_eq!((info["application"].as_str(), info["encrypted"].as_bool()), (Some("shop"), Some(true)));

    // Backups: each application under its own prefix (of each folder).
    for app in server.apps() {
        server.app_engine(&app.name).unwrap().backup_now(true).unwrap();
    }
    if two {
        let shop = server.app_engine("shop").unwrap().backup_status();
        let to = format!("{}/apps/shop and {}/apps/shop", backups.display(), second.display());
        assert!(shop.last_ok && shop.target == Some(to), "{shop:?}");
        // Each destination, in the status and on the console's Storage page.
        let status: serde_json::Value = serde_json::from_str(&c.request("GET", "/api/status", &[]).await.body).unwrap();
        let each = status["backup"]["destinations"].as_array().unwrap();
        let targets: Vec<&str> = each.iter().map(|d| d["target"].as_str().unwrap()).collect();
        assert_eq!(targets, [backups.display().to_string(), second.display().to_string()]);
        assert!(each.iter().all(|d| d["last_ok"] == true && d["last_at"].is_string()), "{each:?}");
        let shop_json = status["databases"].as_array().unwrap().iter().find(|d| d["name"] == "shop").unwrap();
        let mine = shop_json["backup_destinations"].as_array().unwrap();
        assert_eq!(mine[1]["target"], format!("{}/apps/shop", second.display()));
        let storage = c.request("GET", "/admin/apps/shop/storage", &[]).await;
        assert!(storage.body.contains(&format!("Last backup to {}/apps/shop", second.display())), "{}", storage.body);
    }
    for at in &folders {
        assert!(at.join("apps/shop/manifest.json").exists() && at.join("apps/blog/encryption.json").exists());
        assert_eq!(files_with(at, NEEDLE), 0);
    }

    // A restart keeps them; an empty disk restores them all.
    running.shutdown().await;
    drop((server, first, shop, blog));
    let restored = temp_dir(&format!("apps-restored{end}"));
    for d in [dir.clone(), restored.clone()] {
        let server = Server::new(open(&d), options());
        assert_eq!(server.apps().len(), 3, "{}", d.display());
        // The same databases: each goes on backing up in its own place.
        for app in server.apps() {
            server.app_engine(&app.name).unwrap().backup_now(true).unwrap();
        }
        let running = server.listen("127.0.0.1:0").await.unwrap();
        let shop = NuageDb::connect(&running.url(), &second_token).await.unwrap();
        assert_eq!(User::count(&shop).await.unwrap(), 5);
        running.shutdown().await;
        drop(shop);
        closed(server).await;
    }
    // From either folder alone, too.
    let alone: Vec<std::path::PathBuf> = folders
        .iter()
        .map(|at| temp_dir(&format!("apps-alone{end}-{}", at.file_name().unwrap().to_string_lossy())))
        .collect();
    if two {
        for (at, d) in folders.iter().zip(&alone) {
            let server = Server::new(open_to(d, folder(at)), options());
            let apps: Vec<String> = server.apps().into_iter().map(|a| a.name).collect();
            assert_eq!(apps, ["nuage", "blog", "shop"], "{}", at.display());
            let db = nuage::Embedded::from_engine(server.app_engine("shop").unwrap());
            assert_eq!(User::count(&db).await.unwrap(), 5, "{}", at.display());
            drop(db);
            closed(server).await;
        }
    }

    // Deleting: only with its name typed, never the first application.
    let server = Server::new(open(&dir), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let mut c = Console { addr: running.local_addr(), cookies: HashMap::new() };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let token = csrf(&c.request("GET", "/admin", &[]).await.body);
    let res = c.request("POST", "/admin/apps/shop/delete", &[("csrf", &token), ("confirm", "nope")]).await;
    assert!(res.body.contains("nothing was deleted") && server.app_engine("shop").is_some());
    let res = c.request("POST", "/admin/apps/shop/delete", &[("csrf", &token), ("confirm", "shop")]).await;
    assert!(res.body.contains("Application shop deleted"), "{}", res.body);
    assert!(server.app_engine("shop").is_none() && !dir.join("apps/shop").exists());
    for at in &folders {
        assert!(files_in(&at.join("apps/shop")).is_empty(), "{} keeps nothing of it", at.display());
        assert!(at.join("apps/blog/manifest.json").exists());
    }
    assert!(server.delete_app("nuage").is_err());
    let settings = c.request("GET", "/admin/apps/nuage/settings", &[]).await;
    assert!(settings.body.contains("cannot be deleted"));
    assert_eq!(
        http(running.local_addr(), "GET", "/v1/info", &[("authorization", &format!("Bearer {second_token}"))], "")
            .await
            .status,
        401
    );
    running.shutdown().await;
    for d in [dir, backups, second, restored].into_iter().chain(alone) {
        let _ = std::fs::remove_dir_all(&d);
    }
}

async fn raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, HeaderMap, Vec<u8>) {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(conn);
    let mut req = Request::builder().method(method).uri(path).header("host", addr.to_string());
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = sender.send_request(req.body(Full::new(Bytes::from(body.to_owned()))).unwrap()).await.unwrap();
    let (status, headers) = (res.status().as_u16(), res.headers().clone());
    (status, headers, res.into_body().collect().await.unwrap().to_bytes().to_vec())
}

/// Websites: SQL with parameters from any language, read-only tokens for
/// pages, CORS for the websites of an application, compressed answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websites() {
    let server = Server::new(engine("websites"), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let (_, write) = server.create_app("blog", "").unwrap();
    let read = server.new_app_read_token("blog").unwrap();
    let auth = |t: &str| format!("Bearer {t}");
    let (w, r) = (auth(&write), auth(&read));
    let sql = |sql: &str, params: serde_json::Value| serde_json::json!({ "sql": sql, "params": params }).to_string();
    let json = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap();

    // Tables, rows and reads in SQL, values passed as parameters.
    let create = "CREATE TABLE posts (id BIGINT PRIMARY KEY AUTOINCREMENT, slug TEXT NOT NULL UNIQUE, category INT INDEX, title TEXT, published BOOLEAN, at TIMESTAMPTZ)";
    let res = http(addr, "POST", "/v1/sql", &[("authorization", &w)], &sql(create, serde_json::json!([]))).await;
    assert_eq!(res.status, 200, "{}", res.body);
    for n in 0..200 {
        let res = http(
            addr,
            "POST",
            "/v1/sql",
            &[("authorization", &w)],
            &sql(
                "INSERT INTO posts (slug, category, title, published, at) VALUES (?, ?, ?, ?, ?)",
                serde_json::json!([
                    format!("post-{n}"),
                    n % 4,
                    format!("Post {n} — l'été"),
                    n % 2 == 0,
                    "2026-11-13T10:00:00Z"
                ]),
            ),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert_eq!(json(&res.body)["last_insert_id"], n + 1);
    }
    let page = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &r)],
        &sql(
            "SELECT id, title, published FROM posts WHERE category = ? ORDER BY id DESC LIMIT ?",
            serde_json::json!([1, 3]),
        ),
    )
    .await;
    assert_eq!(page.status, 200, "{}", page.body);
    let page = json(&page.body);
    assert_eq!(page["columns"], serde_json::json!(["id", "title", "published"]));
    assert_eq!(page["rows"][0], serde_json::json!({ "id": 198, "title": "Post 197 — l'été", "published": false }));
    assert_eq!(page["rows"].as_array().unwrap().len(), 3);
    // A parameter is never SQL.
    let none = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &r)],
        &sql("SELECT * FROM posts WHERE slug = ?", serde_json::json!(["x' OR '1'='1"])),
    )
    .await;
    assert_eq!(json(&none.body)["rows"], serde_json::json!([]));
    let bad =
        http(addr, "POST", "/v1/sql", &[("authorization", &r)], &sql("SELECT * FROM nowhere", serde_json::json!([])))
            .await;
    assert_eq!(bad.status, 404, "{}", bad.body);

    // Several statements, one transaction; rows as arrays on request.
    let res = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &w)],
        &serde_json::json!({
            "statements": [
                { "sql": "CREATE TABLE tags (id SERIAL PRIMARY KEY, post_id BIGINT NOT NULL, name TEXT NOT NULL)" },
                { "sql": "INSERT INTO tags (post_id, name) VALUES (?, ?), (?, ?)", "params": [1, "rust", 2, "web"] },
                { "sql": "SELECT p.title, group_concat(t.name, ',') AS tags FROM posts p JOIN tags t ON t.post_id = p.id GROUP BY p.id, p.title ORDER BY p.id" },
            ],
            "arrays": true,
        })
        .to_string(),
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    let all = json(&res.body);
    assert_eq!(all["results"][1]["rows_affected"], 2);
    assert_eq!(all["results"][2]["rows"], serde_json::json!([["Post 0 — l'été", "rust"], ["Post 1 — l'été", "web"]]));
    // A failing statement undoes the batch.
    let res = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &w)],
        &sql("INSERT INTO tags (post_id, name) VALUES (3, 'x'); INSERT INTO nowhere VALUES (1)", serde_json::json!([])),
    )
    .await;
    assert!(res.status >= 400);
    let count = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &r)],
        &sql("SELECT count(*) AS n FROM tags", serde_json::json!([])),
    )
    .await;
    assert_eq!(json(&count.body)["rows"][0]["n"], 2);

    // A read-only token reads, and nothing else.
    for (path, body) in [
        ("/v1/sql", sql("DELETE FROM posts", serde_json::json!([]))),
        ("/v1/sql", sql("DROP TABLE posts", serde_json::json!([]))),
        ("/v1/execute", "{}".to_owned()),
        ("/v1/transactions", String::new()),
        ("/v1/branches", r#"{"name":"x"}"#.to_owned()),
    ] {
        let res = http(addr, "POST", path, &[("authorization", &r)], &body).await;
        assert_eq!(res.status, 403, "{path}: {}", res.body);
        assert!(res.body.contains("only reads"), "{}", res.body);
    }
    let reader = NuageDb::connect(&running.url(), &read).await.unwrap();
    assert!(reader.branches().await.is_ok(), "reads work with the client too");
    let n: Vec<i64> = reader.raw("SELECT count(*) FROM posts", &[]).await.unwrap();
    assert_eq!(n, vec![200], "raw reads too");
    assert!(reader.raw::<i64>("DELETE FROM posts RETURNING id", &[]).await.is_err(), "not raw writes");
    let count = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &w)],
        &sql("SELECT COUNT(*) FROM posts", serde_json::json!([])),
    )
    .await;
    assert_eq!(json(&count.body)["rows"][0]["count"], 200);

    // CORS: only the application's websites, and the preflight is cached.
    let site = "https://blog.example";
    let pre = [
        ("origin", site),
        ("access-control-request-method", "POST"),
        ("access-control-request-headers", "authorization,content-type"),
    ];
    assert_eq!(http(addr, "OPTIONS", "/v1/sql", &pre, "").await.status, 403, "no website yet");
    let from_site = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &r), ("origin", site)],
        &sql("SELECT id FROM posts LIMIT 1", serde_json::json!([])),
    )
    .await;
    assert_eq!(from_site.status, 403);
    assert_eq!(
        server.set_app_origins("blog", &["https://Blog.example/", "http://localhost:3000"]).unwrap(),
        [site, "http://localhost:3000"]
    );
    assert!(server.set_app_origins("blog", &["blog.example/path"]).is_err());
    let res = http(addr, "OPTIONS", "/v1/sql", &pre, "").await;
    assert_eq!(res.status, 204);
    assert_eq!(res.headers["access-control-allow-origin"], site);
    assert_eq!(res.headers["access-control-max-age"], "86400");
    assert!(res.headers["access-control-allow-headers"].to_str().unwrap().contains("authorization"));
    let from_site = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &r), ("origin", site)],
        &sql("SELECT id FROM posts LIMIT 1", serde_json::json!([])),
    )
    .await;
    assert_eq!((from_site.status, from_site.headers["access-control-allow-origin"].to_str().unwrap()), (200, site));
    // Errors are readable by the page too; other websites get nothing.
    let denied = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &r), ("origin", site)],
        &sql("DELETE FROM posts", serde_json::json!([])),
    )
    .await;
    assert_eq!((denied.status, denied.headers.get("access-control-allow-origin").is_some()), (403, true));
    let evil = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &r), ("origin", "https://evil.example")],
        &sql("SELECT id FROM posts", serde_json::json!([])),
    )
    .await;
    assert_eq!((evil.status, evil.headers.get("access-control-allow-origin").is_none()), (403, true));
    // Another application's token from the blog's website: refused.
    let other = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", "Bearer t0ken"), ("origin", site)],
        &sql("SELECT 1 FROM posts", serde_json::json!([])),
    )
    .await;
    assert_eq!(other.status, 403);

    // Compressed for clients that accept it, plain for the others.
    let all = sql("SELECT * FROM posts", serde_json::json!([]));
    let (status, headers, body) =
        raw(addr, "POST", "/v1/sql", &[("authorization", &r), ("accept-encoding", "gzip, br")], &all).await;
    assert_eq!((status, headers["content-encoding"].to_str().unwrap()), (200, "gzip"));
    let mut plain = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(body.as_slice()), &mut plain).unwrap();
    assert_eq!(json(&plain)["rows"].as_array().unwrap().len(), 200);
    let (_, headers, body2) = raw(addr, "POST", "/v1/sql", &[("authorization", &r)], &all).await;
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(String::from_utf8(body2).unwrap(), plain);
    assert!(body.len() * 4 < plain.len(), "{} → {}", plain.len(), body.len());

    // The console shows the rights and the websites.
    let mut c = Console { addr, cookies: HashMap::new() };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let tokens = c.request("GET", "/admin/apps/blog/tokens", &[]).await;
    assert!(tokens.body.contains("read only") && tokens.body.contains("New read-only token"));
    let token = csrf(&tokens.body);
    let res = c
        .request(
            "POST",
            "/admin/apps/blog/origins",
            &[("csrf", &token), ("origins", "https://a.example\nhttps://b.example")],
        )
        .await;
    assert!(res.body.contains("https://a.example, https://b.example"), "{}", res.body);
    let overview = c.request("GET", "/admin/apps/blog", &[]).await;
    assert!(overview.body.contains("/v1/sql") && overview.body.contains("https://a.example"));
    let made = c.request("POST", "/admin/apps/blog/tokens", &[("csrf", &token), ("scope", "read")]).await;
    let new_read = token_in(&made.body);
    let res = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &auth(&new_read))],
        &sql("DELETE FROM posts", serde_json::json!([])),
    )
    .await;
    assert_eq!(res.status, 403);
    running.shutdown().await;
}

/// The console in French and Spanish: every page, form and message (a text
/// without its translation stops a debug build: an error page here).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn console_in_three_languages() {
    let server = Server::new(engine("langs"), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let (_, token) = server.create_app("shop", "La boutique").unwrap();
    let shop = NuageDb::connect(&running.url(), &token).await.unwrap();
    shop.create_table::<common::User>().await.unwrap();
    common::user("ada@x.dev", "Ada", Some(36), 1.0).insert(&shop).await.unwrap();

    // The browser's language, before any choice.
    let page = http(addr, "GET", "/admin/login", &[("accept-language", "es-ES,es;q=0.9,en;q=0.5")], "").await;
    assert!(
        page.body.contains(r#"<html data-lang-choice="auto" lang="es">"#) && page.body.contains("Contraseña"),
        "{}",
        page.body
    );

    for (code, words) in [
        (
            "fr",
            [
                "Applications",
                "Nouvelle application",
                "Jetons",
                "Réglages",
                "Sites web",
                "Mémoire par application",
                "trop peu : 16 Mio au moins",
                "pas une quantité de mémoire",
                "en vigueur dès maintenant",
                "Réglés au démarrage du serveur",
            ],
        ),
        (
            "es",
            [
                "Aplicaciones",
                "Nueva aplicación",
                "Tokens",
                "Ajustes",
                "Sitios web",
                "Memoria por aplicación",
                "es demasiado poco",
                "no es una cantidad de memoria",
                "en vigor desde ahora",
                "Definidos al arrancar el servidor",
            ],
        ),
    ] {
        let mut c = Console { addr, cookies: HashMap::new() };
        // `?lang=` sets the language, for every page after.
        let res = c.request("GET", &format!("/admin/login?lang={code}"), &[]).await;
        assert_eq!(res.status, 303);
        let set = res.headers["set-cookie"].to_str().unwrap();
        assert!(set.starts_with(&format!("nuage_lang={code}")), "{set}");
        c.cookies.insert("nuage_lang".into(), code.into());
        let login = c.request("GET", "/admin/login", &[]).await;
        assert!(login.body.contains(&format!(r#"<html lang="{code}">"#)));
        c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
        let list = c.request("GET", "/admin", &[]).await;
        let token = csrf(&list.body);
        let mut all = list.body.clone();
        for path in [
            "/admin/server",
            "/admin/settings",
            "/admin/apps/shop",
            "/admin/apps/shop/tables",
            "/admin/apps/shop/tables/users",
            "/admin/apps/shop/query",
            "/admin/apps/shop/branches",
            "/admin/apps/shop/storage",
            "/admin/apps/shop/tokens",
            "/admin/apps/shop/settings",
            "/admin/apps/nuage/settings",
            "/admin/apps/nowhere",
        ] {
            let res = c.request("GET", path, &[]).await;
            assert!(res.status < 500, "{code} {path}: {}", res.body);
            all.push_str(&res.body);
        }
        let f = |extra: &[(&'static str, &'static str)]| {
            let mut v = vec![("csrf", token.as_str())];
            v.extend_from_slice(extra);
            v
        };
        for (path, form) in [
            ("/admin/apps", f(&[("name", "blog"), ("description", "")])),
            ("/admin/apps", f(&[("name", "Bad Name")])),
            ("/admin/apps/shop/query", f(&[("sql", "SELECT name FROM users")])),
            ("/admin/apps/shop/query", f(&[("sql", "DELETE FROM users WHERE age > 100")])),
            ("/admin/apps/shop/query", f(&[("sql", "DELETE FROM users WHERE age > 100"), ("confirm", "yes")])),
            ("/admin/apps/shop/query", f(&[("sql", "SELECT nope")])),
            ("/admin/apps/shop/branches", f(&[("name", "preview"), ("from", "")])),
            ("/admin/apps/shop/branches/preview/reset", f(&[])),
            ("/admin/apps/shop/branches/preview/delete", f(&[])),
            ("/admin/apps/shop/branches/nope/delete", f(&[])),
            ("/admin/apps/shop/storage/checkpoint", f(&[])),
            ("/admin/apps/shop/storage/integrity", f(&[])),
            ("/admin/apps/shop/storage/compact", f(&[])),
            ("/admin/apps/shop/storage/backup", f(&[])),
            ("/admin/apps/shop/tokens", f(&[("scope", "read")])),
            ("/admin/apps/shop/tokens/zzzz/revoke", f(&[])),
            ("/admin/apps/shop/origins", f(&[("origins", "https://shop.example")])),
            ("/admin/apps/shop/origins", f(&[("origins", "")])),
            ("/admin/apps/shop/description", f(&[("description", "Boutique")])),
            ("/admin/apps/blog/delete", f(&[("confirm", "no")])),
            ("/admin/apps/blog/delete", f(&[("confirm", "blog")])),
            // The settings: saved, refused in the console's language, given back.
            (
                "/admin/settings/memory",
                f(&[("memory.total_mb", "auto"), ("memory.cache_mb", "64 Mio"), ("memory.kv_mb", "auto")]),
            ),
            ("/admin/settings/memory", f(&[("memory.cache_mb", "1")])),
            ("/admin/settings/memory", f(&[("memory.cache_mb", "64 MiB")])),
            (
                "/admin/settings/limits",
                f(&[("statement.memory_mb", "auto"), ("statement.seconds", "30"), ("postgres.connections", "50")]),
            ),
            ("/admin/settings/visibility", f(&[("status.public", "true")])),
            ("/admin/settings/visibility", f(&[])),
            ("/admin/settings/reset", f(&[("key", "memory.cache_mb")])),
            ("/admin/settings/reset", f(&[("key", "nothing")])),
            ("/admin/settings/nothing", f(&[])),
            ("/admin/apps/shop/memory", f(&[("cache_mb", "8 Mio"), ("kv_mb", "auto"), ("back", "settings")])),
            ("/admin/apps/shop/memory", f(&[("cache_mb", "beaucoup"), ("kv_mb", "")])),
            ("/admin/apps/shop/memory", f(&[("cache_mb", "auto"), ("kv_mb", "auto")])),
        ] {
            let res = c.request("POST", path, &form).await;
            assert!(res.status < 500, "{code} POST {path}: {}", res.body);
            all.push_str(&res.body);
        }
        for w in words {
            assert!(all.contains(w), "{code}: {w}");
        }
        for english in [
            "Log out",
            "New application",
            "Size on disk",
            "Save the websites",
            "Checkpoint now",
            "Save the memory",
            "Set when the server starts",
            "Nothing changed.",
            "is too little",
        ] {
            assert!(!all.contains(english), "{code}: `{english}` left in English");
        }
        c.request("POST", "/admin/logout", &[("csrf", &token)]).await;
    }
    running.shutdown().await;
}

/// The management API: `/api/apps` creates applications and their tokens with
/// `NUAGE_ADMIN_TOKEN`, and nothing else opens it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn management_api() {
    use common::{User, user};
    let admin = "a".repeat(nuage::server::MIN_ADMIN_TOKEN);
    let bearer = format!("Bearer {admin}");
    let auth: &[(&str, &str)] = &[("authorization", &bearer)];
    let json = |r: &Http| serde_json::from_str::<serde_json::Value>(&r.body).unwrap();

    // Without NUAGE_ADMIN_TOKEN, the API is off, and says how to turn it on.
    let off = Server::new(engine("manage-off"), options());
    let running = off.listen("127.0.0.1:0").await.unwrap();
    let r = http(running.local_addr(), "GET", "/api/apps", &[("authorization", "Bearer t0ken")], "").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(json(&r)["error"]["message"].as_str().unwrap().contains("NUAGE_ADMIN_TOKEN"));
    running.shutdown().await;

    let server = Server::new(engine("manage"), ServerOptions { admin_token: Some(admin.clone()), ..options() });
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();

    // No token, a wrong one, an application's token: refused.
    for headers in [&[][..], &[("authorization", "Bearer nope")][..], &[("authorization", "Bearer t0ken")][..]] {
        let r = http(addr, "GET", "/api/apps", headers, "").await;
        assert_eq!(r.status, 401, "{headers:?}: {}", r.body);
        assert_eq!(json(&r)["error"]["kind"], "unauthorized");
    }

    // A new application: 201, its token once, and what to paste in its configuration.
    let made = http(addr, "POST", "/api/apps", auth, r#"{"name": "shop", "description": "La boutique"}"#).await;
    assert_eq!(made.status, 201, "{}", made.body);
    let made = json(&made);
    let token = made["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("nuage_"));
    assert_eq!(made["application"]["name"], "shop");
    assert_eq!(made["application"]["description"], "La boutique");
    assert_eq!(made["env"]["NUAGE_TOKEN"], token.as_str());
    assert_eq!(made["env"]["NUAGE_URL"], running.url().trim_end_matches('/'));
    assert_eq!(made["application"]["tokens"].as_array().unwrap().len(), 1);
    assert!(!made.to_string().contains("digest"));

    // The token opens the new database, and only it.
    let shop = NuageDb::connect(&running.url(), &token).await.unwrap();
    shop.create_table::<User>().await.unwrap();
    let mut ada = user("ada@shop.fr", "Ada", None, 1.0);
    ada.insert(&shop).await.unwrap();
    let first = NuageDb::connect(&running.url(), "t0ken").await.unwrap();
    assert!(first.create_table_if_not_exists::<User>().await.is_ok());
    assert_eq!(User::query().count(&first).await.unwrap(), 0);
    assert_eq!(User::query().count(&shop).await.unwrap(), 1);

    // A name already taken: what Memoire reads as `Error::UniqueViolation`.
    let taken = json(&http(addr, "POST", "/api/apps", auth, r#"{"name": "shop"}"#).await);
    assert_eq!(taken["error"]["kind"], "unique_violation");
    assert_eq!(
        (taken["error"]["table"].as_str(), taken["error"]["column"].as_str()),
        (Some("applications"), Some("name"))
    );

    // Refusals, with a reason.
    for (body, status, words) in [
        (r#"{"name": "shop"}"#, 409, "already an application"),
        (r#"{"name": "Not Valid"}"#, 400, "invalid application name"),
        (r#"{"description": "x"}"#, 400, "`name` is required"),
        (r#"{"name": 7}"#, 400, "`name` is a string"),
        ("[]", 400, "JSON object"),
        ("{", 400, "invalid JSON"),
    ] {
        let r = http(addr, "POST", "/api/apps", auth, body).await;
        assert_eq!(r.status, status, "{body}: {}", r.body);
        assert!(json(&r)["error"]["message"].as_str().unwrap().contains(words), "{body}: {}", r.body);
    }

    // The list, and one application.
    let list = json(&http(addr, "GET", "/api/apps", auth, "").await);
    let names: Vec<&str> =
        list["applications"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["nuage", "shop"]);
    assert_eq!(list["applications"][0]["first"], true);
    assert_eq!(list["applications"][0]["env_token"], true);
    let one = http(addr, "GET", "/api/apps/shop", auth, "").await;
    assert_eq!((one.status, json(&one)["name"].as_str()), (200, Some("shop")));
    assert_eq!(http(addr, "GET", "/api/apps/nothing", auth, "").await.status, 404);
    assert_eq!(http(addr, "DELETE", "/api/apps/shop", auth, "").await.status, 405);

    // More tokens: a read-only one reads and never writes; revoked, it opens nothing.
    let r = http(addr, "POST", "/api/apps/shop/tokens", auth, r#"{"read_only": true}"#).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let reader = json(&r)["token"].as_str().unwrap().to_owned();
    assert_eq!(json(&r)["read_only"], true);
    let read = NuageDb::connect(&running.url(), &reader).await.unwrap();
    assert_eq!(User::query().count(&read).await.unwrap(), 1);
    assert!(user("bob@shop.fr", "Bob", None, 2.0).insert(&read).await.is_err());
    let r = http(addr, "POST", "/api/apps/shop/tokens", auth, "").await;
    assert_eq!((r.status, json(&r)["read_only"].as_bool()), (201, Some(false)));
    let tokens = json(&http(addr, "GET", "/api/apps/shop", auth, "").await)["tokens"].clone();
    assert_eq!(tokens.as_array().unwrap().len(), 3);
    let id =
        tokens.as_array().unwrap().iter().find(|t| t["read_only"] == true).unwrap()["id"].as_str().unwrap().to_owned();
    assert!(reader.contains(&id));
    let gone = http(addr, "DELETE", &format!("/api/apps/shop/tokens/{id}"), auth, "").await;
    assert_eq!(gone.status, 200, "{}", gone.body);
    assert_eq!(http(addr, "DELETE", &format!("/api/apps/shop/tokens/{id}"), auth, "").await.status, 404);
    let r = http(addr, "GET", "/v1/ping", &[("authorization", &format!("Bearer {reader}"))], "").await;
    assert_eq!(r.status, 401);
    assert_eq!(http(addr, "POST", "/api/apps/nothing/tokens", auth, "").await.status, 404);

    // `nuage apps create` and `nuage apps list`, over the same API.
    let lines = nuage::keepawake::create_app(&running.url(), &admin, "blog", "Le blog").await.unwrap();
    let blog_token = lines.lines().find_map(|l| l.strip_prefix("NUAGE_TOKEN=")).unwrap().to_owned();
    assert!(lines.starts_with(&format!("NUAGE_URL={}", running.url().trim_end_matches('/'))), "{lines}");
    assert!(NuageDb::connect(&running.url(), &blog_token).await.is_ok());
    let listed = nuage::keepawake::list_apps(&running.url(), &admin).await.unwrap();
    assert!(listed.contains("blog\t1 token(s)\tLe blog"), "{listed}");
    assert!(listed.starts_with("nuage\t1 token(s)"), "NUAGE_TOKEN counts: {listed}");
    let refused = nuage::keepawake::create_app(&running.url(), "wrong", "x", "").await.unwrap_err();
    assert!(refused.contains("NUAGE_ADMIN_TOKEN"), "{refused}");
    let twice = nuage::keepawake::create_app(&running.url(), &admin, "blog", "").await.unwrap_err();
    assert!(twice.contains("already an application"), "{twice}");

    // Described for code generators, with a security scheme of its own.
    let spec: serde_json::Value =
        serde_json::from_str(&http(addr, "GET", "/v1/openapi.json", &[], "").await.body).unwrap();
    for path in ["/api/apps", "/api/apps/{name}", "/api/apps/{name}/tokens", "/api/apps/{name}/tokens/{id}"] {
        assert!(spec["paths"][path].is_object(), "{path}");
    }
    assert_eq!(spec["paths"]["/api/apps"]["post"]["security"][0]["adminToken"], serde_json::json!([]));
    running.shutdown().await;
}

/// The management token: the whole status, as a console session sees it, and
/// the websites of an application.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn management_token_status_and_websites() {
    let admin = "m".repeat(nuage::server::MIN_ADMIN_TOKEN);
    let bearer = format!("Bearer {admin}");
    let auth: &[(&str, &str)] = &[("authorization", &bearer)];
    let json = |r: &Http| serde_json::from_str::<serde_json::Value>(&r.body).unwrap();
    let names = |j: &serde_json::Value| -> Vec<String> {
        j["databases"].as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap().to_owned()).collect()
    };

    // Without NUAGE_ADMIN_TOKEN, no bearer opens the whole status.
    let off = Server::new(engine("manage-status-off"), options());
    let running = off.listen("127.0.0.1:0").await.unwrap();
    assert_eq!(http(running.local_addr(), "GET", "/api/status", auth, "").await.status, 401);
    running.shutdown().await;

    let server = Server::new(engine("manage-status"), ServerOptions { admin_token: Some(admin.clone()), ..options() });
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let (_, shop_token) = server.create_app("shop", "").unwrap();
    let shop_bearer = format!("Bearer {shop_token}");
    let shop_auth: &[(&str, &str)] = &[("authorization", &shop_bearer)];

    // The management token sees every application, with the version.
    let all = http(addr, "GET", "/api/status", auth, "").await;
    assert_eq!(all.status, 200, "{}", all.body);
    let all = json(&all);
    assert_eq!(all["version"], nuage::VERSION);
    assert_eq!(all["applications"], 2);
    assert_eq!(names(&all), ["nuage", "shop"]);
    // An application's token still sees that application only.
    let own = http(addr, "GET", "/api/status", shop_auth, "").await;
    assert_eq!((own.status, names(&json(&own))), (200, vec!["shop".to_owned()]));
    let first = json(&http(addr, "GET", "/api/status", &[("authorization", "Bearer t0ken")], "").await);
    assert_eq!(names(&first), ["nuage"]);
    // A wrong token, one character short or one too many: refused.
    let (short, long) = (format!("Bearer {}", &admin[1..]), format!("Bearer {admin}x"));
    for wrong in ["Bearer nope", short.as_str(), long.as_str()] {
        let r = http(addr, "GET", "/api/status", &[("authorization", wrong)], "").await;
        assert_eq!(r.status, 401, "{wrong}: {}", r.body);
        assert!(json(&r)["error"]["message"].as_str().unwrap().contains("management token"), "{}", r.body);
    }
    // The stream too.
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(conn);
    let req = Request::get("/api/status/stream")
        .header("host", addr.to_string())
        .header("authorization", &bearer)
        .body(Full::new(Bytes::new()))
        .unwrap();
    let res = sender.send_request(req).await.unwrap();
    assert_eq!(res.status(), 200);
    let mut body = res.into_body();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !text.contains("event: status\ndata: ") || !text.ends_with("\n\n") {
        let frame =
            tokio::time::timeout_at(deadline, body.frame()).await.expect("a status within 10 s").unwrap().unwrap();
        if let Some(data) = frame.data_ref() {
            text.push_str(&String::from_utf8_lossy(data));
        }
    }
    let event = text.split("event: status\ndata: ").nth(1).unwrap().split("\n\n").next().unwrap();
    assert_eq!(names(&serde_json::from_str(event).unwrap()), ["nuage", "shop"]);
    drop(body);

    // The websites of an application: set, read back, refused, removed.
    let site = "https://shop.example";
    let set = http(
        addr,
        "POST",
        "/api/apps/shop/origins",
        auth,
        r#"{"origins": ["https://Shop.example/", "http://localhost:3000", "http://localhost:3000"]}"#,
    )
    .await;
    assert_eq!(set.status, 200, "{}", set.body);
    let both = serde_json::json!([site, "http://localhost:3000"]);
    assert_eq!((json(&set)["name"].as_str(), &json(&set)["origins"]), (Some("shop"), &both));
    assert_eq!(json(&http(addr, "GET", "/api/apps/shop", auth, "").await)["origins"], both);
    let status = json(&http(addr, "GET", "/api/status", shop_auth, "").await);
    assert_eq!(status["databases"][0]["websites"], both);

    // A page of the site may call the application from the browser.
    let pre = [
        ("origin", site),
        ("access-control-request-method", "POST"),
        ("access-control-request-headers", "authorization,content-type"),
    ];
    let res = http(addr, "OPTIONS", "/v1/sql", &pre, "").await;
    assert_eq!((res.status, res.headers["access-control-allow-origin"].to_str().unwrap()), (204, site));
    let from_site =
        http(addr, "POST", "/v1/sql", &[shop_auth[0], ("origin", site)], r#"{"sql": "SELECT 1 AS one"}"#).await;
    assert_eq!(from_site.status, 200, "{}", from_site.body);
    assert_eq!(from_site.headers["access-control-allow-origin"], site);

    // Refusals say why, in the language asked for; what was there stays.
    for (body, words) in [
        (r#"{"origins": ["shop.example/path"]}"#, "`shop.example/path` is not an origin"),
        (r#"{"origins": ["https://shop.example/fr"]}"#, "scheme and host, no path"),
        (r#"{"origins": "https://shop.example"}"#, "JSON object"),
        (r#"{"origins": [7]}"#, "JSON object"),
        (r#"{"websites": []}"#, "JSON object"),
        ("[]", "JSON object"),
        ("", "JSON object"),
    ] {
        let r = http(addr, "POST", "/api/apps/shop/origins", auth, body).await;
        assert_eq!(r.status, 400, "{body}: {}", r.body);
        assert_eq!(json(&r)["error"]["kind"], "validation");
        assert!(json(&r)["error"]["message"].as_str().unwrap().contains(words), "{body}: {}", r.body);
    }
    let french = [auth[0], ("accept-language", "fr-FR,fr;q=0.9")];
    let r = http(addr, "POST", "/api/apps/shop/origins", &french, r#"{"origins": ["ftp://shop.example"]}"#).await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(
        json(&r)["error"]["message"],
        "`ftp://shop.example` n'est pas une origine : écrivez `https://site.fr` (schéma et hôte, sans chemin), ou `*`"
    );
    assert_eq!(json(&http(addr, "GET", "/api/apps/shop", auth, "").await)["origins"], both);
    assert_eq!(http(addr, "POST", "/api/apps/nothing/origins", auth, r#"{"origins": []}"#).await.status, 404);
    assert_eq!(http(addr, "GET", "/api/apps/shop/origins", auth, "").await.status, 405);
    assert_eq!(http(addr, "DELETE", "/api/apps/shop/origins", auth, "").await.status, 405);
    let r = http(addr, "POST", "/api/apps/shop/origins", shop_auth, r#"{"origins": ["*"]}"#).await;
    assert_eq!(r.status, 401, "an application's token never opens it: {}", r.body);

    // The console says the same refusal in its language.
    let mut c = Console { addr, cookies: HashMap::from([("nuage_lang".to_owned(), "es".to_owned())]) };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let token = csrf(&c.request("GET", "/admin/apps/shop/settings", &[]).await.body);
    let res = c.request("POST", "/admin/apps/shop/origins", &[("csrf", &token), ("origins", "shop.example/x")]).await;
    assert!(res.body.contains("no es un origen"), "{}", res.body);

    // An empty list removes them: the browser is refused again.
    let none = http(addr, "POST", "/api/apps/shop/origins", auth, r#"{"origins": []}"#).await;
    assert_eq!((none.status, &json(&none)["origins"]), (200, &serde_json::json!([])));
    assert_eq!(http(addr, "OPTIONS", "/v1/sql", &pre, "").await.status, 403);
    let spec: serde_json::Value =
        serde_json::from_str(&http(addr, "GET", "/v1/openapi.json", &[], "").await.body).unwrap();
    assert_eq!(spec["paths"]["/api/apps/{name}/origins"]["post"]["security"][0]["adminToken"], serde_json::json!([]));
    running.shutdown().await;
}

/// `/v1/files`: each application's files in a bucket, reached through signed links.
#[tokio::test]
async fn files_through_signed_links() {
    let json = |r: &Http| serde_json::from_str::<serde_json::Value>(&r.body).unwrap();

    // Without a bucket, the API says how to set one.
    let off = Server::new(engine("files-off"), options());
    let running = off.listen("127.0.0.1:0").await.unwrap();
    let r = http(running.local_addr(), "GET", "/v1/files", &[("authorization", "Bearer t0ken")], "").await;
    assert_eq!(r.status, 501, "{}", r.body);
    assert!(json(&r)["error"]["message"].as_str().unwrap().contains("NUAGE_FILES_S3_BUCKET"));
    running.shutdown().await;

    let (s3, objects) = fake_s3().await;
    let files = nuage::server::FileStore::new(
        nuage::s3::S3Options {
            endpoint: format!("http://{s3}"),
            bucket: "bucket".into(),
            region: "auto".into(),
            prefix: "files/".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
        },
        600,
    )
    .unwrap();
    let server = Server::new(engine("files"), ServerOptions { files: Some(Arc::new(files)), ..options() });
    let (_, token) = server.create_app("maps", "").unwrap();
    let read = server.new_app_read_only_token("maps").unwrap();
    let (_, other) = server.create_app("other", "").unwrap();
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let write = format!("Bearer {token}");
    let write: &[(&str, &str)] = &[("authorization", &write)];
    let read = format!("Bearer {read}");
    let read: &[(&str, &str)] = &[("authorization", &read)];
    let other = format!("Bearer {other}");
    let other: &[(&str, &str)] = &[("authorization", &other)];
    // A link of the fake bucket: its path and query, on `s3`.
    let on_s3 = |url: &str| url.strip_prefix(&format!("http://{s3}")).unwrap().to_owned();

    let info = http(addr, "GET", "/v1/info", read, "").await;
    assert_eq!(json(&info)["files"], true);

    // An upload link, then the bytes straight to the bucket.
    let link = http(addr, "POST", "/v1/files/regions/fr.tar", write, "").await;
    assert_eq!(link.status, 200, "{}", link.body);
    let link = json(&link);
    assert_eq!(link["method"], "PUT");
    let url = link["url"].as_str().unwrap();
    assert!(url.contains("/bucket/files/maps/regions/fr.tar?") && url.contains("X-Amz-Expires=600"), "{url}");
    let put = http(s3, "PUT", &on_s3(url), &[], "des tuiles").await;
    assert_eq!(put.status, 200, "{}", put.body);
    assert_eq!(objects.lock().unwrap()["files/maps/regions/fr.tar"], b"des tuiles");

    // A read-only token lists, and downloads through a redirect.
    let list = http(addr, "GET", "/v1/files", read, "").await;
    assert_eq!(list.status, 200, "{}", list.body);
    let list = json(&list);
    assert_eq!(list["count"], 1);
    assert_eq!(list["bytes"], 10);
    assert_eq!(list["files"][0]["name"], "regions/fr.tar");
    assert_eq!(list["files"][0]["size"], 10);
    assert_eq!(list["files"][0]["etag"], "e");
    assert_eq!(json(&http(addr, "GET", "/v1/files?prefix=regions%2Ff", read, "").await)["count"], 1);
    assert_eq!(json(&http(addr, "GET", "/v1/files?prefix=routes", read, "").await)["count"], 0);
    let get = http(addr, "GET", "/v1/files/regions/fr.tar", read, "").await;
    assert_eq!(get.status, 307, "{}", get.body);
    let location = get.headers["location"].to_str().unwrap().to_owned();
    assert_eq!(http(s3, "GET", &on_s3(&location), &[], "").await.body, "des tuiles");
    let as_json = json(&http(addr, "GET", "/v1/files/regions/fr.tar?link", read, "").await);
    assert!(as_json["url"].as_str().unwrap().contains("X-Amz-Signature="));
    assert!(as_json["expires_at"].as_str().unwrap().ends_with('Z'));
    let named = json(&http(addr, "GET", "/v1/files/regions/fr.tar?link&download=france.tar", read, "").await);
    assert!(named["url"].as_str().unwrap().contains("response-content-disposition=attachment"), "{named}");

    // A read-only token neither uploads nor deletes; bad names are refused.
    assert_eq!(http(addr, "POST", "/v1/files/x", read, "").await.status, 403);
    assert_eq!(http(addr, "DELETE", "/v1/files/regions/fr.tar", read, "").await.status, 403);
    for bad in ["/v1/files/a%20b", "/v1/files/../other/x", "/v1/files/a//b"] {
        let r = http(addr, "POST", bad, write, "").await;
        assert_eq!(r.status, 400, "{bad}: {}", r.body);
    }
    // No token: no files.
    assert_eq!(http(addr, "GET", "/v1/files", &[], "").await.status, 401);

    // The live status says what the application keeps: counted in the
    // background, so the first answer may come before the count.
    let mut counted = serde_json::Value::Null;
    for _ in 0..100 {
        let status = json(&http(addr, "GET", "/api/status", write, "").await);
        counted = status["databases"][0]["files"].clone();
        if !counted.is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(counted, serde_json::json!({ "count": 1, "bytes": 10 }));

    // Another application sees none of them.
    assert_eq!(json(&http(addr, "GET", "/v1/files", other, "").await)["count"], 0);
    assert_eq!(json(&http(addr, "GET", "/v1/files?prefix=..%2Fmaps", other, "").await)["count"], 0);

    // Deleted.
    let gone = http(addr, "DELETE", "/v1/files/regions/fr.tar", write, "").await;
    assert_eq!(gone.status, 200, "{}", gone.body);
    assert!(objects.lock().unwrap().is_empty());
    assert_eq!(json(&http(addr, "GET", "/v1/files", read, "").await)["count"], 0);
    running.shutdown().await;
}

/// `/v1/kv` and the key-value port: the key-value store of each application.
#[tokio::test]
async fn key_value_store() {
    key_value_store_in(engine("kv"), false).await;
}

/// The same requests and the same answers with the keys in each
/// application's database (`NUAGE_KV_STORAGE=database`).
#[tokio::test]
async fn key_value_store_in_the_database() {
    let options = EngineOptions { sync: false, kv_in_database: true, ..EngineOptions::default() };
    key_value_store_in(Engine::open(temp_dir("kv-database"), options).unwrap(), true).await;
}

/// The key-value store end to end, on a server whose first engine is
/// `engine`: in memory, or in the databases (`in_database`).
async fn key_value_store_in(engine: Arc<Engine>, in_database: bool) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let json = |r: &Http| serde_json::from_str::<serde_json::Value>(&r.body).unwrap();
    let storage = if in_database { "database" } else { "memory" };
    let server = Server::new(engine, ServerOptions { kv_bytes: 1 << 20, ..options() });
    let (_, token) = server.create_app("shop", "").unwrap();
    let read = server.new_app_read_only_token("shop").unwrap();
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let port = server.listen_kv("127.0.0.1:0", nuage::KvOptions::default()).await.unwrap();
    let addr = running.local_addr();
    let write = format!("Bearer {token}");
    let write: &[(&str, &str)] = &[("authorization", &write)];
    let read_header = format!("Bearer {read}");
    let read_only: &[(&str, &str)] = &[("authorization", &read_header)];
    let first: &[(&str, &str)] = &[("authorization", "Bearer t0ken")];

    assert_eq!(json(&http(addr, "GET", "/v1/info", write, "").await)["kv"], true);

    // A value, as it was written, with its expiry.
    let set = http(addr, "PUT", "/v1/kv/session%3A42?ttl=60", write, "ada\n\u{e9}").await;
    assert_eq!(set.status, 200, "{}", set.body);
    assert_eq!(json(&set)["set"], true);
    let got = http(addr, "GET", "/v1/kv/session:42", read_only, "").await;
    assert_eq!((got.status, got.body.as_str()), (200, "ada\n\u{e9}"));
    let ttl: u64 = got.headers["nuage-ttl-ms"].to_str().unwrap().parse().unwrap();
    assert!(ttl > 50_000 && ttl <= 60_000, "{ttl}");
    assert_eq!(http(addr, "GET", "/v1/kv/nope", read_only, "").await.status, 404);

    // A lock, a counter with its window, an expiry changed.
    assert_eq!(json(&http(addr, "PUT", "/v1/kv/lock?nx&ttl=0.5", write, "me").await)["set"], true);
    assert_eq!(json(&http(addr, "PUT", "/v1/kv/lock?nx&ttl=0.5", write, "you").await)["set"], false);
    assert_eq!(json(&http(addr, "POST", "/v1/kv/hits?incr&ttl=60", write, "").await)["value"], 1);
    assert_eq!(json(&http(addr, "POST", "/v1/kv/hits?incr=9", write, "").await)["value"], 10);
    assert_eq!(http(addr, "POST", "/v1/kv/session:42?incr", write, "").await.status, 400);
    assert_eq!(json(&http(addr, "POST", "/v1/kv/session:42?persist", write, "").await)["set"], true);
    assert!(!http(addr, "GET", "/v1/kv/session:42", write, "").await.headers.contains_key("nuage-ttl-ms"));
    assert_eq!(json(&http(addr, "POST", "/v1/kv/session:42?expire=30", write, "").await)["set"], true);
    assert_eq!(http(addr, "PUT", "/v1/kv/k?ttl=never", write, "v").await.status, 400);

    // Commands as JSON: one, or several in one round trip.
    let one = http(addr, "POST", "/v1/kv", write, r#"["SET", "greeting", "bonjour", "EX", 60]"#).await;
    assert_eq!(json(&one)["result"], "OK", "{}", one.body);
    let many = http(
        addr,
        "POST",
        "/v1/kv",
        write,
        r#"[["GET", "greeting"], ["INCRBY", "hits", 5], ["TTL", "greeting"], ["GET", "nope"], ["LPUSH", "l", "x"]]"#,
    )
    .await;
    let results = &json(&many)["results"];
    assert_eq!(results[0], "bonjour");
    assert_eq!(results[1], 15);
    assert_eq!(results[2], 60);
    assert!(results[3].is_null());
    assert!(results[4]["error"].as_str().unwrap().contains("unknown command"));
    assert_eq!(http(addr, "POST", "/v1/kv", write, r#"["GET"]"#).await.status, 400);
    assert_eq!(http(addr, "POST", "/v1/kv", write, r#"{"commands": "GET"}"#).await.status, 400);

    // The keys and the figures.
    let list = json(&http(addr, "GET", "/v1/kv?prefix=s", read_only, "").await);
    assert_eq!(list["count"], 1);
    assert_eq!(list["keys"][0]["key"], "session:42");
    assert_eq!(list["keys"][0]["size"], 6);
    assert_eq!(list["stats"]["keys"], 4);
    // In the database, nothing is evicted: no limit.
    assert_eq!(list["stats"]["max_bytes"], if in_database { 0 } else { 1 << 20 });
    assert_eq!(list["stats"]["evictions"], 0);
    assert_eq!(list["stats"]["storage"], storage);

    // A read-only token reads, and nothing else; no token, nothing.
    assert_eq!(http(addr, "PUT", "/v1/kv/k", read_only, "v").await.status, 403);
    assert_eq!(http(addr, "DELETE", "/v1/kv/hits", read_only, "").await.status, 403);
    assert_eq!(http(addr, "POST", "/v1/kv/hits?incr", read_only, "").await.status, 403);
    assert_eq!(http(addr, "POST", "/v1/kv", read_only, r#"["DEL", "hits"]"#).await.status, 403);
    assert_eq!(json(&http(addr, "POST", "/v1/kv", read_only, r#"["GET", "hits"]"#).await)["result"], "15");
    assert_eq!(http(addr, "GET", "/v1/kv/hits", &[], "").await.status, 401);

    // Another application has its own store.
    assert_eq!(http(addr, "GET", "/v1/kv/hits", first, "").await.status, 404);
    assert_eq!(json(&http(addr, "GET", "/v1/kv", first, "").await)["count"], 0);

    // The key-value port (RESP), on the same store: the token is the password.
    let mut conn = TcpStream::connect(port.local_addr()).await.unwrap();
    let say = async |conn: &mut TcpStream, command: &[&str]| -> String {
        let mut wire = format!("*{}\r\n", command.len());
        for arg in command {
            wire.push_str(&format!("${}\r\n{arg}\r\n", arg.len()));
        }
        conn.write_all(wire.as_bytes()).await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = conn.read(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };
    assert!(say(&mut conn, &["GET", "hits"]).await.starts_with("-NOAUTH"));
    assert!(say(&mut conn, &["AUTH", "nope"]).await.starts_with("-WRONGPASS"));
    assert_eq!(say(&mut conn, &["AUTH", "default", &token]).await, "+OK\r\n");
    assert_eq!(say(&mut conn, &["PING"]).await, "+PONG\r\n");
    assert_eq!(say(&mut conn, &["GET", "hits"]).await, "$2\r\n15\r\n");
    assert_eq!(say(&mut conn, &["SET", "from-the-port", "1", "EX", "30"]).await, "+OK\r\n");
    assert_eq!(say(&mut conn, &["SELECT", "0"]).await, "+OK\r\n");
    assert!(say(&mut conn, &["SELECT", "1"]).await.starts_with("-ERR"));
    assert_eq!(say(&mut conn, &["CLIENT", "SETNAME", "essai"]).await, "+OK\r\n");
    assert!(say(&mut conn, &["HELLO", "4"]).await.starts_with("-NOPROTO"));
    assert!(say(&mut conn, &["HELLO", "2"]).await.starts_with("*14\r\n$6\r\nserver\r\n"));
    assert_eq!(say(&mut conn, &["GET", "nope"]).await, "$-1\r\n");
    // RESP3: a map, and its own "nothing".
    assert!(say(&mut conn, &["HELLO", "3"]).await.starts_with("%7\r\n$6\r\nserver\r\n"));
    assert_eq!(say(&mut conn, &["GET", "nope"]).await, "_\r\n");
    assert!(say(&mut conn, &["HELLO", "2"]).await.starts_with("*14\r\n"));
    // A pipeline: two commands sent together, answered together.
    conn.write_all(b"*2\r\n$4\r\nINCR\r\n$4\r\nhits\r\nGET from-the-port\r\n").await.unwrap();
    let mut answer = String::new();
    while !answer.ends_with("$1\r\n1\r\n") {
        let mut buf = [0u8; 256];
        let n = conn.read(&mut buf).await.unwrap();
        assert!(n > 0, "{answer:?}");
        answer.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert_eq!(answer, ":16\r\n$1\r\n1\r\n");
    // A transaction: queued, then run as one.
    assert!(say(&mut conn, &["EXEC"]).await.starts_with("-ERR EXEC without MULTI"));
    assert_eq!(say(&mut conn, &["MULTI"]).await, "+OK\r\n");
    assert_eq!(say(&mut conn, &["INCR", "hits"]).await, "+QUEUED\r\n");
    assert_eq!(say(&mut conn, &["GET", "hits"]).await, "+QUEUED\r\n");
    assert_eq!(http(addr, "GET", "/v1/kv/hits", read_only, "").await.body, "16", "not run before EXEC");
    assert_eq!(say(&mut conn, &["EXEC"]).await, "*2\r\n:17\r\n$2\r\n17\r\n");
    assert_eq!(say(&mut conn, &["MULTI"]).await, "+OK\r\n");
    assert_eq!(say(&mut conn, &["DECR", "hits"]).await, "+QUEUED\r\n");
    assert_eq!(say(&mut conn, &["DISCARD"]).await, "+OK\r\n");
    assert_eq!(say(&mut conn, &["DECR", "hits"]).await, ":16\r\n");
    assert_eq!(say(&mut conn, &["QUIT"]).await, "+OK\r\n");
    // What the port wrote, HTTP reads.
    assert_eq!(http(addr, "GET", "/v1/kv/from-the-port", read_only, "").await.body, "1");

    // A read-only token over the port; the HELLO that signs in.
    let mut conn = TcpStream::connect(port.local_addr()).await.unwrap();
    assert!(say(&mut conn, &["HELLO", "2", "AUTH", "default", &read]).await.starts_with("*14\r\n"));
    assert_eq!(say(&mut conn, &["GET", "hits"]).await, "$2\r\n16\r\n");
    assert!(say(&mut conn, &["DEL", "hits"]).await.starts_with("-READONLY"));
    drop(conn);

    // Memoire's client, `NuageKv`, on the same store.
    {
        use memoire_orm::NuageKv;
        use std::time::Duration;
        let kv = NuageKv::new(&running.url(), &token).unwrap();
        assert_eq!(kv.get_string("hits").await.unwrap().as_deref(), Some("16"));
        assert_eq!(kv.get("nope").await.unwrap(), None);
        kv.set("a/b c?d", [0u8, 159, 255]).await.unwrap();
        assert_eq!(kv.get("a/b c?d").await.unwrap(), Some(vec![0, 159, 255]));
        assert!(kv.get_string("a/b c?d").await.is_err(), "not text");
        kv.set_for("short", "lived", Duration::from_millis(40)).await.unwrap();
        let left = kv.ttl("short").await.unwrap().unwrap();
        assert!(left <= Duration::from_millis(40), "{left:?}");
        assert_eq!(kv.ttl("nope").await.unwrap(), None);
        assert!(kv.set_if_absent("job", "me", Some(Duration::from_secs(30))).await.unwrap());
        assert!(!kv.set_if_absent("job", "you", None).await.unwrap());
        assert_eq!(kv.incr("visits").await.unwrap(), 1);
        assert_eq!(kv.incr_by("visits", 41, Some(Duration::from_secs(60))).await.unwrap(), 42);
        assert_eq!(kv.ttl("visits").await.unwrap(), None, "the window is for a counter the call creates");
        assert_eq!(kv.incr_by("window", 1, Some(Duration::from_secs(60))).await.unwrap(), 1);
        assert!(kv.ttl("window").await.unwrap().is_some());
        assert!(kv.incr("job").await.is_err(), "not a number");
        assert!(kv.expire("visits", Duration::from_secs(60)).await.unwrap());
        assert!(kv.persist("visits").await.unwrap());
        assert!(!kv.expire("nope", Duration::from_secs(60)).await.unwrap());
        assert!(kv.exists("visits").await.unwrap() && !kv.exists("nope").await.unwrap());
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(kv.get("short").await.unwrap(), None, "expired");
        assert_eq!(kv.keys("vi").await.unwrap(), ["visits"]);
        assert_eq!(kv.command(&["STRLEN", "job"]).await.unwrap(), 2);
        let answers = kv.pipeline(&[vec!["SET", "p", "1"], vec!["INCR", "p"], vec!["NOPE"]]).await.unwrap();
        assert_eq!((answers[0].as_str(), answers[1].as_i64()), (Some("OK"), Some(2)));
        assert!(answers[2]["error"].is_string());
        // JSON values, and a cache in one call.
        kv.set_json("user", &serde_json::json!({ "name": "Ada" }), None).await.unwrap();
        assert_eq!(kv.get_json::<serde_json::Value>("user").await.unwrap().unwrap()["name"], "Ada");
        let mut computed = 0;
        for _ in 0..3 {
            let report: Vec<u32> = kv
                .remember("report", Duration::from_secs(60), || {
                    computed += 1;
                    async { Ok(vec![1, 2, 3]) }
                })
                .await
                .unwrap();
            assert_eq!(report, [1, 2, 3]);
        }
        assert_eq!(computed, 1, "computed once, then read from the store");
        // A read-only token reads; the database client gives the same store.
        let reader = NuageKv::new(&running.url(), &read).unwrap();
        assert_eq!(reader.get_string("visits").await.unwrap().as_deref(), Some("42"));
        assert!(reader.set("visits", "0").await.is_err());
        let db = NuageDb::connect(&running.url(), &token).await.unwrap();
        assert_eq!(db.kv().get_string("visits").await.unwrap().as_deref(), Some("42"));
        for key in ["a/b c?d", "job", "visits", "window", "p", "user", "report"] {
            assert!(kv.delete(key).await.unwrap(), "{key}");
        }
        assert!(!kv.delete("job").await.unwrap());
    }

    // The status says what the store holds, and where.
    let status = json(&http(addr, "GET", "/api/status", write, "").await);
    assert!(status.to_string().contains("\"kv\""), "{status}");
    assert_eq!(status["databases"][0]["kv"]["storage"], storage, "{status}");
    let all = server.status();
    assert!(all["databases"].as_array().unwrap().iter().all(|d| d["kv"]["storage"] == storage), "{all}");

    // Everything deleted.
    assert_eq!(json(&http(addr, "DELETE", "/v1/kv/hits", write, "").await)["deleted"], 1);
    assert_eq!(json(&http(addr, "DELETE", "/v1/kv", write, "").await)["deleted"], 4);
    assert_eq!(json(&http(addr, "GET", "/v1/kv", write, "").await)["count"], 0);

    // Many clients at once: each increment counts once, and each one sees
    // its own value.
    let clients: Vec<_> = (0..20)
        .map(|_| {
            let header = format!("Bearer {token}");
            tokio::spawn(async move {
                let mut seen = Vec::new();
                for _ in 0..10 {
                    let res = http(addr, "POST", "/v1/kv/racing?incr", &[("authorization", &header)], "").await;
                    seen.push(serde_json::from_str::<serde_json::Value>(&res.body).unwrap()["value"].as_i64().unwrap());
                }
                seen
            })
        })
        .collect();
    let mut seen = Vec::new();
    for client in clients {
        seen.extend(client.await.unwrap());
    }
    seen.sort();
    assert_eq!(seen, (1..=200).collect::<Vec<i64>>());
    assert_eq!(http(addr, "GET", "/v1/kv/racing", read_only, "").await.body, "200");
    assert_eq!(json(&http(addr, "DELETE", "/v1/kv", write, "").await)["deleted"], 1);
    port.shutdown().await;
    running.shutdown().await;
}

/// The keys in the database are in its backup: written over HTTP and over
/// the port, they come back on a server whose disk is empty, with their
/// expiry dates; the first application's too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_key_value_store_in_the_database_comes_back_with_the_backup() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (dir, backups, restored) = (temp_dir("kv-backed"), temp_dir("kv-backed-up"), temp_dir("kv-backed-restored"));
    let engine_options = EngineOptions { kv_in_database: true, ..backed_up_to(&backups) };
    let server = Server::new(Engine::open(&dir, engine_options.clone()).unwrap(), options());
    let (_, token) = server.create_app("shop", "").unwrap();
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let port = server.listen_kv("127.0.0.1:0", nuage::KvOptions::default()).await.unwrap();
    let addr = running.local_addr();
    let shop = format!("Bearer {token}");
    let shop: &[(&str, &str)] = &[("authorization", &shop)];
    let first: &[(&str, &str)] = &[("authorization", "Bearer t0ken")];
    assert_eq!(http(addr, "PUT", "/v1/kv/session?ttl=600", shop, "ada").await.status, 200);
    assert_eq!(http(addr, "POST", "/v1/kv/visits?incr=41", shop, "").await.status, 200);
    assert_eq!(http(addr, "PUT", "/v1/kv/of-the-first", first, "1").await.status, 200);
    let secret = "KV-SECRET-4f1c9e";
    assert_eq!(http(addr, "PUT", "/v1/kv/secret", shop, secret).await.status, 200);
    let mut conn = TcpStream::connect(port.local_addr()).await.unwrap();
    let mut wire = Vec::new();
    for command in [
        &["AUTH", token.as_str()][..],
        &["SET", "from-the-port", "yes"],
        &["MULTI"],
        &["INCR", "visits"],
        &["SET", "in-a-transaction", "yes"],
        &["EXEC"],
    ] {
        wire.extend_from_slice(format!("*{}\r\n", command.len()).as_bytes());
        for arg in command {
            wire.extend_from_slice(format!("${}\r\n{arg}\r\n", arg.len()).as_bytes());
        }
    }
    conn.write_all(&wire).await.unwrap();
    let mut answer = String::new();
    while !answer.ends_with("*2\r\n:42\r\n+OK\r\n") {
        let mut buf = [0u8; 256];
        let n = conn.read(&mut buf).await.unwrap();
        assert!(n > 0, "{answer:?}");
        answer.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert_eq!(answer, "+OK\r\n+OK\r\n+OK\r\n+QUEUED\r\n+QUEUED\r\n*2\r\n:42\r\n+OK\r\n");
    drop(conn);
    for app in server.apps() {
        let engine = server.app_engine(&app.name).unwrap();
        engine.checkpoint().unwrap();
        engine.backup_now(true).unwrap();
    }
    // Encrypted like the rows: on the disk and in the backup.
    assert_eq!((files_with(&dir, secret), files_with(&backups, secret)), (0, 0));
    port.shutdown().await;
    running.shutdown().await;
    closed(server).await;

    // A new disk: everything is restored from the backup, the keys with it.
    let server = Server::new(Engine::open(&restored, engine_options).unwrap(), options());
    assert!(server.app_engine("shop").unwrap().backup_status().restored);
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let got = http(addr, "GET", "/v1/kv/session", shop, "").await;
    assert_eq!((got.status, got.body.as_str()), (200, "ada"));
    let ttl: u64 = got.headers["nuage-ttl-ms"].to_str().unwrap().parse().unwrap();
    assert!(ttl > 500_000 && ttl <= 600_000, "the same date: {ttl}");
    for (key, value) in [("visits", "42"), ("from-the-port", "yes"), ("in-a-transaction", "yes"), ("secret", secret)] {
        assert_eq!(http(addr, "GET", &format!("/v1/kv/{key}"), shop, "").await.body, value, "{key}");
    }
    assert_eq!(http(addr, "GET", "/v1/kv/of-the-first", first, "").await.body, "1");
    assert_eq!(http(addr, "GET", "/v1/kv/of-the-first", shop, "").await.status, 404, "each its own");
    let list: serde_json::Value = serde_json::from_str(&http(addr, "GET", "/v1/kv", shop, "").await.body).unwrap();
    assert_eq!((list["count"].as_u64(), list["stats"]["storage"].as_str()), (Some(5), Some("database")));
    running.shutdown().await;
    closed(server).await;
    for d in [dir, backups, restored] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Going back to memory leaves the keys in the database, unread: they are
/// there again when the setting comes back. Nothing is dropped at start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn back_to_memory_leaves_the_keys_where_they_are() {
    let dir = temp_dir("kv-back");
    let start = async |kv_in_database: bool| {
        let engine_options = EngineOptions { sync: false, kv_in_database, ..EngineOptions::default() };
        let engine = (0..400)
            .find_map(|_| match Engine::open(&dir, engine_options.clone()) {
                Ok(e) => Some(e),
                Err(e) if e.to_string().contains("already open") => {
                    std::thread::sleep(Duration::from_millis(10));
                    None
                }
                Err(e) => panic!("{e}"),
            })
            .expect("opens again");
        let server = Server::new(engine, options());
        let running = server.listen("127.0.0.1:0").await.unwrap();
        (server, running)
    };
    let token: &[(&str, &str)] = &[("authorization", "Bearer t0ken")];
    let storage = |r: &Http| serde_json::from_str::<serde_json::Value>(&r.body).unwrap()["stats"]["storage"].clone();

    let (server, running) = start(true).await;
    let addr = running.local_addr();
    assert_eq!(http(addr, "PUT", "/v1/kv/kept", token, "in the database").await.status, 200);
    assert_eq!(storage(&http(addr, "GET", "/v1/kv", token, "").await), "database");
    running.shutdown().await;
    closed(server).await;

    let (server, running) = start(false).await;
    let addr = running.local_addr();
    assert_eq!(http(addr, "GET", "/v1/kv/kept", token, "").await.status, 404, "not read in memory");
    assert_eq!(http(addr, "PUT", "/v1/kv/fleeting", token, "in memory").await.status, 200);
    assert_eq!(storage(&http(addr, "GET", "/v1/kv", token, "").await), "memory");
    running.shutdown().await;
    closed(server).await;

    let (server, running) = start(true).await;
    let addr = running.local_addr();
    assert_eq!(http(addr, "GET", "/v1/kv/kept", token, "").await.body, "in the database");
    assert_eq!(http(addr, "GET", "/v1/kv/fleeting", token, "").await.status, 404);
    running.shutdown().await;
    closed(server).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// The binary says at startup where the key-value stores are when they are in
/// the databases, and nothing without the setting; a value mistyped stops it.
#[test]
fn the_server_says_where_the_key_value_stores_are() {
    let data = temp_dir("bin-kv-storage");
    let (key, data_dir) = ("07".repeat(32), data.display().to_string());
    let binary = |storage: Option<&str>| {
        let mut vars = vec![
            ("NUAGE_ENCRYPTION_KEY", key.as_str()),
            ("NUAGE_DATA_DIR", data_dir.as_str()),
            ("PORT", "0"),
            ("NUAGE_BIND", "127.0.0.1"),
        ];
        vars.extend(storage.map(|s| ("NUAGE_KV_STORAGE", s)));
        nuage_binary(&vars)
    };
    let said = "nuage: key-value stores are kept in each application's database (NUAGE_KV_STORAGE=database): they \
                survive a restart and are in the backups; a write waits for the disk";
    let out = started(binary(Some("database"))).0.join("\n");
    assert!(out.contains(said), "{out}");
    let out = started(binary(None)).0.join("\n");
    assert!(!out.contains("key-value stores are kept"), "{out}");
    let (code, err) = stopped(binary(Some("disk")));
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("nuage: configuration error: ") && err.contains("NUAGE_KV_STORAGE=`disk`: `memory` or `database`"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn applications_share_one_cache_budget() {
    let options = ServerOptions { cache_budget: Some(48 << 20), ..options() };
    let server = Server::new(engine("cache-budget"), options);
    let capacity = |name: &str| server.app_engine(name).unwrap().cache_capacity();
    assert_eq!(capacity("nuage"), 48 << 20, "alone, it has the budget");
    server.create_app("shop", "").unwrap();
    server.create_app("blog", "").unwrap();
    // Three applications: a third each, and never more than the budget in all.
    let total: usize = ["nuage", "shop", "blog"].iter().map(|n| capacity(n)).sum();
    assert_eq!(capacity("shop"), (48 << 20) / 3 / 16 * 16);
    assert!(total <= 48 << 20, "{total}");
    server.delete_app("blog").unwrap();
    assert_eq!(capacity("shop"), 24 << 20, "its part goes back to the others");
    // The status says what the memory is, and what the caches may hold.
    let status = server.status();
    let memory = &status["memory"];
    assert_eq!(memory["cache_budget_bytes"], 48 << 20);
    assert_eq!(memory["cache_per_app_bytes"], 24 << 20);
    assert_eq!(status["storage"]["cache_capacity_bytes"], 48 << 20);
    if cfg!(target_os = "linux") {
        let (total, used, free) = (
            memory["total_bytes"].as_u64().unwrap(),
            memory["used_bytes"].as_u64().unwrap(),
            memory["available_bytes"].as_u64().unwrap(),
        );
        assert!(used > 0 && free < total && used + free <= total + (64 << 20), "{memory}");
    }
}

/// The settings an owner changes while the server runs (`/api/settings`,
/// the memory of one application): in force at once, kept with the data,
/// given back to the environment's value, and left alone when the
/// environment is said to rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_change_while_the_server_runs() {
    let admin = "a".repeat(40);
    let dir = temp_dir("settings");
    let open = || {
        let options = || EngineOptions { sync: false, ..EngineOptions::default() };
        // A server that just stopped lets go of its engine within moments
        // (its upkeep thread, its last connections).
        for _ in 0..200 {
            match Engine::open(&dir, options()) {
                Ok(engine) => return engine,
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
        Engine::open(&dir, options()).unwrap()
    };
    // A server as the binary builds it: its environment says the cache budget.
    let env = HashMap::from([("NUAGE_CACHE_MB".to_owned(), "48".to_owned())]);
    let opts = || ServerOptions {
        admin_token: Some(admin.clone()),
        cache_budget: Some(48 << 20),
        cache_ceiling: Some(48 << 20),
        settings_env: Some(env.clone()),
        ..options()
    };
    let json = |r: &Http| serde_json::from_str::<serde_json::Value>(&r.body).unwrap_or_else(|_| panic!("{}", r.body));
    let setting = |list: &serde_json::Value, key: &str| {
        list["settings"].as_array().unwrap().iter().find(|s| s["key"] == key).cloned().unwrap()
    };
    let bearer = format!("Bearer {admin}");
    let auth: &[(&str, &str)] = &[("authorization", &bearer), ("content-type", "application/json")];
    const MIB: usize = 1 << 20;
    {
        let server = Server::new(open(), opts());
        let running = server.listen("127.0.0.1:0").await.unwrap();
        let addr = running.local_addr();
        server.create_app("shop", "").unwrap();
        server.create_app("blog", "").unwrap();
        let capacity = |name: &str| server.app_engine(name).unwrap().cache_capacity();
        let total = || ["nuage", "shop", "blog"].iter().map(|n| capacity(n)).sum::<usize>();
        let budget = || server.status()["memory"]["cache_budget_bytes"].as_u64().unwrap() as usize;

        // An application's token does not open the settings; the management token does.
        let refused = http(addr, "GET", "/api/settings", &[("authorization", "Bearer t0ken")], "").await;
        assert_eq!(refused.status, 401, "{}", refused.body);
        let list = json(&http(addr, "GET", "/api/settings", auth, "").await);
        let cache = setting(&list, "memory.cache_mb");
        assert_eq!(
            (&cache["value"], &cache["source"], &cache["variable"]),
            (&"48".into(), &"environment".into(), &"NUAGE_CACHE_MB".into())
        );
        assert_eq!(setting(&list, "status.public")["source"], "default");
        assert_eq!(list["read_only"], false);

        // Saved: in force at once, without a restart.
        assert_eq!(http(addr, "GET", "/api/status", &[], "").await.status, 401, "the status is not public yet");
        let saved =
            http(addr, "POST", "/api/settings", auth, r#"{"memory.cache_mb": 32, "status.public": true}"#).await;
        assert_eq!(saved.status, 200, "{}", saved.body);
        let cache = setting(&json(&saved), "memory.cache_mb");
        assert_eq!(
            (&cache["value"], &cache["source"], &cache["environment"]),
            (&"32".into(), &"saved".into(), &"48".into())
        );
        assert_eq!(budget(), 32 * MIB);
        assert!(total() <= 32 * MIB && total() > 30 * MIB, "{}", total());
        assert_eq!(http(addr, "GET", "/api/status", &[], "").await.status, 200, "public at once");

        // One value that does not fit: nothing is saved.
        for (body, said) in [
            (r#"{"memory.cache_mb": 40, "memory.kv_mb": 0}"#, "memory.kv_mb"),
            (r#"{"memory.cache_mb": 40, "nothing": 1}"#, "there is no setting `nothing`"),
            (r#"{"memory.cache_mb": "many"}"#, "not an amount of memory"),
            (r#"{"memory.total_mb": 16000000}"#, "memory.total_mb"),
            (r#"[1]"#, "JSON object"),
        ] {
            let r = http(addr, "POST", "/api/settings", auth, body).await;
            assert_eq!(r.status, 400, "{body}: {}", r.body);
            assert!(r.body.contains(said), "{body}: {}", r.body);
            assert_eq!(budget(), 32 * MIB, "{body}");
        }

        // Memory by database: 12 MiB set apart for the shop, the others share the rest.
        let apart = http(addr, "POST", "/api/apps/shop/memory", auth, r#"{"cache_mb": 12, "kv_mb": 2}"#).await;
        assert_eq!(apart.status, 200, "{}", apart.body);
        assert_eq!(json(&apart)["memory"], serde_json::json!({ "cache_mb": 12, "kv_mb": 2 }));
        assert_eq!(capacity("shop"), 12 * MIB);
        assert_eq!(capacity("nuage") + capacity("blog"), 20 * MIB, "the rest of the 32");
        assert_eq!(budget(), 32 * MIB);
        // What the body does not name stays as it is.
        let kv = http(addr, "POST", "/api/apps/shop/memory", auth, r#"{"kv_mb": "auto"}"#).await;
        assert_eq!(json(&kv)["memory"], serde_json::json!({ "cache_mb": 12, "kv_mb": "auto" }));
        // More than is left once the others have their floor (32 - 16): refused, with the figures.
        let much = http(addr, "POST", "/api/apps/blog/memory", auth, r#"{"cache_mb": 8}"#).await;
        assert_eq!(much.status, 400, "{}", much.body);
        assert!(much.body.contains("4 MiB at most"), "{}", much.body);
        // The budget cannot be lowered under what is set apart.
        let low = http(addr, "POST", "/api/settings", auth, r#"{"memory.cache_mb": 24}"#).await;
        assert_eq!(low.status, 400, "{}", low.body);
        assert!(low.body.contains("28 MiB at least"), "{}", low.body);
        assert_eq!(http(addr, "POST", "/api/apps/nothing/memory", auth, "{}").await.status, 404);
        running.shutdown().await;
    }

    // Started again: what was saved is still in force (it is kept with the data).
    {
        let server = Server::new(open(), opts());
        let running = server.listen("127.0.0.1:0").await.unwrap();
        let addr = running.local_addr();
        let capacity = |name: &str| server.app_engine(name).unwrap().cache_capacity();
        let budget = || server.status()["memory"]["cache_budget_bytes"].as_u64().unwrap() as usize;
        assert_eq!((budget(), capacity("shop")), (32 * MIB, 12 * MIB));
        assert_eq!(http(addr, "GET", "/api/status", &[], "").await.status, 200);
        let apps = json(&http(addr, "GET", "/api/apps/shop", auth, "").await);
        assert_eq!(apps["memory"]["cache_mb"], 12);
        // Given back: the environment's value is in force again, at once.
        let back = http(addr, "DELETE", "/api/settings/memory.cache_mb", auth, "").await;
        assert_eq!(back.status, 200, "{}", back.body);
        assert_eq!(setting(&json(&back), "memory.cache_mb")["source"], "environment");
        assert_eq!(budget(), 48 * MIB);
        assert_eq!(capacity("shop"), 12 * MIB, "what is set apart stays");
        assert_eq!(capacity("nuage") + capacity("blog"), 36 * MIB);
        // An application back on the shared budget.
        let auto = http(addr, "POST", "/api/apps/shop/memory", auth, r#"{"cache_mb": null}"#).await;
        assert_eq!(json(&auto)["memory"]["cache_mb"], "auto");
        assert_eq!(capacity("shop"), 16 * MIB, "a third of the 48");
        let again = http(addr, "POST", "/api/apps/shop/memory", auth, r#"{"cache_mb": "12 MiB"}"#).await;
        assert_eq!(json(&again)["memory"]["cache_mb"], 12);
        running.shutdown().await;
    }

    // `NUAGE_SETTINGS=environment`: what was saved is ignored, and nothing can be saved.
    {
        let server = Server::new(open(), ServerOptions { settings_read_only: true, ..opts() });
        let running = server.listen("127.0.0.1:0").await.unwrap();
        let addr = running.local_addr();
        assert_eq!(http(addr, "GET", "/api/status", &[], "").await.status, 401, "the saved `status.public` is ignored");
        let list = json(&http(addr, "GET", "/api/settings", auth, "").await);
        assert_eq!((&list["read_only"], &setting(&list, "status.public")["source"]), (&true.into(), &"default".into()));
        let r = http(addr, "POST", "/api/settings", auth, r#"{"status.public": true}"#).await;
        assert_eq!(r.status, 403, "{}", r.body);
        let r = http(addr, "POST", "/api/apps/shop/memory", auth, r#"{"cache_mb": 12}"#).await;
        assert_eq!(r.status, 403, "{}", r.body);
        // The amount of the shop is not in force either; it stays in its record.
        assert_eq!(server.app_engine("shop").unwrap().cache_capacity(), 16 * MIB);
        server.new_app_token("shop").unwrap();
        // What was saved is shown, and can be removed from there: the settings...
        assert_eq!(list["ignored"], serde_json::json!({ "status.public": "true" }));
        let removed = http(addr, "DELETE", "/api/settings/status.public", auth, "").await;
        assert_eq!(removed.status, 200, "{}", removed.body);
        assert_eq!(json(&removed)["ignored"], serde_json::json!({}));
        // ...and the amounts of the applications.
        assert_eq!(list["ignored_applications"], serde_json::json!({ "shop": { "cache_mb": 12, "kv_mb": "auto" } }));
        let r = http(addr, "POST", "/api/apps/shop/memory", auth, r#"{"cache_mb": "auto", "kv_mb": "auto"}"#).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let list = json(&http(addr, "GET", "/api/settings", auth, "").await);
        assert_eq!(list["ignored_applications"], serde_json::json!({}));
        running.shutdown().await;
    }

    // The environment no longer rules alone: what was removed stays removed.
    {
        let server = Server::new(open(), opts());
        let running = server.listen("127.0.0.1:0").await.unwrap();
        let addr = running.local_addr();
        assert_eq!(server.app_engine("shop").unwrap().cache_capacity(), 16 * MIB, "it shares again");
        assert_eq!(http(addr, "GET", "/api/status", &[], "").await.status, 401);
        // A body that is no object changes nothing.
        let r = http(addr, "POST", "/api/apps/shop/memory", auth, "[1]").await;
        assert_eq!(r.status, 400, "{}", r.body);
        running.shutdown().await;
    }
}

/// The stop of the binary (SIGTERM) while its second backup destination
/// hangs (a network folder that never answers: here, a file that cannot be
/// read until something writes to it). The first gets every commit, the
/// stop gives the second 20 seconds and says so, and the process ends: a
/// new disk restored from the first alone has every row. A Back up now
/// clicked meanwhile says, within seconds, that a round to the second is
/// still running, and holds neither the stop nor the end of the process.
#[cfg(unix)]
#[test]
fn the_stop_ends_while_the_second_destination_hangs() {
    let (data, again, one, two) =
        (temp_dir("bin-hang-data"), temp_dir("bin-hang-again"), temp_dir("bin-hang-one"), temp_dir("bin-hang-two"));
    for folder in [&one, &two] {
        std::fs::create_dir_all(folder).unwrap();
    }
    // Reading it waits for a writer that never comes.
    let fifo = two.join("encryption.json");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let key = "07".repeat(32);
    let (one_dir, two_dir) = (one.display().to_string(), two.display().to_string());
    let binary = |data: &std::path::Path, extra: &[(&str, &str)]| {
        let data = data.display().to_string();
        let mut vars = vec![
            ("NUAGE_ENCRYPTION_KEY", key.as_str()),
            ("NUAGE_DATA_DIR", data.as_str()),
            ("NUAGE_TOKEN", "t0ken"),
            ("PORT", "0"),
            ("NUAGE_BIND", "127.0.0.1"),
        ];
        vars.extend_from_slice(extra);
        nuage_binary(&vars)
    };
    let (server, _) = running(binary(
        &data,
        &[
            ("NUAGE_BACKUP_DIR", one_dir.as_str()),
            ("NUAGE_BACKUP2_DIR", two_dir.as_str()),
            ("NUAGE_ADMIN_PASSWORD", "correct horse"),
        ],
    ));
    // The first round: the first gets its snapshot, the second hangs.
    for _ in 0..500 {
        if one.join("manifest.json").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(one.join("manifest.json").exists(), "no snapshot in the first");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let sql = |statement: &str| {
        let body = serde_json::json!({ "sql": statement, "params": [] }).to_string();
        let res = runtime.block_on(http(server.addr, "POST", "/v1/sql", &[("authorization", "Bearer t0ken")], &body));
        assert_eq!(res.status, 200, "{}", res.body);
    };
    sql("CREATE TABLE notes (id BIGINT PRIMARY KEY AUTOINCREMENT, body TEXT)");
    for n in 0..20 {
        sql(&format!("INSERT INTO notes (body) VALUES ('note {n}')"));
    }
    // Back up now, from the console, while the round to the second hangs.
    let addr = server.addr;
    let clicked = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let mut c = Console { addr, cookies: HashMap::new() };
            let login = c.request("GET", "/admin/login", &[]).await;
            c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
            let token = csrf(&c.request("GET", "/admin/apps/nuage/storage", &[]).await.body);
            c.request("POST", "/admin/apps/nuage/storage/backup", &[("csrf", &token)]).await.body
        })
    });
    std::thread::sleep(Duration::from_secs(2));
    let started = std::time::Instant::now();
    let (code, rest, err) = server.stop();
    let took = started.elapsed();
    assert_eq!(code, Some(0), "{rest:?}\n{err}");
    assert!(took < Duration::from_secs(28), "{took:?}");
    let rest = rest.join("\n");
    assert!(rest.contains("the second backup destination did not get everything within 20 seconds"), "{rest}");
    let page = clicked.join().unwrap();
    assert!(page.contains("a backup round to it has been running for"), "{page}");
    let (server, out) = running(binary(&again, &[("NUAGE_BACKUP_DIR", one_dir.as_str())]));
    assert!(out.join("\n").contains("restored from the backup"), "{out:?}");
    let body = serde_json::json!({ "sql": "SELECT COUNT(*) AS n FROM notes", "params": [] }).to_string();
    let res = runtime.block_on(http(server.addr, "POST", "/v1/sql", &[("authorization", "Bearer t0ken")], &body));
    assert!(res.status == 200 && res.body.contains("20"), "{}", res.body);
    let _ = server.stop();
    for d in [data, again, one, two] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store whose deletions fail: a destination that refuses them (a quota,
/// credentials that may read and write but not delete).
struct NoDeletes(nuage::DirectoryStore);

impl nuage::BackupStore for NoDeletes {
    fn describe(&self) -> String {
        self.0.describe()
    }
    fn put(&self, name: &str, data: &[u8]) -> memoire_orm::Result<()> {
        self.0.put(name, data)
    }
    fn put_file(&self, name: &str, path: &std::path::Path) -> memoire_orm::Result<()> {
        self.0.put_file(name, path)
    }
    fn get(&self, name: &str) -> memoire_orm::Result<Option<Vec<u8>>> {
        self.0.get(name)
    }
    fn list(&self, prefix: &str) -> memoire_orm::Result<Vec<String>> {
        self.0.list(prefix)
    }
    fn delete(&self, name: &str) -> memoire_orm::Result<()> {
        let e = std::io::Error::other(format!("{} refuses to delete {name}", self.describe()));
        Err(memoire_orm::Error::Database(Box::new(e)))
    }
}

/// Deleting an application while one destination cannot be emptied: the
/// console and the event log say which one still holds its backup, and no
/// application of that name can be created until it is gone there, instead
/// of starting with the deleted one's rows. Once it is gone, a new one
/// starts empty.
#[tokio::test]
async fn an_application_whose_backup_stays_is_not_created_again() {
    use common::{User, user};
    let (dir, one, two) = (temp_dir("kept-data"), temp_dir("kept-one"), temp_dir("kept-two"));
    let store: Arc<dyn nuage::BackupStore> = Arc::new(nuage::MirrorStore::new(
        Arc::new(nuage::DirectoryStore::new(&one)),
        Arc::new(NoDeletes(nuage::DirectoryStore::new(&two))),
    ));
    let settings = EngineOptions { backup: Some(nuage::BackupOptions::new(store)), ..backed_up_to(&one) };
    let server = Server::new(Engine::open(&dir, settings).unwrap(), options());
    server.create_app("shop", "").unwrap();
    let shop = nuage::Embedded::from_engine(server.app_engine("shop").unwrap());
    shop.create_table::<User>().await.unwrap();
    user("kept@shop.dev", "Kept", None, 1.0).insert(&shop).await.unwrap();
    drop(shop);
    server.app_engine("shop").unwrap().backup_now(true).unwrap();
    for place in [&one, &two] {
        assert!(place.join("apps/shop/manifest.json").exists(), "{}", place.display());
    }
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let mut c = Console { addr: running.local_addr(), cookies: HashMap::new() };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let token = csrf(&c.request("GET", "/admin/apps/shop/settings", &[]).await.body);
    let res = c.request("POST", "/admin/apps/shop/delete", &[("csrf", &token), ("confirm", "shop")]).await;
    let kept = format!("{}/apps/shop", two.display());
    assert!(res.body.contains("Application shop deleted, with its data, but its backup is still in"), "{}", res.body);
    assert!(res.body.contains(&kept), "{}", res.body);
    let said = format!("application `shop` deleted, with its data, but its backup is still in {kept} (");
    assert!(server.engine().events().0.iter().any(|e| e.level == "error" && e.message.starts_with(&said)));
    assert!(!one.join("apps/shop/manifest.json").exists(), "the first is emptied");
    // Not again under that name while the backup is there.
    let e = server.create_app("shop", "").unwrap_err().to_string();
    assert!(
        e.contains(&format!("{kept} still holds the backup of an application named `shop`, deleted earlier")),
        "{e}"
    );
    assert!(server.app_engine("shop").is_none() && !dir.join("apps/shop").exists());
    // Gone there: a new application, empty.
    std::fs::remove_dir_all(two.join("apps/shop")).unwrap();
    server.create_app("shop", "").unwrap();
    let tables = nuage::Embedded::from_engine(server.app_engine("shop").unwrap()).tables().unwrap();
    assert!(tables.is_empty(), "{tables:?}");
    running.shutdown().await;
    closed(server).await;
    for d in [dir, one, two] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A backup folder that holds every call while `hang` is set (a network
/// folder that stops answering), and takes `slow_snapshots` milliseconds to
/// upload each snapshot (a slow line).
struct Gate {
    folder: nuage::DirectoryStore,
    hang: std::sync::atomic::AtomicBool,
    held: std::sync::atomic::AtomicUsize,
    slow_snapshots: std::sync::atomic::AtomicU64,
    snapshots_begun: std::sync::atomic::AtomicUsize,
}

impl Gate {
    fn new(root: &std::path::Path) -> Arc<Gate> {
        Arc::new(Gate {
            folder: nuage::DirectoryStore::new(root),
            hang: Default::default(),
            held: Default::default(),
            slow_snapshots: Default::default(),
            snapshots_begun: Default::default(),
        })
    }

    fn set_hang(&self, hang: bool) {
        self.hang.store(hang, std::sync::atomic::Ordering::SeqCst);
    }

    fn answer(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.hang.load(SeqCst) {
            self.held.fetch_add(1, SeqCst);
            while self.hang.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.held.fetch_sub(1, SeqCst);
        }
    }

    /// Waits until a call is held.
    fn wait_held(&self) {
        for _ in 0..2000 {
            if self.held.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no call reached {}", nuage::BackupStore::describe(&self.folder));
    }

    /// Waits until a snapshot upload begins after `before` began.
    fn wait_snapshot(&self, before: usize) {
        for _ in 0..2000 {
            if self.snapshots_begun.load(std::sync::atomic::Ordering::SeqCst) > before {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no snapshot reached {}", nuage::BackupStore::describe(&self.folder));
    }
}

impl nuage::BackupStore for Gate {
    fn describe(&self) -> String {
        self.folder.describe()
    }
    fn put(&self, name: &str, data: &[u8]) -> memoire_orm::Result<()> {
        self.answer();
        self.folder.put(name, data)
    }
    fn put_file(&self, name: &str, path: &std::path::Path) -> memoire_orm::Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        self.answer();
        if name.contains("snapshots/") {
            // Read at once, as an upload does, then on the line for a while.
            let data = std::fs::read(path).unwrap();
            self.snapshots_begun.fetch_add(1, SeqCst);
            std::thread::sleep(Duration::from_millis(self.slow_snapshots.load(SeqCst)));
            return self.folder.put(name, &data);
        }
        self.folder.put_file(name, path)
    }
    fn get(&self, name: &str) -> memoire_orm::Result<Option<Vec<u8>>> {
        self.answer();
        self.folder.get(name)
    }
    fn list(&self, prefix: &str) -> memoire_orm::Result<Vec<String>> {
        self.answer();
        self.folder.list(prefix)
    }
    fn delete(&self, name: &str) -> memoire_orm::Result<()> {
        self.answer();
        self.folder.delete(name)
    }
}

/// The files under `dir`, by their path from there (none when it is missing).
fn files_under(dir: &std::path::Path) -> Vec<String> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// A server backed up to the folder `one` and to `two`, with its data in
/// `dir`.
fn server_backed_up_to(dir: &std::path::Path, one: &std::path::Path, two: Arc<Gate>) -> Server {
    let store: Arc<dyn nuage::BackupStore> =
        Arc::new(nuage::MirrorStore::new(Arc::new(nuage::DirectoryStore::new(one)), two));
    let settings = EngineOptions { backup: Some(nuage::BackupOptions::new(store)), ..backed_up_to(one) };
    Server::new(Engine::open(dir, settings).unwrap(), options())
}

/// Deleting an application while a backup round sends a snapshot of it: the
/// deletion waits for that round, then empties each destination, so that
/// nothing of the deleted application is written there afterwards. A new
/// application of the same name then starts empty, and its backup is its
/// own: the second destination alone restores it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_an_application_waits_for_its_backup_round() {
    use std::sync::atomic::Ordering::SeqCst;
    let (dir, one, two) = (temp_dir("delete-round-data"), temp_dir("delete-round-one"), temp_dir("delete-round-two"));
    let gate = Gate::new(&two);
    let server = server_backed_up_to(&dir, &one, gate.clone());
    server.create_app("shop", "").unwrap();
    let shop = server.app_engine("shop").unwrap();
    let db = nuage::Embedded::from_engine(shop.clone());
    db.sql("CREATE TABLE notes (id BIGINT PRIMARY KEY, body TEXT)", &[]).unwrap();
    db.sql("INSERT INTO notes (id, body) VALUES (1, 'the old shop')", &[]).unwrap();
    drop(db);
    shop.backup_now(true).unwrap();
    // The server's own database has sent its first snapshots too.
    for _ in 0..500 {
        if server.engine().backup_status().last_at.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(server.engine().backup_status().last_at.is_some());
    // A snapshot on its way to the second when it is deleted.
    gate.slow_snapshots.store(3000, SeqCst);
    let before = gate.snapshots_begun.load(SeqCst);
    let sending = shop.clone();
    let round = std::thread::spawn(move || sending.backup_to(1, true));
    gate.wait_snapshot(before);
    drop(shop);
    let started = std::time::Instant::now();
    assert!(server.delete_app("shop").unwrap());
    assert!(started.elapsed() > Duration::from_secs(2), "it waited for the round: {:?}", started.elapsed());
    assert!(round.is_finished(), "the round ended before the second was emptied");
    let _ = round.join();
    let said = "application `shop` deleted, with its data and backups";
    assert!(server.engine().events().0.iter().any(|e| e.message == said), "{:?}", server.engine().events().0);
    std::thread::sleep(Duration::from_millis(500));
    for place in [&one, &two] {
        assert_eq!(files_under(&place.join("apps/shop")), Vec::<String>::new(), "{}", place.display());
    }
    // A new one of that name, with a backup of its own.
    gate.slow_snapshots.store(0, SeqCst);
    server.create_app("shop", "").unwrap();
    let shop = server.app_engine("shop").unwrap();
    let db = nuage::Embedded::from_engine(shop.clone());
    assert!(db.tables().unwrap().is_empty());
    db.sql("CREATE TABLE fresh (id BIGINT PRIMARY KEY, body TEXT)", &[]).unwrap();
    db.sql("INSERT INTO fresh (id, body) VALUES (1, 'the new shop')", &[]).unwrap();
    drop(db);
    shop.backup_now(true).unwrap();
    drop(shop);
    let fresh = temp_dir("delete-round-fresh");
    let from_two: Arc<dyn nuage::BackupStore> =
        Arc::new(nuage::PrefixedStore::new(Arc::new(nuage::DirectoryStore::new(&two)), "apps/shop/"));
    let restored =
        Engine::open(&fresh, EngineOptions { backup: Some(nuage::BackupOptions::new(from_two)), ..backed_up_to(&one) })
            .unwrap();
    let tables: Vec<String> =
        nuage::Embedded::from_engine(restored.clone()).tables().unwrap().into_iter().map(|t| t.name).collect();
    assert_eq!(tables, ["fresh"]);
    let gone = Arc::downgrade(&restored);
    drop(restored);
    tokio::task::spawn_blocking(move || all_closed(&[gone])).await.unwrap();
    closed(server).await;
    for d in [dir, one, two, fresh] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A second destination that stops answering (a network folder that hangs)
/// holds no other change to the applications: creating one says, within
/// seconds, that the destination could not be checked; deleting one says
/// which destination still holds its backup, whose emptying goes on; and
/// meanwhile a token, a website or a description is changed at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_destination_that_hangs_holds_no_other_change() {
    let (dir, one, two) = (temp_dir("hang-apps-data"), temp_dir("hang-apps-one"), temp_dir("hang-apps-two"));
    let gate = Gate::new(&two);
    let server = server_backed_up_to(&dir, &one, gate.clone());
    server.create_app("blog", "").unwrap();
    server.app_engine("blog").unwrap().backup_now(true).unwrap();
    gate.set_hang(true);
    let at_once = |what: &str, change: &dyn Fn()| {
        let started = std::time::Instant::now();
        change();
        assert!(started.elapsed() < Duration::from_secs(2), "{what}: {:?}", started.elapsed());
    };
    std::thread::scope(|s| {
        let started = std::time::Instant::now();
        let creating = s.spawn(|| server.create_app("shop", ""));
        gate.wait_held();
        at_once("a token", &|| drop(server.new_app_token("blog").unwrap()));
        at_once("a website", &|| drop(server.set_app_origins("blog", &["https://blog.example"]).unwrap()));
        let e = creating.join().unwrap().unwrap_err().to_string();
        let said = format!("cannot check that {}/apps/shop holds no backup", two.display());
        assert!(e.contains(&said) && e.contains("did not answer within 10 seconds"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        assert!(server.app_engine("shop").is_none() && !dir.join("apps/shop").exists());

        let started = std::time::Instant::now();
        let deleting = s.spawn(|| server.delete_app("blog"));
        std::thread::sleep(Duration::from_millis(300));
        at_once("a token", &|| drop(server.new_app_token(&server.engine().options().name.clone()).unwrap()));
        assert!(deleting.join().unwrap().unwrap());
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        let said =
            format!("application `blog` deleted; its backup is still in {}/apps/blog (not emptied", two.display());
        assert!(
            server.engine().events().0.iter().any(|e| e.message.starts_with(&said)),
            "{:?}",
            server.engine().events().0
        );
        assert!(files_under(&one.join("apps/blog")).is_empty(), "the first is emptied");
        let e = server.create_app("blog", "").unwrap_err().to_string();
        assert!(e.contains("the application named `blog` is being deleted"), "{e}");
    });
    // It answers again: the deletion ends, and the name is free.
    gate.set_hang(false);
    let deleted = "application `blog` deleted, with its data and backups";
    for _ in 0..500 {
        if server.engine().events().0.iter().any(|e| e.message == deleted) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(files_under(&two.join("apps/blog")).is_empty() && !dir.join("apps/blog").exists());
    server.create_app("blog", "").unwrap();
    closed(server).await;
    for d in [dir, one, two] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The binary's stop while its first backup destination hangs (a folder
/// whose `encryption.json` is a FIFO): the upkeep kept sending to the
/// second, the stop sends the last commits to the second at the same time
/// as it waits for the first, and says so. A new disk restored from the
/// second alone has every row.
#[cfg(unix)]
#[test]
fn the_stop_sends_to_the_second_while_the_first_hangs() {
    let (data, again, one, two) = (
        temp_dir("bin-first-hang-data"),
        temp_dir("bin-first-hang-again"),
        temp_dir("bin-first-hang-one"),
        temp_dir("bin-first-hang-two"),
    );
    for folder in [&one, &two] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let fifo = one.join("encryption.json");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let key = "07".repeat(32);
    let (one_dir, two_dir) = (one.display().to_string(), two.display().to_string());
    let binary = |data: &std::path::Path, extra: &[(&str, &str)]| {
        let data = data.display().to_string();
        let mut vars = vec![
            ("NUAGE_ENCRYPTION_KEY", key.as_str()),
            ("NUAGE_DATA_DIR", data.as_str()),
            ("NUAGE_TOKEN", "t0ken"),
            ("PORT", "0"),
            ("NUAGE_BIND", "127.0.0.1"),
        ];
        vars.extend_from_slice(extra);
        nuage_binary(&vars)
    };
    let (mut server, _) =
        running(binary(&data, &[("NUAGE_BACKUP_DIR", one_dir.as_str()), ("NUAGE_BACKUP2_DIR", two_dir.as_str())]));
    // The first round: the second gets its snapshot, the first hangs.
    for _ in 0..500 {
        if two.join("manifest.json").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(two.join("manifest.json").exists(), "no snapshot in the second");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let sql = |addr: SocketAddr, statement: &str| {
        let body = serde_json::json!({ "sql": statement, "params": [] }).to_string();
        runtime.block_on(http(addr, "POST", "/v1/sql", &[("authorization", "Bearer t0ken")], &body))
    };
    assert_eq!(sql(server.addr, "CREATE TABLE notes (id BIGINT PRIMARY KEY AUTOINCREMENT, body TEXT)").status, 200);
    for n in 0..20 {
        assert_eq!(sql(server.addr, &format!("INSERT INTO notes (body) VALUES ('note {n}')")).status, 200);
    }
    // SAFETY: the pid is our child's, still running.
    assert_eq!(unsafe { libc::kill(server.child.id() as libc::pid_t, libc::SIGTERM) }, 0);
    let waiting = "the first backup destination has not got everything after 20 seconds, and the second has \
                   everything: the stop waits for it";
    let mut seen = Vec::new();
    while let Ok(line) = server.lines.recv_timeout(Duration::from_secs(40)) {
        seen.push(line.clone());
        if line.contains(waiting) {
            break;
        }
    }
    assert!(seen.iter().any(|l| l.contains(waiting)), "{seen:#?}");
    let _ = server.child.kill();
    let _ = server.child.wait();
    let (server, out) = running(binary(&again, &[("NUAGE_BACKUP_DIR", two_dir.as_str())]));
    assert!(out.join("\n").contains("restored from the backup"), "{out:?}");
    let res = sql(server.addr, "SELECT COUNT(*) AS n FROM notes");
    assert!(res.status == 200 && res.body.contains("20"), "{}", res.body);
    let _ = server.stop();
    for d in [data, again, one, two] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `GET /v1/tables` : les tables du jeton, comme un outil de base de données
/// les montre (colonnes typées, clé, index), sur la branche demandée.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tables_described() {
    let server = Server::new(engine("tables"), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let (_, write) = server.create_app("shop", "").unwrap();
    let read = server.new_app_read_token("shop").unwrap();
    let (w, r) = (format!("Bearer {write}"), format!("Bearer {read}"));
    let json = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap();
    let sql = |q: &str| serde_json::json!({ "sql": q }).to_string();
    for q in [
        "CREATE TABLE items (id BIGSERIAL PRIMARY KEY, sku TEXT NOT NULL UNIQUE, price DOUBLE PRECISION DEFAULT 0, note TEXT)",
        "CREATE INDEX items_price ON items (price)",
        "INSERT INTO items (sku, price) VALUES ('a', 1.5), ('b', 2)",
    ] {
        let res = http(addr, "POST", "/v1/sql", &[("authorization", &w)], &sql(q)).await;
        assert_eq!(res.status, 200, "{q}: {}", res.body);
    }
    // Un jeton en lecture seule décrit aussi les tables.
    let res = http(addr, "GET", "/v1/tables", &[("authorization", &r)], "").await;
    assert_eq!(res.status, 200, "{}", res.body);
    let body = json(&res.body);
    assert_eq!(body["branch"], "main");
    let items = &body["tables"][0];
    assert_eq!((items["name"].as_str(), items["rows"].as_i64()), (Some("items"), Some(2)));
    assert_eq!(items["primaryKey"], "id");
    let col = |n: &str| items["columns"].as_array().unwrap().iter().find(|c| c["name"] == n).unwrap().clone();
    assert_eq!(col("id")["type"], "bigint");
    assert_eq!((col("id")["primaryKey"].as_bool(), col("id")["autoIncrement"].as_bool()), (Some(true), Some(true)));
    assert_eq!((col("sku")["type"].as_str(), col("sku")["nullable"].as_bool()), (Some("text"), Some(false)));
    assert_eq!(col("sku")["unique"], true);
    assert_eq!(col("price")["type"], "double");
    let names: Vec<_> = items["columns"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["id", "sku", "price", "note"], "l'ordre des colonnes");
    let indexes = items["indexes"].as_array().unwrap();
    assert!(
        indexes.iter().any(|i| i["name"] == "items_price" && i["columns"] == serde_json::json!(["price"])),
        "{indexes:?}"
    );
    assert!(indexes.iter().any(|i| i["unique"] == true && i["columns"] == serde_json::json!(["sku"])), "{indexes:?}");
    // Sur une branche : ses propres tables.
    let res = http(addr, "POST", "/v1/branches", &[("authorization", &w)], r#"{"name":"essai"}"#).await;
    assert_eq!(res.status, 201, "{}", res.body);
    let res = http(
        addr,
        "POST",
        "/v1/sql",
        &[("authorization", &w), ("nuage-branch", "essai")],
        &sql("CREATE TABLE brouillon (id INT PRIMARY KEY)"),
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    let res = http(addr, "GET", "/v1/tables", &[("authorization", &w), ("nuage-branch", "essai")], "").await;
    let body = json(&res.body);
    assert_eq!(body["branch"], "essai");
    assert_eq!(body["tables"].as_array().unwrap().len(), 2);
    let res = http(addr, "GET", "/v1/tables", &[("authorization", &w)], "").await;
    assert_eq!(json(&res.body)["tables"].as_array().unwrap().len(), 1, "la branche principale n'a pas bougé");
    // Sans jeton : refusé.
    assert_eq!(http(addr, "GET", "/v1/tables", &[], "").await.status, 401);
}

/// `/api/browse`: what the dashboard shows of an application's data.
#[tokio::test]
async fn browse_for_the_dashboard() {
    let admin = "browse-admin-token-0123456789abcdef0123456789".to_owned();
    let server = Server::new(engine("browse"), ServerOptions { admin_token: Some(admin.clone()), ..options() });
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let (_, shop) = server.create_app("shop", "").unwrap();
    let (_, blog) = server.create_app("blog", "").unwrap();
    let (a, s, b) = (format!("Bearer {admin}"), format!("Bearer {shop}"), format!("Bearer {blog}"));
    let json = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap();
    let sql = |q: &str| serde_json::json!({ "sql": q }).to_string();
    let values: Vec<String> = (1..=120).map(|i| format!("('sku-{i}', {i}.5)")).collect();
    for q in [
        "CREATE TABLE items (id BIGSERIAL PRIMARY KEY, sku TEXT NOT NULL, price DOUBLE PRECISION, note TEXT)"
            .to_owned(),
        format!("INSERT INTO items (sku, price) VALUES {}", values.join(", ")),
    ] {
        let res = http(addr, "POST", "/v1/sql", &[("authorization", &s)], &sql(&q)).await;
        assert_eq!(res.status, 200, "{q}: {}", res.body);
    }
    // The management token: the tables of any application.
    let res = http(addr, "GET", "/api/browse/shop", &[("authorization", &a)], "").await;
    assert_eq!(res.status, 200, "{}", res.body);
    let body = json(&res.body);
    assert_eq!(body["application"], "shop");
    assert_eq!((body["tables"][0]["name"].as_str(), body["tables"][0]["rows"].as_i64()), (Some("items"), Some(120)));
    // A page of rows, in the order of the key, as arrays.
    let res = http(addr, "GET", "/api/browse/shop/items?page=1", &[("authorization", &a)], "").await;
    assert_eq!(res.status, 200, "{}", res.body);
    let body = json(&res.body);
    assert_eq!(body["columns"], serde_json::json!(["id", "sku", "price", "note"]));
    assert_eq!(
        (body["page"].as_u64(), body["pageSize"].as_u64(), body["total"].as_u64()),
        (Some(1), Some(50), Some(120))
    );
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 50);
    assert_eq!(rows[0], serde_json::json!([51, "sku-51", 51.5, null]));
    // The last page, a size asked for, and a size over the most.
    let res = http(addr, "GET", "/api/browse/shop/items?page=2", &[("authorization", &a)], "").await;
    assert_eq!(json(&res.body)["rows"].as_array().unwrap().len(), 20);
    let res = http(addr, "GET", "/api/browse/shop/items?size=7", &[("authorization", &a)], "").await;
    assert_eq!(json(&res.body)["rows"].as_array().unwrap().len(), 7);
    let res = http(addr, "GET", "/api/browse/shop/items?size=100000", &[("authorization", &a)], "").await;
    assert_eq!(json(&res.body)["pageSize"], 200);
    // An application's token: its own data, not another's.
    let res = http(addr, "GET", "/api/browse/shop/items", &[("authorization", &s)], "").await;
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(http(addr, "GET", "/api/browse/shop", &[("authorization", &b)], "").await.status, 403);
    let res = http(addr, "GET", "/api/browse/blog", &[("authorization", &b)], "").await;
    assert_eq!((res.status, json(&res.body)["tables"].as_array().unwrap().len()), (200, 0));
    // Nothing without credentials, nothing written, nothing that does not exist.
    assert_eq!(http(addr, "GET", "/api/browse/shop", &[], "").await.status, 401);
    assert_eq!(http(addr, "POST", "/api/browse/shop/items", &[("authorization", &a)], "").await.status, 405);
    assert_eq!(http(addr, "GET", "/api/browse/nope", &[("authorization", &a)], "").await.status, 404);
    let res = http(addr, "GET", "/api/browse/shop/nope", &[("authorization", &a)], "").await;
    assert!(res.status >= 400 && res.status < 500, "{}: {}", res.status, res.body);
    assert_eq!(http(addr, "GET", "/api/browse", &[("authorization", &a)], "").await.status, 404);
}

/// The console's data studio: tables, rows (filter, order, pages), one row
/// changed, added, duplicated and deleted, rows deleted together, a column,
/// an index, the profile, the DDL, the exports, a table made, emptied and
/// dropped; the query tab's history, EXPLAIN, export and chart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn console_studio() {
    let server = Server::new(engine("studio"), options());
    let running = server.listen("127.0.0.1:0").await.unwrap();
    let addr = running.local_addr();
    let sql = |q: &str| serde_json::json!({ "sql": q }).to_string();
    let values: Vec<String> =
        (1..=60).map(|i| format!("('item {i}', {i}.5, {})", if i % 2 == 0 { "true" } else { "false" })).collect();
    for q in [
        "CREATE TABLE items (id BIGSERIAL PRIMARY KEY, label TEXT NOT NULL, price DOUBLE PRECISION, active BOOLEAN NOT NULL DEFAULT true, meta JSONB, at TIMESTAMPTZ)".to_owned(),
        format!("INSERT INTO items (label, price, active) VALUES {}", values.join(", ")),
    ] {
        let res = http(addr, "POST", "/v1/sql", &[("authorization", "Bearer t0ken")], &sql(&q)).await;
        assert_eq!(res.status, 200, "{q}: {}", res.body);
    }
    let count = |q: &'static str| async move {
        let res = http(
            addr,
            "POST",
            "/v1/sql",
            &[("authorization", "Bearer t0ken")],
            &serde_json::json!({ "sql": q }).to_string(),
        )
        .await;
        let body: serde_json::Value = serde_json::from_str(&res.body).unwrap();
        body["rows"][0].as_object().unwrap_or_else(|| panic!("{q}: {body}")).values().next().unwrap().clone()
    };
    let mut c = Console { addr, cookies: HashMap::new() };
    let login = c.request("GET", "/admin/login", &[]).await;
    c.request("POST", "/admin/login", &[("csrf", &csrf(&login.body)), ("password", "correct horse")]).await;
    let base = "/admin/apps/nuage/tables";

    // The tables, searched.
    let list = c.request("GET", base, &[]).await;
    assert_eq!(list.status, 200);
    assert!(list.body.contains(r#"href="/admin/apps/nuage/tables/items""#) && list.body.contains("New table"));
    assert!(c.request("GET", &format!("{base}?q=zzz"), &[]).await.body.contains("No table matches."));

    // The rows: a page, a filter, an order, a size; a filter that writes is refused.
    let rows = c.request("GET", &format!("{base}/items"), &[]).await;
    assert!(rows.body.contains("item 1<") && rows.body.contains("Page 1 of 2") && !rows.body.contains("item 51<"));
    let filtered = c.request("GET", &format!("{base}/items?where=price%20%3E%2055&order=price&dir=desc"), &[]).await;
    assert!(filtered.body.contains("Page 1 of 1") && filtered.body.contains("rows 1–6 of 6"), "{}", filtered.body);
    let first = filtered.body.find("item 60<").unwrap();
    assert!(first < filtered.body.find("item 56<").unwrap(), "sorted, the largest first");
    let all = c.request("GET", &format!("{base}/items?size=100"), &[]).await;
    assert!(all.body.contains("item 60<"));
    let refused = c.request("GET", &format!("{base}/items?where=1%3D1%3B%20DELETE%20FROM%20items"), &[]).await;
    assert!(refused.body.contains("The filter was refused"), "{}", refused.body);
    assert_eq!(count("SELECT count(*) FROM items").await, 60);

    // One row, changed: typed values, NULL, a JSON; the key stays.
    let row = c.request("GET", &format!("{base}/items/row?key=3"), &[]).await;
    assert!(row.body.contains(r#"value="item 3""#), "{}", row.body);
    let token = csrf(&row.body);
    let save = [
        ("csrf", token.as_str()),
        ("key", "3"),
        ("c0", "3"),
        ("c1", "three"),
        ("c2", "9.25"),
        ("c3", "false"),
        ("c4", r#"{"a": [1, 2]}"#),
        ("c5", "2026-11-30 21:30:00"),
    ];
    let res = c.request("POST", &format!("{base}/items/row"), &save).await;
    assert_eq!(
        res.status,
        303,
        "{}",
        res.body.split("msg bad\">").nth(1).unwrap_or(&res.body).split('<').next().unwrap()
    );
    assert_eq!(
        (res.status, res.headers["location"].to_str().unwrap()),
        (303, "/admin/apps/nuage/tables/items/row?key=3&ok=saved"),
        "{}",
        res.body
    );
    assert_eq!(count("SELECT label FROM items WHERE id = 3").await, "three");
    assert_eq!(count("SELECT price FROM items WHERE id = 3").await, 9.25);
    assert_eq!(count("SELECT active FROM items WHERE id = 3").await, false);
    assert_eq!(count("SELECT meta FROM items WHERE id = 3").await, serde_json::json!({"a": [1, 2]}));
    assert!(
        c.request("GET", "/admin/apps/nuage/tables/items/row?key=3&ok=saved", &[]).await.body.contains("Row saved.")
    );
    // NULL ticked; a value that does not fit is refused, and the form keeps what was typed.
    let mut nulled = save.to_vec();
    nulled.push(("n2", "on"));
    c.request("POST", &format!("{base}/items/row"), &nulled).await;
    assert_eq!(count("SELECT price FROM items WHERE id = 3").await, serde_json::Value::Null);
    let mut wrong = save.to_vec();
    wrong[4] = ("c2", "not a number");
    let res = c.request("POST", &format!("{base}/items/row"), &wrong).await;
    assert_eq!(res.status, 400);
    assert!(res.body.contains(r#"value="not a number""#), "{}", res.body);
    // A required column left empty.
    let res = c
        .request("POST", &format!("{base}/items/row"), &[("csrf", &token), ("key", "3"), ("c1", ""), ("c3", "")])
        .await;
    assert_eq!(res.status, 400, "active is required: {}", res.body);

    // A new row: the key and the defaults from the database.
    let res =
        c.request("POST", &format!("{base}/items/row"), &[("csrf", &token), ("c1", "new one"), ("c2", "1")]).await;
    assert_eq!(res.status, 303, "{}", res.body);
    assert!(res.headers["location"].to_str().unwrap().ends_with("/items/row?key=61&ok=inserted"));
    assert_eq!(count("SELECT active FROM items WHERE id = 61").await, true);
    // Duplicated: the form of a copy, without its key.
    let copy = c.request("GET", &format!("{base}/items/row?copy=61"), &[]).await;
    assert!(copy.body.contains(r#"value="new one""#) && copy.body.contains(r#"name="key" value="""#));

    // Rows deleted together, only once “I am sure” is ticked.
    let pick = [("csrf", token.as_str()), ("k0", "1"), ("k1", "2"), ("back", "view=data&page=0")];
    assert_eq!(c.request("POST", &format!("{base}/items/rows/delete"), &pick).await.status, 400);
    let mut sure = pick.to_vec();
    sure.push(("confirm", "yes"));
    let res = c.request("POST", &format!("{base}/items/rows/delete"), &sure).await;
    assert_eq!(
        res.headers["location"].to_str().unwrap(),
        "/admin/apps/nuage/tables/items?view=data&page=0&ok=deleted&n=2"
    );
    assert_eq!(count("SELECT count(*) FROM items").await, 59);

    // The structure: a column, an index made then dropped.
    let res = c
        .request(
            "POST",
            &format!("{base}/items/column"),
            &[("csrf", &token), ("name", "stock"), ("type", "INTEGER"), ("required", "on"), ("default", "0")],
        )
        .await;
    assert_eq!(res.status, 303, "{}", res.body);
    assert_eq!(count("SELECT stock FROM items WHERE id = 5").await, 0);
    let res = c
        .request(
            "POST",
            &format!("{base}/items/index"),
            &[("csrf", &token), ("name", "items_price"), ("col2", "price")],
        )
        .await;
    assert_eq!(res.status, 303, "{}", res.body);
    let structure = c.request("GET", &format!("{base}/items?view=structure"), &[]).await;
    assert!(structure.body.contains("stock") && structure.body.contains("items_price"));
    let ddl = c.request("GET", &format!("{base}/items?view=ddl"), &[]).await;
    assert!(
        ddl.body.contains("CREATE TABLE &quot;items&quot;")
            && ddl.body.contains("CREATE INDEX &quot;items_price&quot;"),
        "{}",
        ddl.body
    );
    let res =
        c.request("POST", &format!("{base}/items/index/drop"), &[("csrf", &token), ("name", "items_price")]).await;
    assert_eq!(res.status, 303, "{}", res.body);
    assert!(!c.request("GET", &format!("{base}/items?view=ddl"), &[]).await.body.contains("items_price"));

    // The profile: filled, distinct, bars of the most frequent values.
    let profile = c.request("GET", &format!("{base}/items?view=profile"), &[]).await;
    assert_eq!(profile.status, 200);
    assert!(profile.body.contains("Distinct") && profile.body.contains(r#"class="bars""#), "{}", profile.body);

    // The exports: CSV and JSON, of the rows the filter keeps.
    let csv = c.request("GET", &format!("{base}/items/export?where=id%20%3C%206&format=csv"), &[]).await;
    assert_eq!(csv.headers["content-type"], "text/csv; charset=utf-8");
    assert!(csv.headers["content-disposition"].to_str().unwrap().contains("items.csv"));
    assert!(
        csv.body.starts_with("id,label,price,active,meta,at,stock\r\n3,three,") && csv.body.lines().count() == 4,
        "{}",
        csv.body
    );
    let json = c.request("GET", &format!("{base}/items/export?where=id%20%3D%204&format=json"), &[]).await;
    let list: serde_json::Value = serde_json::from_str(&json.body).unwrap();
    assert_eq!(list[0]["label"], "item 4");

    // A new table, from the form; emptied, then dropped behind its typed name.
    let res = c
        .request(
            "POST",
            &format!("{base}/new"),
            &[
                ("csrf", &token),
                ("table", "notes"),
                ("name0", "id"),
                ("type0", "BIGSERIAL"),
                ("pk", "0"),
                ("name1", "body"),
                ("type1", "TEXT"),
                ("req1", "on"),
            ],
        )
        .await;
    assert_eq!(
        (res.status, res.headers["location"].to_str().unwrap()),
        (303, "/admin/apps/nuage/tables/notes?view=structure&ok=created"),
        "{}",
        res.body
    );
    c.request("POST", &format!("{base}/notes/row"), &[("csrf", &token), ("c1", "hello")]).await;
    assert_eq!(count("SELECT count(*) FROM notes").await, 1);
    let res = c.request("POST", &format!("{base}/notes/empty"), &[("csrf", &token), ("confirm", "nope")]).await;
    assert_eq!(res.status, 400);
    assert_eq!(count("SELECT count(*) FROM notes").await, 1);
    c.request("POST", &format!("{base}/notes/empty"), &[("csrf", &token), ("confirm", "notes")]).await;
    assert_eq!(count("SELECT count(*) FROM notes").await, 0);
    let res = c.request("POST", &format!("{base}/notes/drop"), &[("csrf", &token), ("confirm", "notes")]).await;
    assert_eq!(res.headers["location"].to_str().unwrap(), "/admin/apps/nuage/tables?ok=dropped&table=notes");
    assert!(
        c.request("GET", "/admin/apps/nuage/tables?ok=dropped&table=notes", &[])
            .await
            .body
            .contains("Table notes dropped.")
    );
    // Without the form's token, nothing.
    assert_eq!(c.request("POST", &format!("{base}/items/drop"), &[("confirm", "items")]).await.status, 403);

    // The query tab: a chart of a label and a number, EXPLAIN, the history, an export.
    let q = "SELECT active, count(*) AS n FROM items GROUP BY active";
    let res = c.request("POST", "/admin/apps/nuage/query", &[("csrf", &token), ("sql", q)]).await;
    assert!(res.body.contains("Chart: n by active") && res.body.contains("Export as CSV"), "{}", res.body);
    let res = c
        .request(
            "POST",
            "/admin/apps/nuage/query",
            &[("csrf", &token), ("sql", "SELECT * FROM items WHERE id = 4"), ("action", "explain")],
        )
        .await;
    assert_eq!(res.status, 200, "{}", res.body);
    let page = c.request("GET", "/admin/apps/nuage/query", &[]).await;
    assert!(page.body.contains("Last queries") && page.body.contains("GROUP BY active"));
    let prefilled = c.request("GET", "/admin/apps/nuage/query?sql=SELECT%201", &[]).await;
    assert!(prefilled.body.contains(">SELECT 1</textarea>"));
    let csv = c.request("POST", "/admin/apps/nuage/query/export", &[("csrf", &token), ("sql", q)]).await;
    assert!(csv.body.starts_with("active,n\r\n"), "{}", csv.body);
    let csv =
        c.request("POST", "/admin/apps/nuage/query/export", &[("csrf", &token), ("sql", "DELETE FROM items")]).await;
    assert_eq!(csv.status, 400, "an export only reads");
    assert_eq!(count("SELECT count(*) FROM items").await, 59);

    // Relations: declared with REFERENCES, or guessed from a column's name.
    for q in [
        "CREATE TABLE orders (id BIGSERIAL PRIMARY KEY, item_id BIGINT, buyer BIGINT REFERENCES items(id), qty INTEGER, at TIMESTAMPTZ)",
        "INSERT INTO orders (item_id, buyer, qty, at) VALUES (4, 5, 2, '2026-10-01 10:00:00'), (4, 6, 1, '2026-11-02 10:00:00'), (5, 4, 7, '2026-11-03 10:00:00')",
    ] {
        let res = http(addr, "POST", "/v1/sql", &[("authorization", "Bearer t0ken")], &sql(q)).await;
        assert_eq!(res.status, 200, "{q}: {}", res.body);
    }
    let diagram = c.request("GET", &format!("{base}?view=diagram"), &[]).await;
    assert_eq!(diagram.status, 200);
    assert!(
        diagram.body.contains("<svg")
            && diagram.body.contains(r#"class="edge guess""#)
            && diagram.body.contains(r#"class="edge""#),
        "{}",
        diagram.body
    );
    let relations = c.request("GET", &format!("{base}/items?view=relations"), &[]).await;
    assert!(relations.body.contains("orders.item_id") && relations.body.contains("orders.buyer"), "{}", relations.body);
    // A value leads to the row it points to; a row lists those pointing to it.
    let orders = c.request("GET", &format!("{base}/orders"), &[]).await;
    assert!(orders.body.contains(r#"class="fk" href="/admin/apps/nuage/tables/items/row?key=4""#), "{}", orders.body);
    let item = c.request("GET", &format!("{base}/items/row?key=4"), &[]).await;
    assert!(item.body.contains("Rows pointing to this one") && item.body.contains("<b>2</b>"), "{}", item.body);
    // SQL to start from: a join among them.
    assert!(orders.body.contains("JOIN items"));
    // The profile draws histograms of numbers and of dates by month.
    let profile = c.request("GET", &format!("{base}/orders?view=profile"), &[]).await;
    assert!(profile.body.contains(r#"class="hist""#) && profile.body.contains("2026-10"), "{}", profile.body);

    // An import of CSV: a preview, then one transaction.
    let csv = "qty;item_id;nope\n3;4;x\n9;;y\n";
    let preview = c
        .request(
            "POST",
            &format!("{base}/orders/import"),
            &[("csrf", &token), ("csv", csv), ("header", "on"), ("sep", "auto")],
        )
        .await;
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert!(preview.body.contains("Import 2 row(s)") && preview.body.contains("left out"), "{}", preview.body);
    assert_eq!(count("SELECT count(*) FROM orders").await, 3, "nothing before the import");
    let res = c
        .request(
            "POST",
            &format!("{base}/orders/import"),
            &[("csrf", &token), ("csv", csv), ("header", "on"), ("sep", "auto"), ("action", "import")],
        )
        .await;
    assert_eq!(
        (res.status, res.headers["location"].to_str().unwrap()),
        (303, "/admin/apps/nuage/tables/orders?ok=imported&n=2"),
        "{}",
        res.body
    );
    assert_eq!(count("SELECT count(*) FROM orders WHERE item_id IS NULL").await, 1);
    // A value that does not fit: nothing at all.
    let res = c
        .request(
            "POST",
            &format!("{base}/orders/import"),
            &[("csrf", &token), ("csv", "qty\n1\nabc\n"), ("header", "on"), ("action", "import")],
        )
        .await;
    assert_eq!(res.status, 400);
    assert_eq!(count("SELECT count(*) FROM orders").await, 5);
    // A file, sent as multipart/form-data.
    let cookie = c.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    let body = format!(
        "--BB\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\n{token}\r\n--BB\r\nContent-Disposition: form-data; name=\"action\"\r\n\r\nimport\r\n--BB\r\nContent-Disposition: form-data; name=\"header\"\r\n\r\non\r\n--BB\r\nContent-Disposition: form-data; name=\"file\"; filename=\"o.csv\"\r\nContent-Type: text/csv\r\n\r\nqty,item_id\r\n11,4\r\n\r\n--BB--\r\n"
    );
    let res = http(
        addr,
        "POST",
        &format!("{base}/orders/import"),
        &[("content-type", "multipart/form-data; boundary=BB"), ("cookie", &cookie)],
        &body,
    )
    .await;
    assert_eq!(res.status, 303, "{}", res.body);
    assert_eq!(count("SELECT count(*) FROM orders WHERE qty = 11").await, 1);

    // Exports as SQL: a table, and the whole base, a table pointed to before the one pointing to it.
    let sql_out = c.request("GET", &format!("{base}/orders/export?format=sql"), &[]).await;
    assert!(sql_out.body.starts_with("INSERT INTO \"orders\" (\"id\""), "{}", sql_out.body);
    let dump = c.request("GET", &format!("{base}?view=dump"), &[]).await;
    assert!(dump.headers["content-disposition"].to_str().unwrap().contains("nuage.sql"));
    let (i, o) =
        (dump.body.find("CREATE TABLE \"items\"").unwrap(), dump.body.find("CREATE TABLE \"orders\"").unwrap());
    assert!(i < o, "items before orders");
    assert!(dump.body.contains("REFERENCES \"items\" (\"id\")"));

    // Tables of a family together: the side list and the overview group them.
    for q in
        ["CREATE TABLE shop_carts (id BIGSERIAL PRIMARY KEY)", "CREATE TABLE shop_coupons (id BIGSERIAL PRIMARY KEY)"]
    {
        let res = http(addr, "POST", "/v1/sql", &[("authorization", "Bearer t0ken")], &sql(q)).await;
        assert_eq!(res.status, 200, "{q}: {}", res.body);
    }
    let overview = c.request("GET", base, &[]).await;
    assert!(
        overview.body.contains(r#"id="family-shop""#) && overview.body.contains(r##"href="#family-shop""##),
        "{}",
        overview.body
    );
    assert!(overview.body.contains("Other tables") && overview.body.contains(r#"<span class="fn">shop</span>"#));
    let shop = c.request("GET", &format!("{base}/shop_carts"), &[]).await;
    assert!(
        shop.body.contains(r#"<li class="fam"><details open><summary><span class="fn">shop</span>"#),
        "the family of the table shown is open"
    );

    // In French and Spanish, every text is translated (debug builds stop on one that is not).
    for lang in ["fr", "es"] {
        c.request("GET", &format!("/admin/apps/nuage?lang={lang}"), &[]).await;
        for path in [
            base.to_owned(),
            format!("{base}/new"),
            format!("{base}/items"),
            format!("{base}/items?view=structure"),
            format!("{base}/items?view=profile"),
            format!("{base}/items?view=ddl"),
            format!("{base}/items/row?key=4"),
            format!("{base}/items/row"),
            format!("{base}/items?ok=deleted&n=2"),
            format!("{base}?view=diagram"),
            format!("{base}/items?view=relations"),
            format!("{base}/orders?view=import"),
            format!("{base}/orders?view=profile"),
            format!("{base}/items/row?key=4"),
            format!("{base}?ok=imported&n=2"),
        ] {
            assert_eq!(c.request("GET", &path, &[]).await.status, 200, "{lang} {path}");
        }
        let res = c.request("POST", "/admin/apps/nuage/query", &[("csrf", &token), ("sql", q)]).await;
        assert_eq!(res.status, 200);
    }
}

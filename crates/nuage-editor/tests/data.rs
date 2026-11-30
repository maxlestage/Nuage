//! The data workspace as a person uses it, against a real Nuage DB server
//! running in this process: open an application's data with its token,
//! browse a table, change cells, add and delete rows, save; the structure,
//! the DDL, the SQL editor; a read-only token.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use std::sync::Arc;

use common::{click, press, shows_anywhere, type_into, wait_for, window};
use eframe::egui::{self, accesskit::Role};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use nuage::{Engine, EngineOptions, Server, ServerOptions};
use nuage_editor::api::{self, Transport};
use nuage_editor::clip::FakeSink;
use nuage_editor::i18n::Lang;
use nuage_editor::secret::Secret;
use nuage_editor::vault::{MemoryVault, Vault};
use nuage_editor::{Editor, Prefs};
use serde_json::{Value as Json, json};

struct Running {
    _runtime: tokio::runtime::Runtime,
    _running: nuage::server::RunningServer,
    address: String,
    write: String,
    read: String,
}

/// A server with an application `shop`, its table `items` and three rows.
fn start(name: &str) -> Running {
    let dir = std::env::temp_dir().join(format!("nuage-editor-data-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let engine = Engine::open(dir.join("data"), EngineOptions { sync: false, ..EngineOptions::default() }).unwrap();
    let server = Arc::new(Server::new(engine, ServerOptions::default()));
    let (_, write) = server.create_app("shop", "").unwrap();
    let read = server.new_app_read_token("shop").unwrap();
    let running = runtime.block_on(server.listen("127.0.0.1:0")).unwrap();
    let address = format!("http://127.0.0.1:{}", running.local_addr().port());
    let r = Running { _runtime: runtime, _running: running, address, write, read };
    sql(
        &r,
        &[
            "CREATE TABLE items (id BIGSERIAL PRIMARY KEY, sku TEXT NOT NULL UNIQUE, price DOUBLE PRECISION, note TEXT)",
            "CREATE INDEX items_price ON items (price)",
            "INSERT INTO items (sku, price, note) VALUES ('sku-1', 1.5, 'a'), ('sku-2', 2, 'b'), ('sku-3', 3, 'c')",
        ],
    );
    r
}

/// Runs statements with the write token; their results.
fn sql(r: &Running, statements: &[&str]) -> Vec<nuage_editor::data::SqlOutcome> {
    let server =
        api::Server::for_data(&r.address, Secret::new(r.write.clone()), Lang::En, &Transport::default()).unwrap();
    let list: Vec<(String, Vec<Json>)> = statements.iter().map(|s| ((*s).to_owned(), Vec::new())).collect();
    server.data_sql("main", &list).unwrap()
}

fn rows(r: &Running, query: &str) -> Vec<Vec<Json>> {
    sql(r, &[query]).remove(0).rows
}

/// The window, its data opened with `token`.
fn opened(r: &Running, token: &str, vault: Arc<dyn Vault>) -> egui_kittest::Harness<'static, Editor> {
    let prefs = Prefs { lang: Some(Lang::En), ..Prefs::default() };
    let mut h = window(prefs, vault, FakeSink::default());
    click(&mut h, "Open with an application token");
    type_into(&mut h, "Nuage DB server address", &r.address);
    type_into(&mut h, "Application token", token);
    press(&mut h, "Open the data");
    wait_for(&mut h, "the data", |h| h.state().data().is_some_and(|d| !d.table_names().is_empty()));
    h
}

fn settle(h: &mut egui_kittest::Harness<'static, Editor>) {
    wait_for(h, "the answer", |h| !h.state().waiting_for_server());
}

#[test]
fn browse_change_and_save() {
    let r = start("grid");
    let vault: Arc<dyn Vault> = Arc::new(MemoryVault::default());
    let mut h = opened(&r, &r.write, vault.clone());
    let data = h.state().data().unwrap();
    assert_eq!((data.application.as_str(), data.read_only), ("shop", false));
    assert_eq!(data.table_names(), vec!["items"]);
    // The token was kept, under the application's name, and the application remembered.
    let key = format!("{}#data:shop", r.address);
    assert_eq!(vault.get(&key).unwrap().map(|s| s.expose().to_owned()), Some(r.write.clone()));
    assert!(h.state().prefs.data.iter().any(|s| s.application == "shop" && s.token_kept));

    // The table, in a tab: its rows, in the order of its key.
    h.get_by_label_contains("items  ·  3").click();
    h.run();
    settle(&mut h);
    for sku in ["sku-1", "sku-2", "sku-3"] {
        assert!(shows_anywhere(&h, sku), "{sku}");
    }
    assert!(shows_anywhere(&h, "Page 1 of 1"));

    // A cell changed through its menu, another set to NULL: they wait, marked.
    h.get_by_label("sku-2").click_secondary();
    h.run();
    click(&mut h, "Edit");
    let field =
        h.query_all_by_role(Role::TextInput).find(|n| n.accesskit_node().value().as_deref() == Some("sku-2")).unwrap();
    field.type_text("-renamed");
    h.run();
    h.key_press(egui::Key::Enter);
    h.run();
    h.get_by_label("c").click_secondary();
    h.run();
    click(&mut h, "Set to NULL");
    assert!(shows_anywhere(&h, "2 change(s) not saved"));
    // Nothing was sent yet.
    assert_eq!(rows(&r, "SELECT sku FROM items WHERE id = 2"), vec![vec![json!("sku-2")]]);

    // A new row, and the first one deleted.
    click(&mut h, "Add a row");
    assert!(shows_anywhere(&h, "New rows"));
    h.get_by_label("sku-1").click();
    h.run();
    click(&mut h, "Delete the row");
    // The new row's sku is required: saving says so, and sends nothing.
    press(&mut h, "Save");
    h.run();
    assert!(shows_anywhere(&h, "sku: “”: a value is required."), "the refusal names the column");
    assert_eq!(rows(&r, "SELECT count(*) FROM items"), vec![vec![json!(3)]]);
    // The new row removed (its × is the last one: the tabs' come first).
    common::press_last(&mut h, "×");
    h.run();
    // Saved: one transaction, the page read again.
    press(&mut h, "Save");
    settle(&mut h);
    assert!(shows_anywhere(&h, "Saved."));
    assert_eq!(
        rows(&r, "SELECT id, sku, note FROM items ORDER BY id"),
        vec![vec![json!(2), json!("sku-2-renamed"), json!("b")], vec![json!(3), json!("sku-3"), Json::Null]]
    );
    assert!(shows_anywhere(&h, "sku-2-renamed") && !shows_anywhere(&h, "sku-1"));

    // The structure and the DDL.
    click(&mut h, "Structure");
    assert!(shows_anywhere(&h, "DOUBLE PRECISION") && shows_anywhere(&h, "items_price"));
    click(&mut h, "DDL");
    assert!(shows_anywhere(&h, "CREATE TABLE \"items\""));
    assert!(shows_anywhere(&h, "CREATE INDEX \"items_price\" ON \"items\" (\"price\");"));
}

#[test]
fn the_sql_editor() {
    let r = start("sql");
    let mut h = opened(&r, &r.write, Arc::new(MemoryVault::default()));
    click(&mut h, "New SQL query");
    type_into(&mut h, "Query", "SELECT sku, price * 2 AS twice FROM items ORDER BY id");
    press(&mut h, "Run");
    settle(&mut h);
    assert!(shows_anywhere(&h, "3 row(s)") && shows_anywhere(&h, "twice"));
    // A statement that writes asks first.
    type_into(&mut h, "Query", "UPDATE items SET note = 'x' WHERE id = 1");
    click(&mut h, "Run");
    assert!(shows_anywhere(&h, "This query changes the database. Run it?"));
    assert_eq!(
        rows(&r, "SELECT note FROM items WHERE id = 1"),
        vec![vec![json!("a")]],
        "nothing before the confirmation"
    );
    press(&mut h, "Run it");
    settle(&mut h);
    assert!(shows_anywhere(&h, "1 row(s) changed."));
    assert_eq!(rows(&r, "SELECT note FROM items WHERE id = 1"), vec![vec![json!("x")]]);
    // A mistake: the server's message.
    type_into(&mut h, "Query", "SELECT nope FROM nowhere");
    press(&mut h, "Run");
    settle(&mut h);
    assert!(shows_anywhere(&h, "nowhere"));
}

#[test]
fn a_read_only_token() {
    let r = start("read");
    let mut h = opened(&r, &r.read, Arc::new(MemoryVault::default()));
    assert!(h.state().data().unwrap().read_only);
    assert!(shows_anywhere(&h, "Read only"));
    h.get_by_label_contains("items  ·  3").click();
    h.run();
    settle(&mut h);
    assert!(shows_anywhere(&h, "sku-1"));
    // No way to change a row.
    assert!(h.query_by_label("Add a row").is_none() && h.query_by_label("Delete the row").is_none());
    // The server refuses a write.
    click(&mut h, "New SQL query");
    type_into(&mut h, "Query", "DELETE FROM items");
    click(&mut h, "Run");
    press(&mut h, "Run it");
    settle(&mut h);
    assert_eq!(rows(&r, "SELECT count(*) FROM items"), vec![vec![json!(3)]]);
}

#[test]
fn a_wrong_token() {
    let r = start("wrong");
    let prefs = Prefs { lang: Some(Lang::En), ..Prefs::default() };
    let mut h = window(prefs, Arc::new(MemoryVault::default()), FakeSink::default());
    click(&mut h, "Open with an application token");
    type_into(&mut h, "Nuage DB server address", &r.address);
    type_into(&mut h, "Application token", "nuage_not-a-token");
    press(&mut h, "Open the data");
    wait_for(&mut h, "the refusal", |h| !h.state().waiting_for_server());
    assert!(h.state().data().is_none());
    assert!(shows_anywhere(&h, "This token opens no application on this server"));
}

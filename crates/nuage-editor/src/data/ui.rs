//! The data workspace's window: the navigator (branch, tables), the tabs of
//! tables (data, structure, DDL) and of SQL.
//!
//! Every change of a grid waits, marked, until Save: then all of them go in
//! one transaction (all or nothing), and the page is read again. Nothing is
//! sent while typing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use egui_extras::{Column, TableBuilder};
use serde_json::Value as Json;

use super::{
    BadValue, SqlOutcome, TableDesc, cell_text, count_rows, ddl, delete_row, edit_text, insert_row, parse_input,
    select_page, to_csv, to_json, update_row, writes,
};
use crate::api::{ApiError, Ping, Server, Transport};
use crate::i18n::{Lang, t, tf};
use crate::jobs::{Calls, Job, take};
use crate::secret::Secret;
use crate::theme::{self, Mark};

/// Rows per page of a grid.
pub const PAGE_SIZES: [u64; 4] = [50, 100, 250, 500];
/// The longest text a cell shows (the whole value is in the editor, and copied).
const CELL_CHARS: usize = 120;
/// Queries kept in the history of the SQL tabs.
const HISTORY: usize = 50;

/// Opens the data of an application: the server at `address`, its token, and
/// what `/v1/ping` says of them. Runs on a job's thread.
pub fn open(address: &str, token: Secret, lang: Lang, transport: &Transport) -> Result<(Server, Ping), ApiError> {
    let server = Server::for_data(address, token, lang, transport)?;
    let ping = server.ping()?;
    Ok((server, ping))
}

/// What the workspace asks of the window around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// Back to the start page.
    Close,
}

/// A change waiting in a cell of a grid.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    Text(String),
    Null,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Data,
    Structure,
    Ddl,
}

/// A page of rows, and how many the filter keeps.
struct Page {
    rows: Vec<Vec<Json>>,
    total: i64,
}

struct TableTab {
    name: String,
    view: View,
    /// The condition being typed, and the one the rows were read with.
    filter: String,
    applied: String,
    order: Option<(String, bool)>,
    page: u64,
    page_size: u64,
    rows: Vec<Vec<Json>>,
    total: Option<i64>,
    /// Changed cells, by row and column of the page.
    edits: BTreeMap<(usize, usize), Edit>,
    /// The cell being typed in, and its text.
    editing: Option<(usize, usize, String)>,
    /// Its field takes the focus at the next frame (once: Enter gives it up).
    focus_edit: bool,
    /// Rows of the page to delete.
    deleted: BTreeSet<usize>,
    /// Rows to add: one text per column (empty: its default).
    added: Vec<Vec<String>>,
    selected: Option<usize>,
    load: Option<Job<Page>>,
    save: Option<Job<()>>,
    error: Option<String>,
    note: Option<String>,
}

impl TableTab {
    fn new(name: String) -> TableTab {
        TableTab {
            name,
            view: View::Data,
            filter: String::new(),
            applied: String::new(),
            order: None,
            page: 0,
            page_size: 100,
            rows: Vec::new(),
            total: None,
            edits: BTreeMap::new(),
            editing: None,
            focus_edit: false,
            deleted: BTreeSet::new(),
            added: Vec::new(),
            selected: None,
            load: None,
            save: None,
            error: None,
            note: None,
        }
    }

    /// Changes not saved yet.
    fn pending(&self) -> usize {
        let rows: BTreeSet<usize> = self.edits.keys().map(|(r, _)| *r).collect();
        rows.len() + self.deleted.len() + self.added.len()
    }

    fn discard(&mut self) {
        self.edits.clear();
        self.editing = None;
        self.deleted.clear();
        self.added.clear();
    }
}

struct SqlTab {
    number: usize,
    text: String,
    results: Vec<SqlOutcome>,
    error: Option<String>,
    took: Option<Duration>,
    run: Option<Job<(Vec<SqlOutcome>, Duration)>>,
    /// A statement that writes waits for a confirmation.
    confirm: bool,
}

enum Tab {
    Table(Box<TableTab>),
    Sql(SqlTab),
}

/// The data of one application, opened with one of its tokens.
pub struct Workspace {
    server: Arc<Server>,
    calls: Calls,
    pub application: String,
    pub read_only: bool,
    pub branch: String,
    branches: Vec<String>,
    tables: Vec<TableDesc>,
    search: String,
    tabs: Vec<Tab>,
    active: usize,
    load: Option<Job<(Vec<String>, Vec<TableDesc>)>>,
    error: Option<String>,
    history: Vec<String>,
    sql_tabs: usize,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the token.
        f.debug_struct("Workspace")
            .field("address", &self.server.address())
            .field("application", &self.application)
            .field("branch", &self.branch)
            .finish_non_exhaustive()
    }
}

impl Workspace {
    /// The workspace of what [`open`] found; its tables are read at once.
    pub fn new(ctx: &egui::Context, calls: Calls, server: Server, ping: Ping) -> Workspace {
        let mut w = Workspace {
            server: Arc::new(server),
            calls,
            application: ping.application.clone(),
            read_only: ping.read_only(),
            branch: if ping.branch.is_empty() { "main".to_owned() } else { ping.branch.clone() },
            branches: vec!["main".to_owned()],
            tables: Vec::new(),
            search: String::new(),
            tabs: Vec::new(),
            active: 0,
            load: None,
            error: None,
            history: Vec::new(),
            sql_tabs: 0,
        };
        w.reload(ctx);
        w
    }

    /// The address of the server.
    pub fn address(&self) -> &str {
        self.server.address()
    }

    /// The tables read (for the tests).
    pub fn table_names(&self) -> Vec<&str> {
        self.tables.iter().map(|t| t.name.as_str()).collect()
    }

    /// A call is on its way.
    pub fn waiting(&self) -> bool {
        self.load.is_some()
            || self.tabs.iter().any(|tab| match tab {
                Tab::Table(tt) => tt.load.is_some() || tt.save.is_some(),
                Tab::Sql(s) => s.run.is_some(),
            })
    }

    /// Changes not saved, in all the tabs.
    pub fn pending(&self) -> usize {
        self.tabs.iter().map(|tab| if let Tab::Table(tt) = tab { tt.pending() } else { 0 }).sum()
    }

    /// Reads the branches and the tables again.
    fn reload(&mut self, ctx: &egui::Context) {
        let server = self.server.clone();
        let branch = self.branch.clone();
        self.load = Some(Job::start(ctx, &self.calls, move || {
            let branches = server.data_branches()?;
            let tables = server.data_tables(&branch)?;
            Ok((branches, tables))
        }));
    }

    fn table(&self, name: &str) -> Option<TableDesc> {
        self.tables.iter().find(|t| t.name == name).cloned()
    }

    /// Reads the page of the table tab `index`.
    fn load_page(&mut self, ctx: &egui::Context, index: usize) {
        let server = self.server.clone();
        let branch = self.branch.clone();
        let Some(Tab::Table(tt)) = self.tabs.get(index) else { return };
        let Some(desc) = self.table(&tt.name) else { return };
        let order = tt.order.clone();
        let select = select_page(
            &desc,
            &tt.applied,
            order.as_ref().map(|(c, d)| (c.as_str(), *d)),
            tt.page_size,
            tt.page * tt.page_size,
        );
        let count = count_rows(&desc, &tt.applied);
        let job = Job::start(ctx, &self.calls, move || {
            let mut out = server.data_sql(&branch, &[(select, Vec::new()), (count, Vec::new())])?.into_iter();
            let rows = out.next().map(|o| o.rows).unwrap_or_default();
            let total = out
                .next()
                .and_then(|o| o.rows.into_iter().next())
                .and_then(|r| r.into_iter().next())
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            Ok(Page { rows, total })
        });
        if let Some(Tab::Table(tt)) = self.tabs.get_mut(index) {
            tt.load = Some(job);
        }
    }

    /// Opens the table `name` in a tab (the one it has, if any).
    pub fn open_table(&mut self, ctx: &egui::Context, name: &str) {
        if let Some(i) = self.tabs.iter().position(|tab| matches!(tab, Tab::Table(tt) if tt.name == name)) {
            self.active = i;
            return;
        }
        self.tabs.push(Tab::Table(Box::new(TableTab::new(name.to_owned()))));
        self.active = self.tabs.len() - 1;
        self.load_page(ctx, self.active);
    }

    /// Opens a new SQL tab, with `text`.
    pub fn new_sql(&mut self, text: String) {
        self.sql_tabs += 1;
        self.tabs.push(Tab::Sql(SqlTab {
            number: self.sql_tabs,
            text,
            results: Vec::new(),
            error: None,
            took: None,
            run: None,
            confirm: false,
        }));
        self.active = self.tabs.len() - 1;
    }

    /// Takes the answers that came.
    fn poll(&mut self, ctx: &egui::Context, l: Lang) {
        if let Some(answer) = take(&mut self.load) {
            match answer {
                Ok((branches, tables)) => {
                    self.branches = branches;
                    self.tables = tables;
                    self.error = None;
                    // Tabs of tables gone from this branch close.
                    let names: BTreeSet<String> = self.tables.iter().map(|t| t.name.clone()).collect();
                    self.tabs.retain(|tab| !matches!(tab, Tab::Table(tt) if !names.contains(&tt.name)));
                    self.active = self.active.min(self.tabs.len().saturating_sub(1));
                }
                Err(e) => self.error = Some(e.explain(l)),
            }
        }
        let mut reload_tables = false;
        let mut reload_pages = Vec::new();
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            match tab {
                Tab::Table(tt) => {
                    if let Some(answer) = take(&mut tt.load) {
                        match answer {
                            Ok(page) => {
                                tt.rows = page.rows;
                                tt.total = Some(page.total);
                                tt.error = None;
                            }
                            Err(e) => tt.error = Some(e.explain(l)),
                        }
                    }
                    if let Some(answer) = take(&mut tt.save) {
                        match answer {
                            Ok(()) => {
                                tt.note = Some(t(l, "Saved.").to_owned());
                                tt.discard();
                                tt.selected = None;
                                reload_tables = true;
                                reload_pages.push(i);
                            }
                            Err(e) => tt.error = Some(tf(l, "Nothing was saved: {}", &[&e.explain(l)])),
                        }
                    }
                }
                Tab::Sql(s) => {
                    if let Some(answer) = take(&mut s.run) {
                        match answer {
                            Ok((results, took)) => {
                                if results.iter().any(|r| !r.has_rows()) {
                                    reload_tables = true;
                                }
                                s.results = results;
                                s.took = Some(took);
                                s.error = None;
                            }
                            Err(e) => {
                                s.results.clear();
                                s.error = Some(e.explain(l));
                            }
                        }
                    }
                }
            }
        }
        if reload_tables {
            self.reload(ctx);
        }
        for i in reload_pages {
            self.load_page(ctx, i);
        }
    }

    /// The whole workspace.
    pub fn show(&mut self, ui: &mut egui::Ui, l: Lang) -> Option<Asked> {
        let ctx = ui.ctx().clone();
        self.poll(&ctx, l);
        let mut asked = None;
        let p = *theme::of(ui);
        egui::Panel::left("data-navigator")
            .resizable(true)
            .default_size(250.0)
            .frame(egui::Frame::new().fill(p.chrome).inner_margin(egui::Margin::symmetric(12, 12)))
            .show(ui, |ui| {
                if self.navigator(ui, &ctx, l) {
                    asked = Some(Asked::Close);
                }
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::symmetric(14, 10)))
            .show(ui, |ui| self.tabs_area(ui, &ctx, l));
        asked
    }

    /// The left side: application, branch, tables. `true`: close was pressed.
    fn navigator(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, l: Lang) -> bool {
        let mut close = false;
        ui.horizontal(|ui| {
            theme::icon_badge(ui, theme::Icon::Applications);
            ui.vertical(|ui| {
                ui.label(theme::strong(&self.application));
                ui.label(RichText::new(self.server.address()).small().color(theme::of(ui).muted));
            });
        });
        if self.read_only {
            theme::pill(ui, Mark::Warn, t(l, "Read only"));
        }
        ui.add_space(6.0);
        let label = theme::strong_label(ui, t(l, "Branch"));
        let mut chosen = None;
        egui::ComboBox::from_id_salt("data-branch")
            .selected_text(&self.branch)
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for b in &self.branches {
                    if ui.selectable_label(*b == self.branch, b).clicked() {
                        chosen = Some(b.clone());
                    }
                }
            })
            .response
            .labelled_by(label.id);
        if let Some(b) = chosen.filter(|b| *b != self.branch) {
            self.branch = b;
            self.tabs.retain(|tab| matches!(tab, Tab::Sql(_)));
            self.active = 0;
            self.reload(ctx);
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button(t(l, "New SQL query")).clicked() {
                self.new_sql(String::new());
            }
            let refresh = ui.add_enabled(self.load.is_none(), egui::Button::new(t(l, "Refresh")));
            if refresh.clicked() {
                self.reload(ctx);
            }
        });
        ui.add_space(6.0);
        let label = theme::strong_label(ui, tf(l, "Tables ({})", &[&self.tables.len()]));
        ui.add(
            egui::TextEdit::singleline(&mut self.search).hint_text(t(l, "Search a table")).desired_width(f32::INFINITY),
        )
        .labelled_by(label.id);
        if let Some(e) = &self.error {
            theme::status(ui, Mark::Bad, e.clone());
        } else if self.load.is_some() && self.tables.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t(l, "Reading the tables…"));
            });
        }
        let search = self.search.trim().to_lowercase();
        let mut open = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(ui.available_height() - 40.0).show(
            ui,
            |ui| {
                for table in self.tables.iter().filter(|t| search.is_empty() || t.name.to_lowercase().contains(&search))
                {
                    let current = matches!(self.tabs.get(self.active), Some(Tab::Table(tt)) if tt.name == table.name);
                    let text = format!("{}  ·  {}", table.name, table.rows);
                    if ui.selectable_label(current, text).on_hover_text(tf(l, "{} row(s)", &[&table.rows])).clicked() {
                        open = Some(table.name.clone());
                    }
                }
            },
        );
        if let Some(name) = open {
            self.open_table(ctx, &name);
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            if ui.button(t(l, "Close the data")).clicked() {
                close = true;
            }
        });
        close
    }

    /// The tabs and the one shown.
    fn tabs_area(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, l: Lang) {
        if self.tabs.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.heading(t(l, "Choose a table on the left, or write a query."));
                ui.add_space(8.0);
                if ui.button(t(l, "Write a query")).clicked() {
                    self.new_sql(String::new());
                }
            });
            return;
        }
        let mut close = None;
        ui.horizontal_wrapped(|ui| {
            for (i, tab) in self.tabs.iter().enumerate() {
                let title = match tab {
                    Tab::Table(tt) if tt.pending() > 0 => format!("{} •", tt.name),
                    Tab::Table(tt) => tt.name.clone(),
                    Tab::Sql(s) => tf(l, "SQL {}", &[&s.number]),
                };
                if ui.selectable_label(i == self.active, title).clicked() {
                    self.active = i;
                }
                if ui.small_button("×").on_hover_text(t(l, "Close this tab")).clicked() {
                    close = Some(i);
                }
                ui.add_space(6.0);
            }
        });
        if let Some(i) = close {
            self.tabs.remove(i);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
            return;
        }
        ui.separator();
        let active = self.active;
        let is_table = matches!(self.tabs.get(active), Some(Tab::Table(_)));
        if is_table {
            self.table_tab(ui, ctx, l, active);
        } else {
            self.sql_tab(ui, ctx, l, active);
        }
    }

    fn table_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, l: Lang, index: usize) {
        let Some(Tab::Table(tt)) = self.tabs.get(index) else { return };
        let Some(desc) = self.table(&tt.name) else { return };
        let mut reload = false;
        let mut save = None;
        let read_only = self.read_only;
        let Some(Tab::Table(tt)) = self.tabs.get_mut(index) else { return };
        ui.horizontal(|ui| {
            for (view, label) in
                [(View::Data, t(l, "Data")), (View::Structure, t(l, "Structure")), (View::Ddl, t(l, "DDL"))]
            {
                if ui.selectable_label(tt.view == view, label).clicked() {
                    tt.view = view;
                }
            }
            ui.add_space(12.0);
            ui.label(RichText::new(tf(l, "{} row(s)", &[&desc.rows])).color(theme::of(ui).muted));
        });
        ui.add_space(4.0);
        match tt.view {
            View::Structure => structure(ui, &desc, l),
            View::Ddl => {
                let text = ddl(&desc);
                if ui.button(t(l, "Copy")).clicked() {
                    ui.ctx().copy_text(text.clone());
                }
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).monospace()).selectable(true));
                });
            }
            View::Data => {
                data_toolbar(ui, tt, &desc, l, read_only, &mut reload, &mut save);
                data_grid(ui, tt, &desc, l, read_only, &mut reload);
            }
        }
        if let Some(statements) = save {
            let server = self.server.clone();
            let branch = self.branch.clone();
            let job = Job::start(ctx, &self.calls, move || server.data_sql(&branch, &statements).map(|_| ()));
            if let Some(Tab::Table(tt)) = self.tabs.get_mut(index) {
                tt.save = Some(job);
                tt.note = None;
            }
        }
        if reload {
            self.load_page(ctx, index);
        }
    }

    fn sql_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, l: Lang, index: usize) {
        let mut run = None;
        let history = self.history.clone();
        let Some(Tab::Sql(s)) = self.tabs.get_mut(index) else { return };
        let label = theme::strong_label(ui, t(l, "Query"));
        let editor = ui
            .add(
                egui::TextEdit::multiline(&mut s.text)
                    .code_editor()
                    .desired_rows(8)
                    .desired_width(f32::INFINITY)
                    .hint_text("SELECT * FROM users ORDER BY id DESC LIMIT 20"),
            )
            .labelled_by(label.id);
        let run_keys = editor.has_focus() && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
        ui.horizontal_wrapped(|ui| {
            let running = s.run.is_some();
            let go = ui.add_enabled(!running && !s.text.trim().is_empty(), theme::primary(t(l, "Run"), ui)).clicked();
            ui.label(RichText::new(t(l, "Ctrl+Enter")).small().color(theme::of(ui).muted));
            if (go || run_keys) && !running && !s.text.trim().is_empty() {
                if writes(&s.text) { s.confirm = true } else { run = Some(s.text.clone()) }
            }
            if running {
                ui.spinner();
            }
            if let Some(took) = s.took {
                ui.label(RichText::new(tf(l, "{} ms", &[&took.as_millis()])).color(theme::of(ui).muted));
            }
            if !history.is_empty() {
                ui.menu_button(t(l, "History"), |ui| {
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for q in history.iter().rev() {
                            let short: String = q.chars().take(90).collect();
                            if ui.button(RichText::new(short.replace('\n', " ")).monospace()).clicked() {
                                s.text = q.clone();
                                ui.close();
                            }
                        }
                    });
                });
            }
        });
        if s.confirm {
            theme::card(ui).show(ui, |ui| {
                theme::status(ui, Mark::Warn, t(l, "This query changes the database. Run it?"));
                ui.horizontal(|ui| {
                    if ui.add(theme::danger(t(l, "Run it"), ui)).clicked() {
                        run = Some(s.text.clone());
                        s.confirm = false;
                    }
                    if ui.button(t(l, "Cancel")).clicked() {
                        s.confirm = false;
                    }
                });
            });
        }
        if let Some(e) = &s.error {
            theme::status(ui, Mark::Bad, e.clone());
        }
        ui.add_space(6.0);
        let results = s.results.clone();
        egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("sql-results").show(ui, |ui| {
            for (n, r) in results.iter().enumerate() {
                if r.has_rows() {
                    ui.horizontal(|ui| {
                        ui.label(theme::strong(tf(l, "{} row(s)", &[&r.rows.len()])));
                        if ui.button(t(l, "Copy as CSV")).clicked() {
                            ui.ctx().copy_text(to_csv(&r.columns, &r.rows));
                        }
                        if ui.button(t(l, "Copy as JSON")).clicked() {
                            ui.ctx().copy_text(to_json(&r.columns, &r.rows));
                        }
                    });
                    result_grid(ui, n, &r.columns, &r.rows, l);
                } else {
                    theme::status(ui, Mark::Ok, tf(l, "{} row(s) changed.", &[&r.rows_affected.unwrap_or(0)]));
                }
                ui.add_space(8.0);
            }
        });
        if let Some(text) = run {
            self.history.retain(|h| *h != text);
            self.history.push(text.clone());
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
            let server = self.server.clone();
            let branch = self.branch.clone();
            let job = Job::start(ctx, &self.calls, move || {
                let started = Instant::now();
                let results = server.data_sql(&branch, &[(text, Vec::new())])?;
                Ok((results, started.elapsed()))
            });
            if let Some(Tab::Sql(s)) = self.tabs.get_mut(index) {
                s.run = Some(job);
            }
        }
    }
}

/// The bar above a grid: filter, pages, changes.
fn data_toolbar(
    ui: &mut egui::Ui,
    tt: &mut TableTab,
    desc: &TableDesc,
    l: Lang,
    read_only: bool,
    reload: &mut bool,
    save: &mut Option<Vec<(String, Vec<Json>)>>,
) {
    ui.horizontal(|ui| {
        let label = theme::strong_label(ui, t(l, "WHERE"));
        let field = ui
            .add(
                egui::TextEdit::singleline(&mut tt.filter)
                    .code_editor()
                    .hint_text(filter_hint(desc))
                    .desired_width((ui.available_width() - 120.0).max(120.0)),
            )
            .labelled_by(label.id);
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui.button(t(l, "Filter")).clicked() || enter {
            tt.applied = tt.filter.clone();
            tt.page = 0;
            *reload = true;
        }
    });
    ui.horizontal_wrapped(|ui| {
        let total = tt.total.unwrap_or(0).max(0) as u64;
        let pages = total.div_ceil(tt.page_size).max(1);
        if ui.add_enabled(tt.page > 0, egui::Button::new("‹")).on_hover_text(t(l, "Previous page")).clicked() {
            tt.page -= 1;
            *reload = true;
        }
        ui.label(tf(l, "Page {} of {}", &[&(tt.page + 1), &pages]));
        if ui.add_enabled(tt.page + 1 < pages, egui::Button::new("›")).on_hover_text(t(l, "Next page")).clicked() {
            tt.page += 1;
            *reload = true;
        }
        let before = tt.page_size;
        let label = ui.label(t(l, "Rows per page"));
        egui::ComboBox::from_id_salt(("page-size", &tt.name))
            .selected_text(tt.page_size.to_string())
            .show_ui(ui, |ui| {
                for n in PAGE_SIZES {
                    ui.selectable_value(&mut tt.page_size, n, n.to_string());
                }
            })
            .response
            .labelled_by(label.id);
        if tt.page_size != before {
            tt.page = 0;
            *reload = true;
        }
        ui.label(RichText::new(tf(l, "{} row(s) found", &[&total])).color(theme::of(ui).muted));
        if ui.add_enabled(tt.load.is_none(), egui::Button::new(t(l, "Refresh"))).clicked() {
            *reload = true;
        }
        if tt.load.is_some() || tt.save.is_some() {
            ui.spinner();
        }
        if !tt.rows.is_empty() && ui.button(t(l, "Copy as CSV")).clicked() {
            let columns: Vec<String> = desc.columns.iter().map(|c| c.name.clone()).collect();
            ui.ctx().copy_text(to_csv(&columns, &tt.rows));
        }
    });
    if desc.primary_key.is_none() {
        theme::status(ui, Mark::Warn, t(l, "This table has no primary key: its rows can only be read here."));
    }
    let editable = !read_only && desc.primary_key.is_some();
    if editable {
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(l, "Add a row")).clicked() {
                tt.added.push(vec![String::new(); desc.columns.len()]);
            }
            let can_delete = tt.selected.is_some_and(|r| r < tt.rows.len());
            if ui.add_enabled(can_delete, egui::Button::new(t(l, "Delete the row"))).clicked()
                && let Some(r) = tt.selected
                && !tt.deleted.remove(&r)
            {
                tt.deleted.insert(r);
            }
            let pending = tt.pending();
            if pending > 0 {
                ui.separator();
                ui.label(RichText::new(tf(l, "{} change(s) not saved", &[&pending])).color(theme::of(ui).warn));
                if ui.add_enabled(tt.save.is_none(), theme::primary(t(l, "Save"), ui)).clicked() {
                    match statements(tt, desc, l) {
                        Ok(list) => {
                            tt.error = None;
                            *save = Some(list);
                        }
                        Err(why) => tt.error = Some(why),
                    }
                }
                if ui.add_enabled(tt.save.is_none(), egui::Button::new(t(l, "Undo the changes"))).clicked() {
                    tt.discard();
                }
            }
        });
        if !tt.added.is_empty() {
            added_rows(ui, tt, desc, l);
        }
    }
    if let Some(e) = &tt.error {
        theme::status(ui, Mark::Bad, e.clone());
    } else if let Some(n) = &tt.note {
        theme::status(ui, Mark::Ok, n.clone());
    }
    ui.add_space(4.0);
}

/// The statements of the changes waiting: updates, additions, deletions, in
/// one transaction; or which value does not fit.
fn statements(tt: &TableTab, desc: &TableDesc, l: Lang) -> Result<Vec<(String, Vec<Json>)>, String> {
    let key = desc.key_index().ok_or_else(|| t(l, "This table has no primary key.").to_owned())?;
    let mut out = Vec::new();
    let mut by_row: BTreeMap<usize, Vec<(String, Json)>> = BTreeMap::new();
    for ((r, c), edit) in &tt.edits {
        if tt.deleted.contains(r) {
            continue;
        }
        let column = desc.columns.get(*c).ok_or_else(|| t(l, "The table changed: read it again.").to_owned())?;
        let value = match edit {
            Edit::Null if column.nullable => Json::Null,
            Edit::Null => return Err(tf(l, "{} cannot be NULL.", &[&column.name])),
            Edit::Text(text) => parse_input(text, column).map_err(|e| bad_value(l, &column.name, text, &e))?,
        };
        by_row.entry(*r).or_default().push((column.name.clone(), value));
    }
    for (r, changes) in by_row {
        let pk = tt.rows.get(r).and_then(|row| row.get(key)).cloned().unwrap_or(Json::Null);
        if let Some(s) = update_row(desc, &pk, &changes) {
            out.push(s);
        }
    }
    for row in &tt.added {
        let mut values = Vec::new();
        for (column, text) in desc.columns.iter().zip(row) {
            if text.trim().is_empty() && (column.auto_increment || column.nullable || !column.default.is_null()) {
                continue;
            }
            // In a new row, an empty required field is a value forgotten, not an empty text.
            if text.trim().is_empty() {
                return Err(bad_value(l, &column.name, text, &BadValue::Required));
            }
            values.push((
                column.name.clone(),
                parse_input(text, column).map_err(|e| bad_value(l, &column.name, text, &e))?,
            ));
        }
        out.push(insert_row(desc, &values));
    }
    for r in &tt.deleted {
        let pk = tt.rows.get(*r).and_then(|row| row.get(key)).cloned().unwrap_or(Json::Null);
        if let Some(s) = delete_row(desc, &pk) {
            out.push(s);
        }
    }
    Ok(out)
}

fn bad_value(l: Lang, column: &str, text: &str, e: &BadValue) -> String {
    let why = match e {
        BadValue::Integer => t(l, "a whole number is expected"),
        BadValue::Number => t(l, "a number is expected"),
        BadValue::Boolean => t(l, "true or false is expected"),
        BadValue::Json => t(l, "JSON is expected"),
        BadValue::Required => t(l, "a value is required"),
    };
    tf(l, "{}: “{}”: {}.", &[&column, &text, &why])
}

/// The rows being added, as a form under the toolbar.
fn added_rows(ui: &mut egui::Ui, tt: &mut TableTab, desc: &TableDesc, l: Lang) {
    let mut remove = None;
    theme::card(ui).show(ui, |ui| {
        ui.label(theme::strong(t(l, "New rows (empty: the default value)")));
        egui::ScrollArea::horizontal().id_salt("added-rows").show(ui, |ui| {
            egui::Grid::new(("added", &tt.name)).striped(true).show(ui, |ui| {
                let names: Vec<egui::Id> =
                    desc.columns.iter().map(|c| ui.label(RichText::new(&c.name).strong()).id).collect();
                ui.end_row();
                for (i, row) in tt.added.iter_mut().enumerate() {
                    for ((text, c), name) in row.iter_mut().zip(&desc.columns).zip(&names) {
                        let hint = if c.auto_increment { t(l, "automatic") } else { sql_hint(&c.kind) };
                        ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(110.0))
                            .labelled_by(*name);
                    }
                    if ui.small_button("×").on_hover_text(t(l, "Remove this new row")).clicked() {
                        remove = Some(i);
                    }
                    ui.end_row();
                }
            });
        });
    });
    if let Some(i) = remove
        && i < tt.added.len()
    {
        tt.added.remove(i);
    }
}

/// An example of condition, made of the table's own columns.
fn filter_hint(desc: &TableDesc) -> String {
    let number = desc
        .columns
        .iter()
        .find(|c| !c.primary_key && matches!(c.kind.as_str(), "int" | "bigint" | "smallint" | "real" | "double"));
    let text = desc.columns.iter().find(|c| !c.primary_key && c.kind == "text");
    match (number, text) {
        (Some(n), Some(t)) => format!("{} > 10 AND {} ILIKE '%a%'", super::ident(&n.name), super::ident(&t.name)),
        (Some(n), None) => format!("{} > 10", super::ident(&n.name)),
        (None, Some(t)) => format!("{} ILIKE '%a%'", super::ident(&t.name)),
        (None, None) => desc.primary_key.as_deref().map(|k| format!("{} > 100", super::ident(k))).unwrap_or_default(),
    }
}

fn sql_hint(kind: &str) -> &'static str {
    match kind {
        "smallint" | "int" | "bigint" => "123",
        "real" | "double" => "1.5",
        "bool" => "true / false",
        "timestamptz" => "2026-11-30T12:00:00Z",
        "timestamp" => "2026-11-30 12:00:00",
        "date" => "2026-11-30",
        "time" => "12:00:00",
        "json" => "{}",
        "uuid" => "uuid",
        _ => "",
    }
}

/// The page of rows: sort by a column's name, select a row with a click, edit a
/// cell with a double click (Enter keeps it, Escape drops it), its menu sets NULL.
fn data_grid(ui: &mut egui::Ui, tt: &mut TableTab, desc: &TableDesc, l: Lang, read_only: bool, reload: &mut bool) {
    let p = *theme::of(ui);
    let editable = !read_only && desc.primary_key.is_some();
    let key = desc.key_index();
    let mut sort = None;
    let mut click_row = None;
    let mut start_edit = None;
    let mut set_null = None;
    let mut commit = None;
    let mut cancel = false;
    let rows = tt.rows.len();
    let text_height = ui.text_style_height(&egui::TextStyle::Body).max(18.0) + 8.0;
    // The label of each column's header: it names the field of a cell being edited.
    let mut header_ids: Vec<egui::Id> = Vec::with_capacity(desc.columns.len());
    TableBuilder::new(ui)
        .id_salt(("grid", &tt.name))
        .striped(true)
        .resizable(true)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::exact(28.0))
        .columns(Column::initial(150.0).at_least(48.0).clip(true), desc.columns.len())
        .min_scrolled_height(0.0)
        .header(text_height, |mut header| {
            header.col(|_| {});
            for c in &desc.columns {
                header.col(|ui| {
                    let arrow = match &tt.order {
                        Some((name, true)) if *name == c.name => " ↓",
                        Some((name, false)) if *name == c.name => " ↑",
                        None if c.primary_key => " ↑",
                        _ => "",
                    };
                    let mut text = RichText::new(format!("{}{arrow}", c.name)).strong();
                    if c.primary_key {
                        text = text.color(p.accent);
                    }
                    let r =
                        ui.add(egui::Label::new(text).sense(egui::Sense::click()).truncate()).on_hover_text(format!(
                            "{} · {}{}",
                            super::sql_type(c),
                            if c.nullable { t(l, "may be NULL") } else { t(l, "required") },
                            if c.primary_key { format!(" · {}", t(l, "primary key")) } else { String::new() }
                        ));
                    header_ids.push(r.id);
                    if r.clicked() {
                        sort = Some(c.name.clone());
                    }
                });
            }
        })
        .body(|body| {
            body.rows(text_height, rows, |mut row| {
                let r = row.index();
                let deleted = tt.deleted.contains(&r);
                row.set_selected(tt.selected == Some(r));
                row.col(|ui| {
                    let mark = if deleted {
                        RichText::new("−").color(p.error)
                    } else {
                        RichText::new((r + 1).to_string()).small().color(p.muted)
                    };
                    ui.label(mark);
                });
                let values = tt.rows.get(r).cloned().unwrap_or_default();
                for (c, column) in desc.columns.iter().enumerate() {
                    row.col(|ui| {
                        if let Some((er, ec, text)) = tt.editing.as_mut()
                            && *er == r
                            && *ec == c
                        {
                            let mut field = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
                            if let Some(id) = header_ids.get(c) {
                                field = field.labelled_by(*id);
                            }
                            if tt.focus_edit {
                                field.request_focus();
                                tt.focus_edit = false;
                            }
                            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                cancel = true;
                            } else if field.lost_focus() {
                                commit = Some((r, c, text.clone()));
                            }
                            return;
                        }
                        let original = values.get(c).cloned().unwrap_or(Json::Null);
                        let (shown, changed) = match tt.edits.get(&(r, c)) {
                            Some(Edit::Text(text)) => (text.clone(), true),
                            Some(Edit::Null) => ("NULL".to_owned(), true),
                            None => (cell_text(&original), false),
                        };
                        let short: String = shown.chars().take(CELL_CHARS).collect();
                        let mut text = RichText::new(short.replace('\n', "↵"));
                        if original.is_null() && !changed || matches!(tt.edits.get(&(r, c)), Some(Edit::Null)) {
                            text = text.italics().color(p.muted);
                        }
                        if changed {
                            text = text.background_color(p.selected).color(p.warn);
                        }
                        if deleted {
                            text = text.strikethrough().color(p.error);
                        }
                        let response = ui.add(egui::Label::new(text).sense(egui::Sense::click()).truncate());
                        if response.clicked() {
                            click_row = Some(r);
                        }
                        if editable && !deleted && Some(c) != key && response.double_clicked() {
                            let current = match tt.edits.get(&(r, c)) {
                                Some(Edit::Text(text)) => text.clone(),
                                Some(Edit::Null) => String::new(),
                                None => edit_text(&original),
                            };
                            start_edit = Some((r, c, current));
                        }
                        response.context_menu(|ui| {
                            if ui.button(t(l, "Copy the value")).clicked() {
                                ui.ctx().copy_text(shown.clone());
                                ui.close();
                            }
                            if editable && !deleted && Some(c) != key {
                                if ui.button(t(l, "Edit")).clicked() {
                                    start_edit = Some((r, c, edit_text(&original)));
                                    ui.close();
                                }
                                if column.nullable && ui.button(t(l, "Set to NULL")).clicked() {
                                    set_null = Some((r, c));
                                    ui.close();
                                }
                            }
                        });
                    });
                }
                if row.response().clicked() {
                    click_row = Some(r);
                }
            });
        });
    if rows == 0 && tt.load.is_none() {
        ui.label(RichText::new(t(l, "No row.")).color(p.muted));
    }
    if let Some(column) = sort {
        tt.order = match &tt.order {
            Some((c, false)) if *c == column => Some((column, true)),
            Some((c, true)) if *c == column => None,
            _ => Some((column, false)),
        };
        // Changes wait on rows of this page: the order stays until they are saved.
        if tt.pending() == 0 {
            tt.page = 0;
            tt.selected = None;
            *reload = true;
        } else {
            tt.error = Some(t(l, "Save or undo the changes before sorting.").to_owned());
        }
    }
    if let Some(r) = click_row {
        tt.selected = Some(r);
    }
    if cancel {
        tt.editing = None;
    } else if let Some((r, c, text)) = commit {
        let original = tt.rows.get(r).and_then(|row| row.get(c)).map(edit_text).unwrap_or_default();
        if text == original {
            tt.edits.remove(&(r, c));
        } else {
            tt.edits.insert((r, c), Edit::Text(text));
        }
        tt.editing = None;
    }
    if let Some(edit) = start_edit {
        tt.editing = Some(edit);
        tt.focus_edit = true;
    }
    if let Some((r, c)) = set_null {
        tt.edits.insert((r, c), Edit::Null);
    }
}

/// A read-only grid of a query's result.
fn result_grid(ui: &mut egui::Ui, n: usize, columns: &[String], rows: &[Vec<Json>], l: Lang) {
    let p = *theme::of(ui);
    let height = ui.text_style_height(&egui::TextStyle::Body).max(18.0) + 8.0;
    ui.push_id(("result", n), |ui| {
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .columns(Column::initial(150.0).at_least(48.0).clip(true), columns.len().max(1))
            .max_scroll_height(420.0)
            .header(height, |mut header| {
                for c in columns {
                    header.col(|ui| {
                        ui.label(RichText::new(c).strong());
                    });
                }
            })
            .body(|body| {
                body.rows(height, rows.len(), |mut row| {
                    let values = rows.get(row.index()).cloned().unwrap_or_default();
                    for i in 0..columns.len() {
                        row.col(|ui| {
                            let v = values.get(i).cloned().unwrap_or(Json::Null);
                            let full = cell_text(&v);
                            let short: String = full.chars().take(CELL_CHARS).collect();
                            let mut text = RichText::new(short.replace('\n', "↵"));
                            if v.is_null() {
                                text = text.italics().color(p.muted);
                            }
                            ui.add(egui::Label::new(text).truncate()).context_menu(|ui| {
                                if ui.button(t(l, "Copy the value")).clicked() {
                                    ui.ctx().copy_text(full.clone());
                                    ui.close();
                                }
                            });
                        });
                    }
                });
            });
    });
}

/// The columns and indexes of a table.
fn structure(ui: &mut egui::Ui, desc: &TableDesc, l: Lang) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        theme::subheading(ui, t(l, "Columns"));
        egui::Grid::new(("structure", &desc.name)).striped(true).spacing([18.0, 6.0]).show(ui, |ui| {
            for h in [t(l, "Name"), t(l, "Type"), t(l, "NULL"), t(l, "Key"), t(l, "Unique"), t(l, "Default")] {
                ui.label(RichText::new(h).strong());
            }
            ui.end_row();
            for c in &desc.columns {
                ui.label(RichText::new(&c.name).monospace());
                ui.label(RichText::new(super::sql_type(c)).monospace());
                ui.label(if c.nullable { t(l, "yes") } else { t(l, "no") });
                ui.label(if c.primary_key {
                    if c.auto_increment { t(l, "primary, automatic") } else { t(l, "primary") }
                } else {
                    ""
                });
                ui.label(if c.unique { t(l, "yes") } else { "" });
                ui.label(
                    RichText::new(if c.default.is_null() { String::new() } else { cell_text(&c.default) }).monospace(),
                );
                ui.end_row();
            }
        });
        ui.add_space(12.0);
        theme::subheading(ui, t(l, "Indexes"));
        if desc.indexes.is_empty() {
            ui.label(RichText::new(t(l, "None besides the primary key.")).color(theme::of(ui).muted));
        }
        for i in &desc.indexes {
            let name = i.name.clone().unwrap_or_else(|| t(l, "(declared by a model)").to_owned());
            let kind = if i.unique { t(l, "unique") } else { t(l, "index") };
            ui.label(RichText::new(format!("{name} · {kind} · ({})", i.columns.join(", "))).monospace());
        }
        ui.add_space(12.0);
        ui.label(
            RichText::new(tf(l, "{} row(s) · {}", &[&desc.rows, &crate::format::bytes(l, desc.bytes.max(0) as u64)]))
                .color(theme::of(ui).muted),
        );
    });
}

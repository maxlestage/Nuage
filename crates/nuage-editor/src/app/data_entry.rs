//! The way into the data workspace: a card of the start page (an address and
//! an application's token), the applications opened before, and what the
//! window does around the workspace (its jobs, closing with changes waiting).

use eframe::egui::{self, RichText};
use zeroize::Zeroizing;

use super::{Editor, Notice, SavedData, help, notice};
use crate::address;
use crate::api::{ApiError, Ping, Server};
use crate::data::ui::{Asked, Workspace, open};
use crate::i18n::{Lang, t, tf};
use crate::jobs::{Job, take};
use crate::secret::Secret;
use crate::theme::{self, Mark};

/// The form of the card.
#[derive(Default)]
pub(super) struct DataForm {
    pub(super) address: String,
    pub(super) token: Zeroizing<String>,
    show_token: bool,
    /// Keep the token in the password store once it opened the data.
    pub(super) keep: Option<bool>,
    pub(super) job: Option<Job<(Server, Ping)>>,
    /// The token to keep once the job succeeds (`None`: a kept one is used).
    to_keep: Option<Secret>,
    keep_job: Option<Job<()>>,
    pub(super) notice: Option<Notice>,
    /// The window was asked to close with changes not saved.
    pub(super) quit_ask: bool,
    /// The address and token fields are shown.
    pub(super) expanded: bool,
}

/// The name a data token is kept under in the password store: its address and
/// its application, never the address alone (the management token's).
fn vault_key(address: &str, application: &str) -> String {
    format!("{address}#data:{application}")
}

impl Editor {
    /// The data workspace is open (for the tests).
    pub fn data(&self) -> Option<&Workspace> {
        self.data.as_ref()
    }

    /// A call of the data is on its way.
    pub(super) fn data_waiting(&self) -> bool {
        self.data_form.job.is_some()
            || self.data_form.keep_job.is_some()
            || self.data.as_ref().is_some_and(Workspace::waiting)
    }

    /// The card of the start page.
    pub(super) fn data_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, l: Lang) {
        let waiting = self.data_form.job.is_some();
        let mut submit = false;
        let mut reopen = None;
        theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::subheading(ui, t(l, "The data of an application: tables, rows, SQL"));
            help(
                ui,
                t(
                    l,
                    "Browse and change the rows of an application, as a database tool does, with one of its tokens (NUAGE_TOKEN): no management token is needed.",
                ),
            );
            if let Some(n) = &self.data_form.notice {
                notice(ui, n);
            }
            let saved: Vec<SavedData> = self.prefs.data.clone();
            if !saved.is_empty() {
                ui.label(theme::strong(t(l, "Opened before")));
                for s in &saved {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("{} · {}", s.application, s.address)).monospace());
                        if s.token_kept
                            && ui
                                .add_enabled(!waiting, egui::Button::new(tf(l, "Open {}", &[&s.application])))
                                .clicked()
                        {
                            reopen = Some(s.clone());
                        }
                        if !s.token_kept && ui.button(t(l, "Use this address")).clicked() {
                            self.data_form.address = s.address.clone();
                            self.data_form.expanded = true;
                        }
                    });
                }
                ui.add_space(6.0);
            }
            if !self.data_form.expanded {
                if ui.button(t(l, "Open with an application token")).clicked() {
                    self.data_form.expanded = true;
                }
                return;
            }
            let label = theme::strong_label(ui, t(l, "Nuage DB server address"));
            ui.add(
                egui::TextEdit::singleline(&mut self.data_form.address)
                    .hint_text("https://my-nuage.herokuapp.com")
                    .desired_width(420.0),
            )
            .labelled_by(label.id);
            ui.add_space(4.0);
            let label = theme::strong_label(ui, t(l, "Application token"));
            ui.horizontal_wrapped(|ui| {
                let field = ui
                    .add(
                        egui::TextEdit::singleline(&mut *self.data_form.token)
                            .password(!self.data_form.show_token)
                            .hint_text("NUAGE_TOKEN")
                            .desired_width(340.0),
                    )
                    .labelled_by(label.id);
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                let eye = if self.data_form.show_token { t(l, "Hide") } else { t(l, "Show") };
                if ui.button(eye).clicked() {
                    self.data_form.show_token = !self.data_form.show_token;
                }
            });
            let can_keep = self.vault_status.as_ref().is_some_and(Result::is_ok);
            if can_keep {
                let mut keep = self.data_form.keep.unwrap_or(true);
                ui.checkbox(&mut keep, tf(l, "Keep the token in {}", &[&self.vault.store().place(l)]));
                self.data_form.keep = Some(keep);
            }
            ui.horizontal(|ui| {
                let ready = !self.data_form.address.trim().is_empty() && !self.data_form.token.trim().is_empty();
                if ui.add_enabled(ready && !waiting, theme::primary(t(l, "Open the data"), ui)).clicked() {
                    submit = true;
                }
                if waiting {
                    ui.spinner();
                    ui.label(t(l, "Opening…"));
                }
            });
        });
        if submit && !waiting && !self.data_form.token.trim().is_empty() {
            let token = Secret::new(self.data_form.token.trim().to_owned());
            let keep = self.data_form.keep.unwrap_or(true) && self.vault_status.as_ref().is_some_and(Result::is_ok);
            self.data_form.to_keep = keep.then(|| Secret::new(token.expose().to_owned()));
            let address = self.data_form.address.clone();
            self.open_data(ctx, l, address, Some(token), None);
        }
        if let Some(saved) = reopen {
            self.data_form.to_keep = None;
            self.open_data(ctx, l, saved.address.clone(), None, Some(saved.application));
        }
    }

    /// Opens the data at `address`, with `token`, or with the one kept for `application`.
    fn open_data(
        &mut self,
        ctx: &egui::Context,
        l: Lang,
        address: String,
        token: Option<Secret>,
        application: Option<String>,
    ) {
        self.data_form.notice = None;
        let vault = self.vault.clone();
        let transport = self.transport.clone();
        let base = address::normalize(&address).map(|a| a.base()).unwrap_or_else(|_| address.trim().to_owned());
        self.data_form.job = Some(Job::start(ctx, &self.calls, move || {
            let token = match (token, application) {
                (Some(token), _) => token,
                (None, Some(app)) => {
                    vault.get(&vault_key(&base, &app)).map_err(ApiError::Keystore)?.ok_or(ApiError::NotKept)?
                }
                (None, None) => return Err(ApiError::NotKept),
            };
            open(&address, token, l, &transport)
        }));
    }

    /// The answers of the data's calls, and the workspace's.
    pub(super) fn poll_data(&mut self, ctx: &egui::Context, l: Lang) {
        if let Some(Err(e)) = take(&mut self.data_form.keep_job) {
            self.data_form.notice = Some(Notice::warn(tf(l, "The token was not kept: {}", &[&e.explain(l)])));
        }
        let Some(answer) = take(&mut self.data_form.job) else { return };
        match answer {
            Ok((server, ping)) => {
                let base = server.address().to_owned();
                let application = ping.application.clone();
                let kept = self.data_form.to_keep.take();
                let was_kept =
                    self.prefs.data.iter().any(|s| s.address == base && s.application == application && s.token_kept);
                let token_kept = kept.is_some() || (was_kept && self.data_form.token.trim().is_empty());
                if let Some(token) = kept {
                    let vault = self.vault.clone();
                    let key = vault_key(&base, &application);
                    self.data_form.keep_job =
                        Some(Job::start(ctx, &self.calls, move || vault.set(&key, &token).map_err(ApiError::Keystore)));
                }
                self.prefs.data.retain(|s| !(s.address == base && s.application == application));
                self.prefs.data.insert(0, SavedData { address: base, application, token_kept });
                self.prefs.data.truncate(12);
                self.data_form.token = Zeroizing::new(String::new());
                self.data = Some(Workspace::new(ctx, self.calls.clone(), server, ping));
            }
            Err(e) => {
                self.data_form.to_keep = None;
                let text = match e {
                    ApiError::TokenRefused => {
                        t(l, "This token opens no application on this server: it is the NUAGE_TOKEN of the application (not the management token).").to_owned()
                    }
                    other => other.explain(l),
                };
                self.data_form.notice = Some(Notice::bad(text));
            }
        }
    }

    /// The workspace, in the whole window. `true`: it was shown.
    pub(super) fn data_page(&mut self, ui: &mut egui::Ui, l: Lang) -> bool {
        let Some(workspace) = self.data.as_mut() else { return false };
        if workspace.show(ui, l) == Some(Asked::Close) {
            if workspace.pending() > 0 {
                self.data_form.notice =
                    Some(Notice::warn(t(l, "The data were closed with changes not saved: they were dropped.")));
            }
            self.data = None;
        }
        true
    }

    /// Quitting with changes not saved asks first.
    pub(super) fn data_close_guard(&mut self, ctx: &egui::Context) -> bool {
        let pending = self.data.as_ref().map_or(0, Workspace::pending);
        if pending > 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.data_form.quit_ask = true;
            return true;
        }
        false
    }

    pub(super) fn data_quit_dialog(&mut self, ctx: &egui::Context, l: Lang) {
        if !self.data_form.quit_ask {
            return;
        }
        let pending = self.data.as_ref().map_or(0, Workspace::pending);
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("data-quit")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            theme::status(ui, Mark::Warn, tf(l, "{} change(s) not saved will be lost.", &[&pending]));
            ui.horizontal(|ui| {
                if ui.add(theme::primary(t(l, "Back to it"), ui)).clicked() {
                    answer = Some(false);
                }
                if ui.button(t(l, "Quit anyway")).clicked() {
                    answer = Some(true);
                }
            });
        });
        if let Some(quit) = answer {
            self.data_form.quit_ask = false;
            if quit {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

//! The account picker shown beside Launch agent and Open terminal: which Claude Code / Codex
//! sign-in to start with, and adding or removing accounts.

use eframe::egui::{self, RichText};

use super::App;
use super::theme::{self, pal};
use crate::accounts::{self, USUAL};

#[derive(Default)]
pub(super) struct AccountsState {
    adding: bool,
    name: String,
    copy_settings: bool,
    /// The slug whose removal waits for a second click.
    confirm_remove: Option<String>,
    message: Option<(bool, String)>,
}

impl App {
    /// The picker. `sandbox` changes only where the sign-in folders are described.
    pub(super) fn account_picker(&mut self, ui: &mut egui::Ui, id: &str, sandbox: bool) {
        let p = pal(ui);
        let current = self.settings.current_account().cloned();
        let shown = current
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or(USUAL.into());
        let mut chosen: Option<Option<String>> = None;
        let mut add = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Account").color(p.muted));
            egui::ComboBox::from_id_salt(("account", id))
                .selected_text(shown)
                .width(220.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(current.is_none(), USUAL)
                        .on_hover_text(
                            "Claude Code and Codex as you always use them (~/.claude, ~/.codex)",
                        )
                        .clicked()
                    {
                        chosen = Some(None);
                    }
                    for a in &self.settings.accounts {
                        let on = current.as_ref().is_some_and(|c| c.slug == a.slug);
                        if ui.selectable_label(on, &a.name).clicked() {
                            chosen = Some(Some(a.slug.clone()));
                        }
                    }
                    ui.separator();
                    if ui.selectable_label(false, "＋  Add account…").clicked() {
                        add = true;
                    }
                });
            if let Some(a) = &current {
                let confirm = self.accounts_ui.confirm_remove.as_deref() == Some(a.slug.as_str());
                let text = if confirm {
                    "Remove from the list?"
                } else {
                    "Remove"
                };
                if ui
                    .small_button(text)
                    .on_hover_text(
                        "Takes the account off the list. Its sign-in folder stays on disk.",
                    )
                    .clicked()
                {
                    if confirm {
                        self.remove_account(&a.slug);
                    } else {
                        self.accounts_ui.confirm_remove = Some(a.slug.clone());
                    }
                }
            }
        });
        if let Some(slug) = chosen {
            self.settings.account = slug;
            self.accounts_ui.confirm_remove = None;
            self.accounts_ui.message = None;
            self.save();
        }
        if add {
            self.accounts_ui.adding = true;
            self.accounts_ui.message = None;
        }
        if self.accounts_ui.adding {
            self.add_account_ui(ui);
        }
        if let Some(a) = self.settings.current_account() {
            let place = if sandbox {
                format!("{}/{}", accounts::SANDBOX_ROOT, a.slug).replace("/home/agent", "~")
            } else {
                accounts::host_root().join(&a.slug).display().to_string()
            };
            ui.label(
                RichText::new(format!(
                    "Claude Code and Codex keep this account's sign-in in {place}. The first time, sign in there (/login in Claude Code, codex login)."
                ))
                .small()
                .color(p.muted),
            );
        }
        if let Some((error, m)) = &self.accounts_ui.message {
            theme::note(ui, m, if *error { p.error } else { p.success }, p.text);
        }
    }

    fn add_account_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let mut done = false;
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.accounts_ui.name)
                    .hint_text("Name, e.g. Company or Personal")
                    .desired_width(220.0),
            );
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Add").clicked() || enter {
                done = true;
            }
            if ui.button("Cancel").clicked() {
                self.accounts_ui.adding = false;
                self.accounts_ui.name.clear();
            }
        });
        ui.checkbox(
            &mut self.accounts_ui.copy_settings,
            RichText::new("Copy my usual Claude Code and Codex settings (never the sign-in)")
                .small()
                .color(p.muted),
        );
        if done {
            let name = self.accounts_ui.name.clone();
            let r = accounts::add(&mut self.settings.accounts, &name).and_then(|a| {
                accounts::create_host(&a.slug, self.accounts_ui.copy_settings)?;
                Ok(a)
            });
            match r {
                Ok(a) => {
                    self.settings.account = Some(a.slug.clone());
                    self.accounts_ui.adding = false;
                    self.accounts_ui.name.clear();
                    self.accounts_ui.message = Some((
                        false,
                        format!("Added {}. Launch with it and sign in once.", a.name),
                    ));
                    self.save();
                }
                Err(e) => {
                    // `add` may have pushed it before the folders failed.
                    if let Some(i) = self
                        .settings
                        .accounts
                        .iter()
                        .position(|a| a.name == name.trim())
                    {
                        self.settings.accounts.remove(i);
                    }
                    self.accounts_ui.message = Some((true, format!("{e:#}")));
                }
            }
        }
    }

    fn remove_account(&mut self, slug: &str) {
        let Some(a) = self
            .settings
            .accounts
            .iter()
            .find(|a| a.slug == slug)
            .cloned()
        else {
            return;
        };
        self.settings.accounts.retain(|x| x.slug != slug);
        if self.settings.account.as_deref() == Some(slug) {
            self.settings.account = None;
        }
        self.accounts_ui.confirm_remove = None;
        self.accounts_ui.message = Some((
            false,
            format!(
                "Removed {} from the list. Its sign-in is still in {} on this computer (and in ~/.accounts/{} in the sandbox); delete those yourself if you no longer need them.",
                a.name,
                accounts::host_root().join(slug).display(),
                slug
            ),
        ));
        self.save();
    }
}

//! The Help menu in the header (website, updates) and the About window.

use eframe::egui::{self, RichText};

use super::App;
use super::theme::{self, pal};
use crate::launch::open_url;

const WEBSITE: &str = "https://miladganjali.github.io/PromptScope/";
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// Where new versions of PromptScope are published.
const NEWEST: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");

impl App {
    pub(super) fn help_menu(&mut self, ui: &mut egui::Ui) {
        let button = egui::Button::new("Help").min_size(egui::vec2(0.0, 28.0));
        egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
            ui.set_min_width(230.0);
            if ui
                .button("Guide and documentation")
                .on_hover_text(WEBSITE)
                .clicked()
            {
                self.open_link(WEBSITE);
            }
            ui.separator();
            if ui
                .button("Get the newest PromptScope")
                .on_hover_text(format!(
                    "You have version {}. Opens the download page: {NEWEST}",
                    env!("CARGO_PKG_VERSION")
                ))
                .clicked()
            {
                self.open_link(NEWEST);
            }
            if ui
                .add_enabled(
                    self.can_update_agents(),
                    egui::Button::new("Update agents in the sandbox"),
                )
                .on_hover_text(super::sandbox_ui::UPDATE_AGENTS_TIP)
                .on_disabled_hover_text(
                    "Start the sandbox first, and let it finish what it is doing",
                )
                .clicked()
            {
                self.update_agents();
            }
            ui.separator();
            if ui.button("About PromptScope").clicked() {
                self.show_about = true;
            }
        });
    }

    pub(super) fn about_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_about;
        egui::Window::new("About PromptScope")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(360.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let p = pal(ui);
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.icon {
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                            tex.id(),
                            [44.0, 44.0],
                        )));
                    }
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("PromptScope")
                                .size(18.0)
                                .strong()
                                .color(p.strong),
                        );
                        ui.label(
                            RichText::new(concat!("Version ", env!("CARGO_PKG_VERSION")))
                                .color(p.muted),
                        );
                    });
                });
                ui.add_space(theme::S2);
                ui.label(
                    "See what your AI coding agents send to the model, and run them in a sandbox.",
                );
                ui.add_space(theme::S2);
                ui.label(concat!("Made by ", env!("CARGO_PKG_AUTHORS")));
                ui.label(
                    RichText::new("Free for noncommercial use (PolyForm Noncommercial 1.0.0).")
                        .small()
                        .color(p.muted),
                );
                ui.add_space(theme::S3);
                ui.horizontal(|ui| {
                    for (label, url) in [
                        ("Website", WEBSITE),
                        ("GitHub", REPOSITORY),
                        ("Newest version", NEWEST),
                    ] {
                        if ui.button(label).on_hover_text(url).clicked() {
                            self.open_link(url);
                        }
                    }
                });
            });
        self.show_about = open;
    }

    fn open_link(&mut self, url: &str) {
        if let Err(e) = open_url(url) {
            self.message = Some((true, format!("{e:#}")));
        }
    }
}

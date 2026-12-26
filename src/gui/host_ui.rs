//! Programs on this computer, a card below Project containers: which programs agents in the
//! sandbox may run on this computer (`run_on_host`), and whether each run asks first. Also
//! the window that asks.

use eframe::egui::{self, RichText};

use super::theme::{self, pal, primary_button};
use super::{App, code_box};
use crate::compose::{AllowedRun, HostProgram};
use crate::host::{self, Answer};
use crate::local::{self, Site, ports_text};

#[derive(Default)]
pub(super) struct HostState {
    open: bool,
    /// The name typed in the Add field.
    add: String,
    note: Option<(bool, String)>,
    /// Whether the last change reached the agents in the sandbox, and if they must start again.
    pub(super) applied: Option<(bool, String)>,
    /// What the ports field shows, kept while the user types.
    ports: Option<String>,
    /// The open window that adds or edits a local site.
    site: Option<SiteForm>,
    /// The request the window last asked for attention for.
    alerted: Option<u64>,
}

/// What the user fills in to add or edit a local site.
struct SiteForm {
    /// The site edited, by its place in the list; `None` adds one.
    index: Option<usize>,
    name: String,
    ports: String,
    error: Option<String>,
    /// Names the hosts file points here that are not in the list yet.
    known: Vec<String>,
    /// Just opened: the domain field takes the keyboard.
    opened: bool,
}

impl SiteForm {
    fn add(sites: &[Site]) -> Self {
        let mut known = local::hosts_file_sites();
        known.retain(|n| !sites.iter().any(|s| s.name == *n));
        Self {
            index: None,
            name: String::new(),
            ports: ports_text(&local::SITE_PORTS),
            error: None,
            known,
            opened: true,
        }
    }

    fn edit(index: usize, site: &Site) -> Self {
        Self {
            index: Some(index),
            name: site.name.clone(),
            ports: ports_text(&site.ports),
            error: None,
            known: vec![],
            opened: true,
        }
    }

    /// Put the site in the list, or say why it can't be.
    fn save(&self, sites: &mut Vec<Site>) -> Result<(), String> {
        let (name, port) = local::parse_site(&self.name)?;
        let mut ports = parse_ports(&self.ports)?;
        // A pasted address with a port: that one is meant too.
        ports.extend(port);
        ports.sort_unstable();
        ports.dedup();
        if ports.is_empty() {
            return Err("Give at least one port, e.g. 80, 443".into());
        }
        let taken = sites
            .iter()
            .enumerate()
            .any(|(i, s)| s.name == name && Some(i) != self.index);
        if taken {
            return Err(format!("{name} is already in the list: edit it there."));
        }
        let site = Site { name, ports };
        match self.index.and_then(|i| sites.get_mut(i)) {
            Some(s) => *s = site,
            None => sites.push(site),
        }
        Ok(())
    }

    /// Draw the window. `Some(true)` to save, `Some(false)` to close.
    fn show(&mut self, ctx: &egui::Context) -> Option<bool> {
        let mut answer = None;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(16);
        let window = egui::Modal::new(egui::Id::unique("local-site")).frame(frame);
        let modal = window.show(ctx, |ui| {
            let p = pal(ui);
            ui.set_width(360.0);
            ui.label(
                RichText::new(if self.index.is_some() {
                    "Edit local site"
                } else {
                    "Add a local site"
                })
                .strong()
                .size(17.0),
            );
            ui.add_space(8.0);
            let mut enter = false;
            let mut field = |ui: &mut egui::Ui, title: &str, text: &mut String, hint: &str| {
                let label = ui.label(RichText::new(title).strong());
                let r = ui
                    .add(
                        egui::TextEdit::singleline(text)
                            .hint_text(hint)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(label.id);
                enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                r
            };
            let name = field(ui, "Domain", &mut self.name, "e.g. example.com or localhost");
            if std::mem::take(&mut self.opened) {
                name.request_focus();
            }
            let typed = self.name.trim().to_ascii_lowercase();
            let offer: Vec<&String> = self
                .known
                .iter()
                .filter(|n| n.contains(&typed) && **n != typed)
                .take(6)
                .collect();
            if !offer.is_empty() {
                ui.label(
                    RichText::new("In your hosts file:")
                        .small()
                        .color(p.muted),
                );
                let mut pick = None;
                for n in offer {
                    if ui
                        .link(RichText::new(n).monospace())
                        .on_hover_text("Use this domain")
                        .clicked()
                    {
                        pick = Some(n.clone());
                    }
                }
                if let Some(n) = pick {
                    self.name = n;
                }
            }
            ui.add_space(6.0);
            field(ui, "Allowed ports", &mut self.ports, "e.g. 80, 443, 5173");
            ui.label(
                RichText::new(
                    "80 is http and 443 is https. Add the port of a dev server that uses this domain, e.g. 5173.",
                )
                .small()
                .color(p.muted),
            );
            if let Some(e) = &self.error {
                ui.add_space(4.0);
                theme::note(ui, e, p.error, p.text);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let save = if self.index.is_some() { "Save" } else { "Add" };
                if ui.add(primary_button(&p, save)).clicked() || enter {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        // Esc, or a click outside; not one that loses what was typed.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape))
            || (modal.should_close() && self.name.is_empty())
        {
            answer = Some(false);
        }
        answer
    }
}

impl HostState {
    /// Another project is shown: what was typed belongs to the one before.
    pub(super) fn project_changed(&mut self) {
        *self = Self {
            open: self.open,
            alerted: self.alerted,
            ..Default::default()
        };
    }
}

impl App {
    /// Wake the window when an agent asks to run something.
    pub(super) fn host_watch(&self) {
        let ctx = self.ctx.clone();
        host::set_watcher(move || ctx.request_repaint());
    }

    fn host_summary(&self) -> (String, egui::Color32) {
        let p = if self.settings.dark {
            theme::DARK
        } else {
            theme::LIGHT
        };
        let pc = self.settings.containers();
        if pc.host_programs.is_empty() && pc.host_ports.is_empty() && pc.host_sites.is_empty() {
            return ("Off".into(), p.muted);
        }
        let mut parts = vec![];
        if !pc.host_programs.is_empty() {
            parts.push(host::names(&pc.host_programs));
            let free = pc.host_programs.iter().filter(|h| !h.ask).count();
            if free > 0 {
                parts.push(format!("{free} without asking"));
            }
        }
        if !pc.host_ports.is_empty() {
            parts.push(format!("ports {}", ports_text(&pc.host_ports)));
        }
        if !pc.host_sites.is_empty() {
            let names: Vec<&str> = pc.host_sites.iter().map(|s| s.name.as_str()).collect();
            parts.push(names.join(", "));
            if crate::browser::offered(&pc) {
                parts.push("Chrome".into());
            }
        }
        (parts.join(" · "), p.warn)
    }

    pub(super) fn host_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        if self.settings.project_dir.is_none() {
            return;
        }
        let mut pc = self.settings.containers();
        let before = pc.offers_tools();
        let mut changed = false;
        let (summary, color) = self.host_summary();
        let mut open = self.host.open;
        theme::more_row(
            ui,
            "Programs on this computer",
            &summary,
            color,
            &mut open,
            |ui| {
                ui.label(
                RichText::new(
                    "Agents may run these here, in the project folder, with your rights. Faster for \
                     installs and builds, but not sandboxed: check what a run does before you allow it.",
                )
                .small()
                .color(p.muted),
            );
                ui.add_space(4.0);
                let mut remove = None;
                for (i, h) in pc.host_programs.iter_mut().enumerate() {
                    ui.push_id(("host-program", i), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&h.name).strong().monospace());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✕").on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                            let mut ask = h.ask;
                            if ui
                                .checkbox(&mut ask, "Ask each time")
                                .on_hover_text("On: each new command waits for your OK here (with \"always allow\"). Off: every run goes ahead without asking.")
                                .changed()
                            {
                                h.ask = ask;
                                changed = true;
                            }
                        });
                    });
                    ui.label(
                        RichText::new(h.path.display().to_string())
                            .small()
                            .monospace()
                            .color(p.muted),
                    );
                    if !h.ask {
                        theme::note(
                            ui,
                            "Runs without asking: the agent can run anything this program can do.",
                            p.warn,
                            p.text,
                        );
                    }
                    if h.name.eq_ignore_ascii_case("docker") {
                        theme::note(
                            ui,
                            "docker gives the agent control of this whole computer (any container, any folder). Project containers above is the limited way to let it run the project's stack.",
                            p.error,
                            p.text,
                        );
                    }
                    if !h.allowed.is_empty() {
                        egui::CollapsingHeader::new(
                            RichText::new(format!("Always allowed ({})", h.allowed.len())).small(),
                        )
                        .id_salt("allowed")
                        .show(ui, |ui| {
                            let mut drop = None;
                            for (j, a) in h.allowed.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    if ui.small_button("✕").on_hover_text("Ask again").clicked() {
                                        drop = Some(j);
                                    }
                                    ui.label(RichText::new(&a.command).small().monospace());
                                });
                            }
                            if let Some(j) = drop {
                                h.allowed.remove(j);
                                changed = true;
                            }
                        });
                    }
                    ui.add_space(4.0);
                });
                }
                if let Some(i) = remove {
                    pc.host_programs.remove(i);
                    changed = true;
                }

                ui.horizontal(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.host.add)
                        .hint_text("program, e.g. yarn, node, blender")
                        .desired_width(200.0),
                );
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("Add").clicked() || enter {
                    let name = self.host.add.trim().to_string();
                    if !name.is_empty() {
                        match host::find(&name) {
                            Some(path) => {
                                self.host.note = add_program(&mut pc, &name, path);
                                changed |= self.host.note.as_ref().is_some_and(|(e, _)| !e);
                                self.host.add.clear();
                            }
                            None => {
                                self.host.note = Some((
                                    true,
                                    format!("`{name}` was not found on this computer's PATH. Use Browse… to pick the program."),
                                ))
                            }
                        }
                    }
                }
                if ui
                    .button("Browse…")
                    .on_hover_text("Pick the program file, e.g. blender.exe or UnrealEditor-Cmd.exe")
                    .clicked()
                    && let Some(path) = rfd::FileDialog::new().pick_file()
                {
                    let name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    self.host.note = add_program(&mut pc, &name, path);
                    changed |= self.host.note.as_ref().is_some_and(|(e, _)| !e);
                }
            });
                if let Some((is_err, msg)) = &self.host.note {
                    let c = if *is_err { p.error } else { p.accent };
                    theme::note(ui, msg, c, p.text);
                }

                ui.add_space(6.0);
                ui.label(RichText::new("Other ports the sandbox may open").strong());
                ui.label(
                RichText::new(
                    "Servers on this computer the agents may reach, at host.docker.internal:<port>. Dev servers the programs above start are reachable by themselves.",
                )
                .small()
                .color(p.muted),
            );
                let shown = ports_text(&pc.host_ports);
                let text = self.host.ports.get_or_insert_with(|| shown.clone());
                let field = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text("e.g. 8080, 5173")
                        .desired_width(200.0),
                );
                if field.lost_focus() {
                    match parse_ports(text) {
                        Ok(list) => {
                            if list != pc.host_ports {
                                pc.host_ports = list;
                                changed = true;
                            }
                            self.host.ports = None;
                        }
                        Err(e) => self.host.note = Some((true, e)),
                    }
                }

                ui.add_space(6.0);
                ui.label(RichText::new("Local sites").strong());
                ui.label(
                RichText::new(
                    "Sites your hosts file points at this computer (e.g. example.com), or localhost for a dev server. Agents open them by their name, on the ports you allow for each; your web server here answers.",
                )
                .small()
                .color(p.muted),
            );
                let mut remove = None;
                for (i, site) in pc.host_sites.iter().enumerate() {
                    ui.push_id(("site", i), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(&site.name).strong().monospace())
                                .truncate(),
                        );
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("ports {}", ports_text(&site.ports)))
                                    .small()
                                    .color(p.muted),
                            );
                            let buttons = egui::Layout::right_to_left(egui::Align::Center);
                            ui.with_layout(buttons, |ui| {
                                if ui.small_button("✕").on_hover_text("Remove").clicked() {
                                    remove = Some(i);
                                }
                                if ui.small_button("Edit").clicked() {
                                    self.host.site = Some(SiteForm::edit(i, site));
                                }
                            });
                        });
                    });
                }
                if let Some(i) = remove {
                    pc.host_sites.remove(i);
                    changed = true;
                }
                if ui.button("Add a site…").clicked() {
                    self.host.site = Some(SiteForm::add(&pc.host_sites));
                }
                ui.add_space(4.0);
                ui.add_enabled_ui(!pc.host_sites.is_empty(), |ui| {
                    changed |= ui
                        .checkbox(
                            &mut pc.browser,
                            "Let agents use a Chrome on this computer for these sites",
                        )
                        .changed();
                });
                ui.label(
                RichText::new(
                    "A separate Chrome (no sign-ins or cookies of yours) that opens only the sites above: other sites, local files and Chrome's own pages are refused. Needs Chrome and Node.js (npx). Agents get it in a new session. Sites and ports you change after that apply at once.",
                )
                .small()
                .color(p.muted),
            );
                if crate::browser::offered(&pc) {
                    ui.label(
                    RichText::new(
                        "To point at a part of the page: ask the agent to open it, then in that Chrome's DevTools (it opens with the page) right-click an element and add a comment, e.g. \"this column is cut off\". Comment on as many parts as you like: 10 seconds after your last comment, PromptScope passes them all to the agent in the sandbox in one message, once the agent waits at its prompt: it gets the element with the comment, fixes it and replies there.",
                    )
                    .small()
                    .color(p.accent),
                );
                }
                if let Some((is_err, msg)) = &self.host.applied {
                    let c = if *is_err { p.error } else { p.accent };
                    theme::note(ui, msg, c, p.text);
                }
            },
        );
        self.host.open = open;
        if let Some(form) = &mut self.host.site {
            match form.show(ui.ctx()) {
                Some(true) => match form.save(&mut pc.host_sites) {
                    Ok(()) => {
                        self.host.site = None;
                        changed = true;
                    }
                    Err(e) => form.error = Some(e),
                },
                Some(false) => self.host.site = None,
                None => {}
            }
        }
        if changed {
            self.host.applied = None;
            if self.shown_in_sandbox().is_some() && (before || pc.offers_tools()) {
                self.containers_register(pc.clone(), true);
            }
            self.settings.set_containers(pc);
            self.save();
        }
    }

    /// The window that asks about a run, while one waits.
    pub(super) fn host_approval_window(&mut self, ctx: &egui::Context) {
        let waiting = host::pending();
        let Some(r) = waiting.first().cloned() else {
            return;
        };
        if self.host.alerted != Some(r.id) {
            self.host.alerted = Some(r.id);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Critical,
            ));
        }
        let mut choice = None;
        egui::Window::new("An agent wants to run a program on this computer")
            .collapsible(false)
            .resizable(false)
            .default_width(540.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let p = pal(ui);
                ui.label(
                    RichText::new(format!(
                        "For the project {}",
                        crate::projects::folder_name(&r.project)
                    ))
                    .strong(),
                )
                .on_hover_text(r.project.display().to_string());
                ui.label(RichText::new("Command").small().strong().color(p.muted));
                code_box(ui, &r.run.command, "host-approval-command");
                ui.label(
                    RichText::new(format!("In {}", r.run.folder.display()))
                        .small()
                        .color(p.muted),
                );
                for line in &r.run.preview {
                    theme::note(ui, line, p.warn, p.text);
                }
                ui.label(
                    RichText::new(
                        "It runs with your rights on this computer, outside the sandbox.",
                    )
                    .small()
                    .color(p.muted),
                );
                if waiting.len() > 1 {
                    ui.label(
                        RichText::new(format!("{} more waiting after this one", waiting.len() - 1))
                            .small()
                            .color(p.muted),
                    );
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.add(primary_button(&p, "Allow once")).clicked() {
                        choice = Some(Answer::Once);
                    }
                    if ui
                        .button("Always allow this command")
                        .on_hover_text(if r.run.script_hash.is_some() {
                            "Don't ask again for this exact command while the script stays the same"
                        } else {
                            "Don't ask again for this exact command"
                        })
                        .clicked()
                    {
                        choice = Some(Answer::Always);
                    }
                    if ui.button("Deny").clicked() {
                        choice = Some(Answer::Deny);
                    }
                });
            });
        let Some(a) = choice else {
            return;
        };
        if a == Answer::Always {
            let key = crate::compose::key(&r.project);
            let pc = self.settings.containers.entry(key).or_default();
            if let Some(h) = pc
                .host_programs
                .iter_mut()
                .find(|h| h.name == r.run.program)
            {
                h.allowed.push(AllowedRun {
                    command: r.run.command.clone(),
                    script_hash: r.run.script_hash.clone(),
                });
                self.save();
            }
        }
        host::answer(r.id, a);
    }
}

/// `8080, 5173` (spaces or commas) as a sorted list.
fn parse_ports(text: &str) -> Result<Vec<u16>, String> {
    let mut out = vec![];
    for part in text.split([',', ' ', ';']).filter(|s| !s.trim().is_empty()) {
        match part.trim().parse::<u16>() {
            Ok(p) if p > 0 => out.push(p),
            _ => return Err(format!("`{}` is not a port (1 to 65535).", part.trim())),
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Add a program to the list; the note to show.
fn add_program(
    pc: &mut crate::compose::ProjectContainers,
    name: &str,
    path: std::path::PathBuf,
) -> Option<(bool, String)> {
    if name.is_empty() {
        return Some((true, "That file has no name to call it by.".into()));
    }
    if pc
        .host_programs
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case(name))
    {
        return Some((true, format!("`{name}` is already in the list.")));
    }
    let shown = path.display().to_string();
    pc.host_programs.push(HostProgram {
        name: name.to_string(),
        path,
        ask: true,
        allowed: vec![],
    });
    Some((false, format!("Added `{name}` ({shown}).")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_added_and_edited() {
        let mut sites = vec![];
        let mut form = SiteForm::add(&sites);
        assert!(form.save(&mut sites).is_err(), "no name");
        form.name = "http://Shop.test:5199/cart".into();
        form.save(&mut sites).unwrap();
        assert_eq!(sites[0].name, "shop.test");
        assert_eq!(sites[0].ports, [80, 443, 5199]);
        assert!(form.save(&mut sites).unwrap_err().contains("already"));

        let mut form = SiteForm::edit(0, &sites[0]);
        assert_eq!(form.ports, "80, 443, 5199");
        form.ports = " ".into();
        assert!(form.save(&mut sites).unwrap_err().contains("one port"));
        form.ports = "8080".into();
        form.save(&mut sites).unwrap();
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].ports, [8080]);
    }

    #[test]
    fn ports_are_parsed() {
        assert_eq!(parse_ports("8081, 5173 8081").unwrap(), [5173, 8081]);
        assert_eq!(parse_ports("").unwrap(), Vec::<u16>::new());
        assert!(parse_ports("80, x").is_err());
        assert!(parse_ports("0").is_err());
        assert_eq!(ports_text(&[5173, 8081]), "5173, 8081");
    }
}

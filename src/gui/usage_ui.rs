//! The Usage tab: tokens and API-equivalent cost per project and per session, and the
//! price list in the Settings window.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, RichText, Stroke};

use super::theme::{self, badge, pal};
use super::{App, Row, Tab, empty_state};
use crate::prices::{self, PriceOverride, Prices, Rate};
use crate::usage::{self, ProjectUsage, SessionUsage, Tokens, count, money};

const PERIODS: [&str; 4] = ["Today", "7 days", "30 days", "All"];
/// While the tab is open, new captures are added up at most this often.
const REFRESH: Duration = Duration::from_secs(5);

type Done = Result<(Vec<ProjectUsage>, usage::Chart, Vec<usage::AccountUsage>), String>;

pub(super) struct UsageState {
    period: usize,
    result: Option<Vec<ProjectUsage>>,
    chart: Option<usage::Chart>,
    /// The charts show tokens instead of cost.
    chart_tokens: bool,
    pending: Option<Receiver<Done>>,
    /// Why the usage index could not be read, if it could not.
    error: Option<String>,
    /// Captures and settings the result was made from; a change makes it stale.
    made_from: Option<(usize, usize, String, Option<Option<String>>)>,
    last: Option<Instant>,
    /// Only this account's calls (`Some(None)` is the usual sign-in); `None` is every account.
    account: Option<Option<String>>,
    /// Calls, tokens and cost per account in this period, before the account filter.
    accounts: Vec<usage::AccountUsage>,
}

impl Default for UsageState {
    fn default() -> Self {
        Self {
            // All, so the tab is never empty the first time it opens.
            period: PERIODS.len() - 1,
            result: None,
            chart: None,
            chart_tokens: false,
            pending: None,
            error: None,
            made_from: None,
            last: None,
            account: None,
            accounts: vec![],
        }
    }
}

/// Requests shows only this session's captures.
pub(super) struct SessionFilter {
    pub label: String,
    pub bases: std::collections::HashSet<String>,
}

fn since(period: usize) -> Option<DateTime<Utc>> {
    let now = Local::now();
    let start = match period {
        0 => now
            .date_naive()
            .and_hms_opt(0, 0, 0)?
            .and_local_timezone(Local)
            .earliest()?,
        1 => now - chrono::Duration::days(7),
        2 => now - chrono::Duration::days(30),
        _ => return None,
    };
    Some(start.with_timezone(&Utc))
}

fn duration(s: &SessionUsage) -> String {
    let (Some(a), Some(b)) = (s.start, s.end) else {
        return "–".into();
    };
    let m = (b - a).num_minutes();
    match m {
        0 => "< 1 min".into(),
        1..60 => format!("{m} min"),
        60..1440 => format!("{} h {} min", m / 60, m % 60),
        _ => format!("{} d {} h", m / 1440, m % 1440 / 60),
    }
}

fn when(at: Option<DateTime<Utc>>) -> String {
    at.map(|t| t.with_timezone(&Local).format("%b %d %H:%M").to_string())
        .unwrap_or_default()
}

/// Without a trailing date: `claude-haiku-4-5-20251001` → `claude-haiku-4-5`.
pub(super) fn short_model(m: &str) -> String {
    match m.rsplit_once('-') {
        Some((head, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => {
            head.to_string()
        }
        _ => m.to_string(),
    }
}

fn agent_label(agent: &str) -> String {
    if agent == "sandbox" {
        "Sandbox".into()
    } else {
        crate::agents::find_agent(agent)
            .map(|a| a.label.to_string())
            .unwrap_or_else(|| agent.to_string())
    }
}

impl App {
    /// The Requests | Usage switch at the top of the right side.
    pub(super) fn tabs_ui(&mut self, ui: &mut egui::Ui) {
        let chosen = (self.tab == Tab::Usage) as usize;
        if let Some(i) = theme::segmented(ui, &["Requests", "Usage"], chosen, 92.0) {
            self.tab = if i == 1 { Tab::Usage } else { Tab::Requests };
        }
    }

    /// Start adding up again when the captures, prices or period changed.
    fn refresh_usage(&mut self) {
        let dir = self
            .running
            .as_ref()
            .map(|r| r.log_dir.clone())
            .unwrap_or_else(|| self.log_dir());
        let st = &mut self.usage;
        if let Some(rx) = &st.pending {
            match rx.try_recv() {
                Ok(done) => {
                    match done {
                        Ok((result, chart, accounts)) => {
                            st.result = Some(result);
                            st.chart = Some(chart);
                            st.accounts = accounts;
                            st.error = None;
                        }
                        Err(e) => st.error = Some(e),
                    }
                    st.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
                Err(_) => st.pending = None,
            }
        }
        let captures = self
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Capture(_)))
            .count();
        let key = (
            captures,
            st.period,
            serde_json::to_string(&self.settings.prices).unwrap_or_default(),
            st.account.clone(),
        );
        let stale = st.made_from.as_ref() != Some(&key);
        let soon = st.last.is_some_and(|t| t.elapsed() < REFRESH);
        // A new period or price applies at once; new captures wait for the next refresh.
        let only_new_captures = st
            .made_from
            .as_ref()
            .is_some_and(|(_, p, s, a)| *p == key.1 && *s == key.2 && *a == key.3);
        if !stale || st.pending.is_some() {
            return;
        }
        if soon && only_new_captures && st.result.is_some() {
            self.ctx.request_repaint_after(REFRESH);
            return;
        }
        let prices = Prices::new(&self.settings.prices);
        let since = since(st.period);
        let account = st.account.clone();
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            // The SQLite index in the log folder: only captures it does not have yet are read.
            let done = crate::usage_index::calls(&dir, since)
                .map(|mut calls| {
                    let accounts = usage::by_account(&calls, &prices);
                    if let Some(a) = &account {
                        calls.retain(|c| &c.account == a);
                    }
                    let projects = usage::summarize(&calls, None, &prices);
                    let order: Vec<Option<String>> =
                        projects.iter().map(|p| p.project.clone()).collect();
                    let chart = usage::chart(&calls, since, Utc::now(), &order, &prices);
                    (projects, chart, accounts)
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(done);
            ctx.request_repaint();
        });
        st.pending = Some(rx);
        st.made_from = Some(key);
        st.last = Some(Instant::now());
    }

    pub(super) fn usage_ui(&mut self, ui: &mut egui::Ui) {
        self.refresh_usage();
        let p = pal(ui);
        let total = self.usage.result.as_ref().map(|r| {
            let mut t = Tokens::default();
            let mut cost = 0.0;
            for pu in r {
                t.add(pu.tokens);
                cost += pu.cost;
            }
            (t, cost)
        });
        // The choices on one line (wrapping when narrow), the totals on their own: the two
        // never share a row, so they can't overlap.
        ui.horizontal_wrapped(|ui| {
            self.tabs_ui(ui);
            ui.add_space(theme::S2);
            let period = self.usage.period;
            if let Some(i) = theme::wrapping(ui, "periods", |ui| {
                theme::segmented(ui, &PERIODS, period, 64.0)
            }) {
                self.usage.period = i;
            }
            theme::wrapping(ui, "account", |ui| self.account_filter_ui(ui));
        });
        ui.add_space(theme::S2);
        ui.horizontal_wrapped(|ui| {
            match total {
                Some((t, cost)) => {
                    ui.label(
                        RichText::new(money(cost))
                            .size(22.0)
                            .strong()
                            .color(p.strong),
                    )
                    .on_hover_text("For every project in this period");
                    ui.label(
                        RichText::new(format!("at API price · {} tokens", count(t.total())))
                            .color(p.muted),
                    );
                }
                None => {
                    ui.label(RichText::new("Adding up…").color(p.muted));
                }
            }
            if self.usage.pending.is_some() {
                ui.spinner();
            }
            theme::wrapping_right(ui, "prices", |ui| {
                if ui
                    .button("Prices…")
                    .on_hover_text("See and change the price of each model")
                    .clicked()
                {
                    self.show_settings = true;
                    self.show_prices = true;
                }
            });
        });
        theme::hint(
            ui,
            &format!(
                "What these tokens would cost at the provider's list price ({}). A subscription such as Claude Pro is billed differently.",
                prices::AS_OF
            ),
        );
        ui.add_space(6.0);

        let icon = self.icon.clone();
        if let Some(e) = &self.usage.error {
            theme::note(
                ui,
                &format!(
                    "Could not read the usage index ({}): {e}",
                    crate::usage_index::FILE
                ),
                p.error,
                p.text,
            );
            ui.add_space(6.0);
        }
        let Some(result) = self.usage.result.clone() else {
            ui.centered_and_justified(|ui| ui.spinner());
            return;
        };
        let mut open_session: Option<SessionFilter> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if result.is_empty() {
                    let hint = if self.usage.period == 3 {
                        "Usage appears here once an agent has made a model call."
                    } else {
                        "No model calls in this period. Choose All to see every one."
                    };
                    empty_state(ui, icon.as_ref(), "No usage yet", hint);
                    return;
                }
                if let Some(pick) = self.accounts_card(ui) {
                    self.usage.account = Some(pick);
                }
                if let Some(chart) = &self.usage.chart {
                    let mut tokens = self.usage.chart_tokens;
                    charts_card(ui, chart, &mut tokens);
                    self.usage.chart_tokens = tokens;
                    ui.add_space(8.0);
                }
                for (i, pu) in result.iter().enumerate() {
                    // The same colour as in the chart, while the project has one.
                    let color =
                        (i < usage::CHART_SERIES).then(|| super::chart_ui::series_color(ui, i));
                    if let Some(f) = project_ui(ui, pu, color) {
                        open_session = Some(f);
                    }
                    ui.add_space(8.0);
                }
            });
        if let Some(f) = open_session {
            self.session_filter = Some(f);
            self.tab = Tab::Requests;
            self.selected = None;
            self.viewer = None;
        }
    }

    /// Accounts seen in this period, or set up: the filter is shown when there is more than
    /// the usual sign-in.
    fn account_choices(&self) -> Vec<Option<String>> {
        let mut out: Vec<Option<String>> = vec![None];
        for a in &self.usage.accounts {
            if !out.contains(&a.account) {
                out.push(a.account.clone());
            }
        }
        for a in &self.settings.accounts {
            let s = Some(a.slug.clone());
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    fn account_filter_ui(&mut self, ui: &mut egui::Ui) {
        let choices = self.account_choices();
        if choices.len() < 2 {
            return;
        }
        let label =
            |a: &Option<String>| crate::accounts::label(&self.settings.accounts, a.as_deref());
        let shown = match &self.usage.account {
            None => "All accounts".to_string(),
            Some(a) => label(a),
        };
        let mut pick: Option<Option<Option<String>>> = None;
        ui.add_space(8.0);
        egui::ComboBox::from_id_salt("usage-account")
            .selected_text(shown)
            .width(150.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(self.usage.account.is_none(), "All accounts")
                    .clicked()
                {
                    pick = Some(None);
                }
                for a in &choices {
                    let on = self.usage.account.as_ref() == Some(a);
                    if ui.selectable_label(on, label(a)).clicked() {
                        pick = Some(Some(a.clone()));
                    }
                }
            });
        if let Some(p) = pick {
            self.usage.account = p;
        }
    }

    /// Calls, tokens and cost per account, when more than one account was used. Returns the
    /// account clicked, to filter by it.
    fn accounts_card(&self, ui: &mut egui::Ui) -> Option<Option<String>> {
        let rows = &self.usage.accounts;
        if rows.len() < 2 && rows.iter().all(|r| r.account.is_none()) {
            return None;
        }
        let p = pal(ui);
        let mut clicked = None;
        theme::card(ui, |ui| {
            ui.label(RichText::new("By account").strong().color(p.strong));
            ui.label(
                RichText::new("Every account in this period; click one to see only its usage.")
                    .small()
                    .color(p.muted),
            );
            ui.add_space(4.0);
            egui::Grid::new("usage-by-account")
                .num_columns(4)
                .spacing([18.0, 4.0])
                .show(ui, |ui| {
                    for h in ["Account", "Calls", "Tokens", "At API price"] {
                        ui.label(RichText::new(h).small().color(p.muted));
                    }
                    ui.end_row();
                    for r in rows {
                        let name =
                            crate::accounts::label(&self.settings.accounts, r.account.as_deref());
                        let on = self.usage.account.as_ref() == Some(&r.account);
                        if ui
                            .selectable_label(on, RichText::new(name).strong())
                            .on_hover_text("See only this account's usage")
                            .clicked()
                        {
                            clicked = Some(r.account.clone());
                        }
                        ui.label(r.calls.to_string());
                        ui.label(count(r.tokens.total()));
                        ui.label(money(r.cost));
                        ui.end_row();
                    }
                });
        });
        ui.add_space(8.0);
        clicked
    }

    /// The price list, in the Settings window.
    pub(super) fn prices_settings_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.label(
            RichText::new(format!(
                "US dollars per million tokens, for the cost in the Usage tab. Built-in prices are the providers' API list prices as of {}. Your prices win; a model id's start (e.g. gpt-6) covers every model that starts with it.",
                prices::AS_OF
            ))
            .small()
            .color(p.muted),
        );
        ui.add_space(4.0);
        let mut changed = false;
        let mut remove = None;
        if !self.settings.prices.is_empty() {
            egui::Grid::new("price-overrides")
                .num_columns(6)
                .spacing([6.0, 4.0])
                .show(ui, |ui| {
                    for h in ["Model", "Input", "Cache write", "Cache read", "Output", ""] {
                        ui.label(RichText::new(h).small().color(p.muted));
                    }
                    ui.end_row();
                    for (i, o) in self.settings.prices.iter_mut().enumerate() {
                        changed |= ui
                            .add_sized(
                                [170.0, 22.0],
                                egui::TextEdit::singleline(&mut o.model)
                                    .hint_text("model id, e.g. gpt-6"),
                            )
                            .lost_focus();
                        for v in [
                            &mut o.rate.input,
                            &mut o.rate.cache_write,
                            &mut o.rate.cache_read,
                            &mut o.rate.output,
                        ] {
                            changed |= ui
                                .add(
                                    egui::DragValue::new(v)
                                        .range(0.0..=10_000.0)
                                        .speed(0.01)
                                        .max_decimals(4)
                                        .prefix("$"),
                                )
                                .changed();
                        }
                        if ui.small_button("✕").on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                        ui.end_row();
                    }
                });
        }
        if let Some(i) = remove {
            self.settings.prices.remove(i);
            changed = true;
        }
        ui.horizontal(|ui| {
            if ui
                .button("+ Add model")
                .on_hover_text("Add a price, or change a built-in one")
                .clicked()
            {
                self.settings.prices.push(PriceOverride {
                    model: String::new(),
                    rate: Rate {
                        input: 1.0,
                        cache_write: 1.0,
                        cache_read: 0.1,
                        output: 5.0,
                    },
                });
                changed = true;
            }
            if !self.settings.prices.is_empty()
                && ui
                    .button("Reset to built-in")
                    .on_hover_text("Remove all your prices")
                    .clicked()
            {
                self.settings.prices.clear();
                changed = true;
            }
        });
        if changed {
            self.save();
        }
        egui::CollapsingHeader::new(
            RichText::new(format!(
                "Built-in prices ({} models)",
                prices::BUILT_IN.len()
            ))
            .small(),
        )
        .id_salt("built-in-prices")
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    egui::Grid::new("built-in-prices-grid")
                        .num_columns(5)
                        .striped(true)
                        .spacing([12.0, 2.0])
                        .show(ui, |ui| {
                            for h in ["Model", "Input", "Cache write", "Cache read", "Output"] {
                                ui.label(RichText::new(h).small().color(p.muted));
                            }
                            ui.end_row();
                            for (model, price) in prices::BUILT_IN {
                                ui.label(RichText::new(*model).monospace().small());
                                let r = price.rate;
                                for v in [r.input, r.cache_write, r.cache_read, r.output] {
                                    ui.label(RichText::new(format!("${v}")).small());
                                }
                                ui.end_row();
                                if let Some((over, l)) = price.long {
                                    ui.label(
                                        RichText::new(format!("  prompts over {}", count(over)))
                                            .small()
                                            .weak(),
                                    );
                                    for v in [l.input, l.cache_write, l.cache_read, l.output] {
                                        ui.label(RichText::new(format!("${v}")).small().weak());
                                    }
                                    ui.end_row();
                                }
                            }
                        });
                });
        });
    }
}

/// The charts above the project cards: over time by project, and by model.
fn charts_card(ui: &mut egui::Ui, chart: &usage::Chart, tokens: &mut bool) {
    let p = pal(ui);
    theme::card(ui, |ui| {
        let per = match chart.step {
            usage::Step::Hour => "per hour",
            usage::Step::Day => "per day",
            usage::Step::Week => "per week",
        };
        ui.horizontal(|ui| {
            let what = if *tokens { "Tokens" } else { "Cost" };
            ui.label(
                RichText::new(format!("{what} {per}"))
                    .small()
                    .strong()
                    .color(p.muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.selectable_label(*tokens, "Tokens").clicked() {
                    *tokens = true;
                }
                if ui.selectable_label(!*tokens, "Cost").clicked() {
                    *tokens = false;
                }
            });
        });
        let wide = ui.available_width() > 860.0;
        let body = |ui: &mut egui::Ui, tokens: bool| {
            if wide {
                ui.columns_const(|[left, right]| {
                    left.set_width(left.available_width());
                    super::chart_ui::time_chart(left, chart, tokens);
                    right.label(RichText::new("By model").small().strong().color(p.muted));
                    super::chart_ui::model_chart(right, chart, tokens);
                });
            } else {
                super::chart_ui::time_chart(ui, chart, tokens);
                ui.add_space(8.0);
                ui.label(RichText::new("By model").small().strong().color(p.muted));
                super::chart_ui::model_chart(ui, chart, tokens);
            }
        };
        body(ui, *tokens);
    });
}

/// One project's card: its totals, then a row per session. Returns the clicked session.
fn project_ui(
    ui: &mut egui::Ui,
    pu: &ProjectUsage,
    color: Option<egui::Color32>,
) -> Option<SessionFilter> {
    let p = pal(ui);
    let mut clicked = None;
    let name = pu
        .project
        .clone()
        .unwrap_or_else(|| "Project not recorded".into());
    let id = ui.make_persistent_id(("usage-project", &name));
    theme::card(ui, |ui| {
        ui.set_width(ui.available_width());
        let mut state =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
        let head = ui.horizontal(|ui| {
            state.show_toggle_button(ui, egui::collapsing_header::paint_default_icon);
            if let Some(c) = color {
                let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 3, c);
            }
            let title = ui.add(
                egui::Label::new(
                    RichText::new(
                        if pu.project.is_some() { "📁 " } else { "" }.to_string() + &name,
                    )
                    .strong()
                    .color(p.strong),
                )
                .truncate()
                .sense(egui::Sense::click()),
            );
            if pu.project.is_none() {
                title
                    .clone()
                    .on_hover_text("Captures made before PromptScope recorded the project folder");
            }
            if title.clicked() {
                state.toggle(ui);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                badge(ui, money(pu.cost), p.accent);
                ui.label(
                    RichText::new(format!(
                        "{} session{} · {} calls · {} tokens",
                        pu.sessions.len(),
                        if pu.sessions.len() == 1 { "" } else { "s" },
                        pu.calls,
                        count(pu.tokens.total())
                    ))
                    .color(p.muted),
                );
            });
        });
        let _ = head;
        state.show_body_unindented(ui, |ui| {
            ui.add_space(4.0);
            if !pu.unpriced.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "No price for {}: their tokens are counted, not their cost. Add a price with Prices….",
                        pu.unpriced.join(", ")
                    ))
                    .small()
                    .color(p.warn),
                );
            }
            clicked = sessions_table(ui, pu);
        });
    });
    clicked
}

const COLS: [(&str, f32); 10] = [
    ("Started", 104.0),
    ("Length", 66.0),
    ("From", 76.0),
    ("Model", 200.0),
    ("Calls", 48.0),
    ("Input", 62.0),
    ("C. WRITE", 72.0),
    ("C. READ", 72.0),
    ("Output", 64.0),
    ("COST", 70.0),
];

fn sessions_table(ui: &mut egui::Ui, pu: &ProjectUsage) -> Option<SessionFilter> {
    let p = pal(ui);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mono = egui::TextStyle::Monospace.resolve(ui.style());
    let small = egui::TextStyle::Small.resolve(ui.style());
    // Narrow windows squeeze the model column first.
    let fixed: f32 = COLS.iter().map(|(_, w)| w).sum::<f32>() - COLS[3].1 + 20.0;
    let model_w = (ui.available_width() - fixed).clamp(110.0, 260.0);
    let cells = |rect: egui::Rect| -> Vec<egui::Rect> {
        let mut x = rect.left() + 10.0;
        COLS.iter()
            .enumerate()
            .map(|(i, (_, w))| {
                let w = if i == 3 { model_w } else { *w };
                let r = egui::Rect::from_min_max(
                    egui::pos2(x, rect.top()),
                    egui::pos2((x + w - 8.0).min(rect.right()), rect.bottom()),
                );
                x += w;
                r
            })
            .collect()
    };
    let (head, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.0), egui::Sense::hover());
    for (cell, (name, _)) in cells(head).into_iter().zip(COLS) {
        ui.painter_at(cell).text(
            cell.left_center(),
            egui::Align2::LEFT_CENTER,
            name,
            small.clone(),
            p.muted,
        );
    }
    ui.painter().hline(
        head.x_range(),
        head.bottom() + 2.0,
        Stroke::new(1.0, p.border),
    );
    ui.add_space(4.0);
    ui.spacing_mut().item_spacing.y = 1.0;

    let mut clicked = None;
    for (n, s) in pu.sessions.iter().enumerate() {
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 26.0), egui::Sense::click());
        let fill = if resp.hovered() {
            theme::mix(p.surface, p.accent, 0.10)
        } else if n % 2 == 0 {
            theme::mix(p.surface, p.raised, 0.7)
        } else {
            p.surface
        };
        ui.painter().rect_filled(rect, 5, fill);
        let c = cells(rect);
        let text = |cell: egui::Rect, s: String, f: &egui::FontId, color| {
            ui.painter_at(cell).text(
                cell.left_center(),
                egui::Align2::LEFT_CENTER,
                s,
                f.clone(),
                color,
            );
        };
        let t = s.tokens;
        text(c[0], when(s.start), &mono, p.text);
        text(c[1], duration(s), &mono, p.muted);
        let from_color = if s.agent == "sandbox" {
            p.teal
        } else {
            p.slate
        };
        text(c[2], agent_label(&s.agent), &font, from_color);
        let models = match s.models.as_slice() {
            [one] => short_model(one),
            [first, rest @ ..] => format!("{} +{}", short_model(first), rest.len()),
            [] => "?".into(),
        };
        text(c[3], models, &font, p.accent);
        text(c[4], s.calls.to_string(), &mono, p.text);
        text(c[5], count(t.input), &mono, p.text);
        text(c[6], count(t.cache_write), &mono, p.muted);
        text(c[7], count(t.cache_read), &mono, p.muted);
        text(c[8], count(t.output), &mono, p.text);
        let cost = if s.unpriced.len() == s.models.len() {
            "–".to_string()
        } else if s.unpriced.is_empty() {
            money(s.cost)
        } else {
            format!("{}+", money(s.cost))
        };
        text(c[9], cost, &mono, p.strong);
        let short = if s.agent_id {
            format!("Session {}", s.key.chars().take(8).collect::<String>())
        } else {
            format!("Session from {}", when(s.start))
        };
        let tip = format!(
            "{}\nModels: {}\n{} input · {} cache write · {} cache read · {} output\nClick to see its requests",
            if s.agent_id {
                format!("Session id {}", s.key)
            } else {
                "No session id from the agent: calls less than 30 min apart".to_string()
            },
            s.models.join(", "),
            t.input,
            t.cache_write,
            t.cache_read,
            t.output,
        );
        if resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tip)
            .clicked()
        {
            clicked = Some(SessionFilter {
                label: short,
                bases: s.bases.iter().cloned().collect(),
            });
        }
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_start_in_the_past() {
        let now = Utc::now();
        for i in 0..3 {
            assert!(since(i).unwrap() <= now);
        }
        assert!(since(1).unwrap() < since(0).unwrap() || since(0).unwrap() <= now);
        assert_eq!(since(3), None);
        assert_eq!(short_model("claude-haiku-4-5-20251001"), "claude-haiku-4-5");
        assert_eq!(short_model("gpt-5-mini"), "gpt-5-mini");
    }
}

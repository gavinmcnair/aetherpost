//! Rules and breakpoints: the dialog that lists them, and a window for each message held.

use std::collections::HashMap;

use eframe::egui::{self, Align, Layout, RichText, ScrollArea, Ui, Vec2};

use super::{App, style};
use crate::rules::{self, Action, Decision, Pause, Rule, Side};

pub struct RulesDialog {
    rules: Vec<Rule>,
    editing: Option<usize>,
}

/// What is typed into a breakpoint window
pub struct PauseEdit {
    method: String,
    path: String,
    status: String,
    headers: String,
    body: String,
    /// A body that is not text is passed on as it was
    text_body: bool,
}

const KINDS: [&str; 10] = [
    "Block",
    "Map local",
    "Map remote",
    "Host address",
    "Set header",
    "Remove header",
    "Replace in body",
    "Set status",
    "Throttle",
    "Breakpoint",
];

fn kind_index(action: &Action) -> usize {
    match action {
        Action::Block { .. } => 0,
        Action::MapLocal { .. } => 1,
        Action::MapRemote { .. } => 2,
        Action::Resolve { .. } => 3,
        Action::SetHeader { .. } => 4,
        Action::RemoveHeader { .. } => 5,
        Action::ReplaceBody { .. } => 6,
        Action::SetStatus { .. } => 7,
        Action::Throttle { .. } => 8,
        Action::Breakpoint { .. } => 9,
    }
}

fn new_action(kind: usize) -> Action {
    match kind {
        0 => Action::Block { status: 403 },
        1 => Action::MapLocal { file: String::new() },
        2 => Action::MapRemote { to: String::new() },
        3 => Action::Resolve { address: String::new() },
        4 => Action::SetHeader { on: Side::Request, name: String::new(), value: String::new() },
        5 => Action::RemoveHeader { on: Side::Request, name: String::new() },
        6 => Action::ReplaceBody { on: Side::Response, find: String::new(), replace: String::new() },
        7 => Action::SetStatus { status: 200 },
        8 => Action::Throttle { kbps: 64, latency_ms: 300 },
        _ => Action::Breakpoint { request: true, response: true },
    }
}

fn side(ui: &mut Ui, id: &str, on: &mut Side) {
    egui::ComboBox::from_id_salt(id).selected_text(if *on == Side::Request { "Request" } else { "Response" }).width(100.0).show_ui(ui, |ui| {
        ui.selectable_value(on, Side::Request, "Request");
        ui.selectable_value(on, Side::Response, "Response");
    });
}

fn text(ui: &mut Ui, value: &mut String, width: f32) {
    ui.add_sized([width, 22.0], egui::TextEdit::singleline(value).font(egui::TextStyle::Monospace));
}

fn action_fields(ui: &mut Ui, action: &mut Action) {
    match action {
        Action::Block { status } | Action::SetStatus { status } => {
            ui.label("Status");
            ui.add(egui::DragValue::new(status).range(100..=599));
        }
        Action::MapLocal { file } => {
            ui.label("File or folder");
            text(ui, file, 300.0);
        }
        Action::MapRemote { to } => {
            ui.label("Send to");
            text(ui, to, 300.0);
        }
        Action::Resolve { address } => {
            ui.label("Connect to");
            text(ui, address, 300.0);
        }
        Action::SetHeader { on, name, value } => {
            side(ui, "set side", on);
            text(ui, name, 140.0);
            text(ui, value, 200.0);
        }
        Action::RemoveHeader { on, name } => {
            side(ui, "remove side", on);
            text(ui, name, 200.0);
        }
        Action::ReplaceBody { on, find, replace } => {
            side(ui, "replace side", on);
            text(ui, find, 170.0);
            ui.label("with");
            text(ui, replace, 170.0);
        }
        Action::Throttle { kbps, latency_ms } => {
            ui.label("Speed");
            ui.add(egui::DragValue::new(kbps).range(1..=1_000_000).suffix(" kbit/s"));
            ui.label("Delay");
            ui.add(egui::DragValue::new(latency_ms).range(0..=60_000).suffix(" ms"));
        }
        Action::Breakpoint { request, response } => {
            ui.checkbox(request, "Request");
            ui.checkbox(response, "Response");
        }
    }
}

impl App {
    pub(super) fn rules_button(&mut self, ui: &mut Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        let active = self.engine.rules().iter().filter(|r| r.enabled).count();
        let label = if active > 0 { format!("Rules ({active})") } else { "Rules".to_string() };
        let button = egui::Button::new(RichText::new(&label).color(if active > 0 { p.text } else { p.muted }))
            .selected(active > 0)
            .corner_radius(15)
            .min_size(Vec2::new(0.0, 26.0));
        let response = ui.add(button).on_hover_text("Block, map, rewrite, slow down or stop traffic");
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
        if response.clicked() {
            self.open_rules(None);
        }
    }

    /// Opens the dialog, with this rule added for editing if there is one
    pub fn open_rules(&mut self, add: Option<Rule>) {
        self.fetch_rules();
        let mut rules = self.engine.rules();
        let editing = add.map(|rule| {
            rules.push(rule);
            rules.len() - 1
        });
        self.rules_dialog = Some(RulesDialog { rules, editing });
    }

    /// A rule that is in force at once, from a captured exchange
    pub fn add_rule(&mut self, rule: Rule) {
        self.fetch_rules();
        let mut rules = self.engine.rules();
        rules.push(rule);
        self.set_rules(rules);
    }

    /// With a background part, its rules are the ones to show and change
    pub(super) fn fetch_rules(&mut self) {
        let Some(a) = &self.attached else { return };
        match a.command(&serde_json::json!({"cmd": "get_rules"})) {
            Ok(answer) => match serde_json::from_value::<Vec<Rule>>(answer["rules"].clone()) {
                Ok(rules) => self.engine.set_rules(rules),
                Err(e) => self.problem = Some(format!("The rules could not be read: {e}")),
            },
            Err(e) => self.problem = Some(e),
        }
    }

    fn set_rules(&mut self, rules: Vec<Rule>) {
        if let Some(a) = &self.attached {
            // the background part keeps them; the window only shows them
            if let Err(e) = a.command(&serde_json::json!({"cmd": "set_rules", "rules": rules})) {
                self.problem = Some(e);
                return;
            }
            self.engine.set_rules(rules);
            return;
        }
        self.engine.set_rules(rules.clone());
        if self.persist {
            if let Err(e) = rules::save(&rules) {
                self.problem = Some(format!("Rules could not be saved: {e}"));
            }
        }
    }

    pub(super) fn rules_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.rules_dialog.take() else { return };
        let p = style::palette(ctx.style().visuals.dark_mode);
        let (mut accepted, mut keep) = (false, true);
        egui::Window::new("Rules").max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0))
            .collapsible(false)
            .resizable(true)
            .default_size([680.0, 520.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new("Rules").heading());
                ui.label(RichText::new("The first rule of a kind that matches is used. They apply to what passes through the proxy.").color(p.muted));
                ui.add_space(6.0);
                let mut remove = None;
                ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                    if dialog.rules.is_empty() {
                        ui.label(RichText::new("No rules yet.").color(p.muted));
                    }
                    for (i, rule) in dialog.rules.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut rule.enabled, "").on_hover_text("In force");
                            let name = if rule.name.trim().is_empty() { rule.summary() } else { format!("{}  {}", rule.name.trim(), rule.summary()) };
                            let selected = dialog.editing == Some(i);
                            if ui.selectable_label(selected, name).clicked() {
                                dialog.editing = Some(i);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("×").on_hover_text("Remove").clicked() {
                                    remove = Some(i);
                                }
                            });
                        });
                    }
                });
                if let Some(i) = remove {
                    dialog.rules.remove(i);
                    dialog.editing = None;
                }
                if ui.button("Add a rule").clicked() {
                    dialog.rules.push(Rule { enabled: false, ..Default::default() });
                    dialog.editing = Some(dialog.rules.len() - 1);
                }
                if let Some(rule) = dialog.editing.and_then(|i| dialog.rules.get_mut(i)) {
                    ui.separator();
                    style::section(ui, "Edit");
                    egui::Grid::new("rule fields").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("Name");
                        text(ui, &mut rule.name, 300.0);
                        ui.end_row();
                        ui.label("Method").on_hover_text("Empty: any");
                        text(ui, &mut rule.method, 100.0);
                        ui.end_row();
                        ui.label("Host").on_hover_text("Empty: any. * stands for any text: *.example.com");
                        text(ui, &mut rule.host, 300.0);
                        ui.end_row();
                        ui.label("Path").on_hover_text("Empty: any. Matched against the path and query: /api/*");
                        text(ui, &mut rule.path, 300.0);
                        ui.end_row();
                        ui.label("Then");
                        let mut kind = kind_index(&rule.action);
                        egui::ComboBox::from_id_salt("action kind").selected_text(KINDS[kind]).width(150.0).show_ui(ui, |ui| {
                            for (i, name) in KINDS.iter().enumerate() {
                                ui.selectable_value(&mut kind, i, *name);
                            }
                        });
                        if kind != kind_index(&rule.action) {
                            rule.action = new_action(kind);
                        }
                        ui.end_row();
                    });
                    ui.horizontal(|ui| action_fields(ui, &mut rule.action));
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(style::primary(ui, "OK")).clicked() {
                        accepted = true;
                        keep = false;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                });
            });
        if accepted {
            self.set_rules(dialog.rules.clone());
        }
        if keep {
            self.rules_dialog = Some(dialog);
        }
    }

    /// A window for every message held at a breakpoint
    pub(super) fn pause_windows(&mut self, ctx: &egui::Context) {
        let p = style::palette(ctx.style().visuals.dark_mode);
        let paused = self.engine.paused();
        let live: Vec<(u64, bool)> = paused.iter().map(|x| (x.id, x.side == Side::Response)).collect();
        self.pause_edits.retain(|k, _| live.contains(k));
        for pause in paused {
            let key = (pause.id, pause.side == Side::Response);
            let edit = self.pause_edits.entry(key).or_insert_with(|| PauseEdit {
                method: pause.method.clone(),
                path: pause.path.clone(),
                status: pause.status.to_string(),
                headers: rules::headers_text(&pause.headers),
                text_body: std::str::from_utf8(&pause.body).is_ok(),
                body: {
                    let shown = String::from_utf8_lossy(&pause.body).into_owned();
                    if rules::is_json(&pause.headers) { crate::content::pretty_json(&shown).unwrap_or(shown) } else { shown }
                },
            });
            let response = pause.side == Side::Response;
            let (mut execute, mut abort) = (false, false);
            egui::Window::new(format!("Breakpoint · {} · {}", if response { "Response" } else { "Request" }, pause.host)).max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0))
                .id(egui::Id::new(("breakpoint", key)))
                .collapsible(false)
                .default_size([560.0, 520.0])
                .show(ctx, |ui| {
                    ui.label(RichText::new(format!("Held by {}. The connection waits for you.", pause.rule)).color(p.warn));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if response {
                            ui.label("Status");
                            ui.add_sized([70.0, 22.0], egui::TextEdit::singleline(&mut edit.status));
                        } else {
                            text(ui, &mut edit.method, 80.0);
                            let width = ui.available_width() - 4.0;
                            text(ui, &mut edit.path, width);
                        }
                    });
                    style::section(ui, "Headers");
                    ui.add(egui::TextEdit::multiline(&mut edit.headers).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).desired_rows(6));
                    style::section(ui, "Body");
                    if edit.text_body {
                        ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            ui.add(egui::TextEdit::multiline(&mut edit.body).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).desired_rows(8));
                        });
                    } else {
                        ui.label(RichText::new("Not text: passed on as it is.").color(p.muted));
                    }
                    ui.add_space(6.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(style::primary(ui, "Execute")).clicked() {
                            execute = true;
                        }
                        if ui.button(RichText::new("Abort").color(p.bad)).clicked() {
                            abort = true;
                        }
                    });
                });
            if execute {
                let mut edited: Pause = pause.clone();
                edited.method = edit.method.trim().to_string();
                edited.path = edit.path.trim().to_string();
                edited.status = edit.status.trim().parse().unwrap_or(pause.status);
                edited.headers = rules::parse_headers(&edit.headers);
                if edit.text_body {
                    edited.body = edit.body.clone().into_bytes();
                }
                self.engine.decide(pause.id, pause.side, Decision::Continue(edited));
            } else if abort {
                self.engine.decide(pause.id, pause.side, Decision::Abort);
            }
        }
    }
}

pub type PauseEdits = HashMap<(u64, bool), PauseEdit>;

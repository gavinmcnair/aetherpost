//! The client half: collections and environments on the left, the editor in the middle, the
//! answer on the right.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Align, Layout, RichText, ScrollArea, Ui, Vec2};

use super::list::{size, time};
use super::{App, detail, style};
use crate::request::{Auth, Header, Request};
use crate::variables::Variables;
use crate::workspace::{Environment, Node};

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Capture,
    Requests,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Params,
    Headers,
    Body,
    Auth,
    Scripts,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResponseTab {
    Body,
    Headers,
    Tests,
}

/// What the scripts of the last send did
#[derive(Clone, Default)]
pub struct Report {
    tests: Vec<crate::script::TestResult>,
    logs: Vec<String>,
}

/// What comes back from a send in the background
pub struct Sent {
    exchange: Option<u64>,
    report: Report,
    error: Option<String>,
    /// The environment as the scripts left it
    variables: std::collections::BTreeMap<String, String>,
}

/// The request being edited
pub struct Editor {
    /// Its file, once it has one
    path: Option<PathBuf>,
    pub(super) request: Request,
    /// As last read from or written to its file, to tell whether it has changed
    saved: Request,
    tab: Tab,
    response_tab: ResponseTab,
    /// The last answer, in the list of exchanges
    last: Option<u64>,
    sending: bool,
    follow_redirects: bool,
    pub(super) error: Option<String>,
    report: Report,
    /// An open WebSocket or event stream, shown in place of the answer
    pub(super) live: Option<super::live::Live>,
    /// What happened when a token was asked for with the button
    oauth_note: Option<Result<String, String>>,
    oauth_busy: bool,
}

impl Editor {
    #[cfg(test)]
    pub fn request_mut(&mut self) -> &mut Request {
        &mut self.request
    }

    #[cfg(test)]
    pub fn live_lines(&self) -> Vec<super::live::Line> {
        self.live.as_ref().map(|l| l.lines()).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn live_say(&mut self, text: &str) {
        if let Some(l) = self.live.as_mut() {
            l.say(text);
        }
    }

    #[cfg(test)]
    pub fn request_ref(&self) -> &Request {
        &self.request
    }

    pub fn new(request: Request, path: Option<PathBuf>) -> Editor {
        Editor {
            path,
            saved: request.clone(),
            request,
            tab: Tab::Headers,
            response_tab: ResponseTab::Body,
            last: None,
            sending: false,
            follow_redirects: true,
            error: None,
            report: Report::default(),
            live: None,
            oauth_note: None,
            oauth_busy: false,
        }
    }

    pub fn dirty(&self) -> bool {
        self.request != self.saved
    }
}

pub enum PromptKind {
    Collection,
    Folder(PathBuf),
    Request(PathBuf),
    Environment,
}

pub struct Prompt {
    kind: PromptKind,
    text: String,
}

pub struct EnvDialog {
    name: String,
    /// Name, value, secret
    rows: Vec<(String, String, bool)>,
}

pub struct Requests {
    pub tree: Vec<Node>,
    pub environments: Vec<String>,
    pub environment: Option<String>,
    pub env: Environment,
    pub editor: Editor,
    pub prompt: Option<Prompt>,
    pub env_dialog: Option<EnvDialog>,
    /// Where a new request goes
    pub folder: Option<PathBuf>,
    pub sent: (Sender<Sent>, Receiver<Sent>),
    pub import: Option<super::runs::ImportDialog>,
    pub run: Option<super::runs::RunWindow>,
    pub token: (Sender<Result<String, String>>, Receiver<Result<String, String>>),
}

impl Requests {
    #[cfg(test)]
    pub fn editor_mut(&mut self) -> &mut Editor {
        &mut self.editor
    }

    #[cfg(test)]
    pub fn editor_mut_ref(&self) -> &Editor {
        &self.editor
    }

    #[cfg(test)]
    pub fn editor_ref_url(&self) -> &str {
        &self.editor.request.url
    }

    pub fn new() -> Requests {
        Requests {
            tree: Vec::new(),
            environments: Vec::new(),
            environment: None,
            env: Environment::default(),
            editor: Editor::new(Request::default(), None),
            prompt: None,
            env_dialog: None,
            folder: None,
            sent: channel(),
            import: None,
            run: None,
            token: channel(),
        }
    }
}

fn method_color(method: &str, p: &style::Palette) -> egui::Color32 {
    match method {
        "GET" => p.good,
        "POST" => p.accent,
        "DELETE" => p.bad,
        "PUT" | "PATCH" => p.warn,
        _ => p.muted,
    }
}

impl App {
    /// Reads the folders and environments again
    pub fn reload_workspace(&mut self) {
        self.requests.tree = self.workspace.tree();
        self.requests.environments = self.workspace.environments();
        if let Some(name) = self.requests.environment.clone() {
            match self.workspace.load_environment(&name) {
                Ok(env) => self.requests.env = env,
                Err(_) => {
                    self.requests.environment = None;
                    self.requests.env = Environment::default();
                }
            }
        }
    }

    pub fn select_environment(&mut self, name: Option<String>) {
        self.requests.environment = name.clone();
        self.requests.env = Environment::default();
        self.config.environment = name;
        self.save_config();
        self.reload_workspace();
    }

    /// Takes a captured exchange into the editor
    pub fn edit_exchange(&mut self, id: u64) {
        if let Some(e) = self.store.get(id) {
            self.requests.editor = Editor::new(Request::from_exchange(&e), None);
            self.mode = Mode::Requests;
        }
    }

    /// A request file from anywhere, not only the workspace
    pub fn open_request_file(&mut self, path: PathBuf) {
        match self.workspace.load_request(&path) {
            Ok(request) => self.requests.editor = Editor::new(request, Some(path)),
            Err(e) => self.problem = Some(format!("Cannot read {}: {e}", path.display())),
        }
    }

    fn open_request(&mut self, path: PathBuf) {
        // what was changed in a saved request is kept before another is shown
        if self.requests.editor.dirty() && self.requests.editor.path.is_some() {
            self.save_request();
        }
        match self.workspace.load_request(&path) {
            Ok(request) => {
                self.requests.folder = path.parent().map(PathBuf::from);
                self.requests.editor = Editor::new(request, Some(path));
            }
            Err(e) => self.problem = Some(format!("Cannot read {}: {e}", path.display())),
        }
    }

    pub fn save_request(&mut self) {
        let editor = &mut self.requests.editor;
        if editor.request.name.trim().is_empty() {
            editor.request.name = "Untitled".into();
        }
        let dir = match (&editor.path, &self.requests.folder) {
            (Some(p), _) => p.parent().map(PathBuf::from).unwrap_or_else(|| self.workspace.root.clone()),
            (None, Some(folder)) => folder.clone(),
            (None, None) => self.workspace.root.join("Requests"),
        };
        match self.workspace.save_request(&dir, editor.path.as_deref(), &editor.request) {
            Ok(path) => {
                editor.path = Some(path);
                editor.saved = editor.request.clone();
                self.problem = None;
                self.reload_workspace();
            }
            Err(e) => self.problem = Some(format!("Cannot save: {e}")),
        }
    }

    pub fn request_send(&mut self) {
        self.send_request();
    }

    fn send_request(&mut self) {
        if super::live::is_websocket(&self.requests.editor.request.url) {
            self.start_live(super::live::Kind::WebSocket);
            return;
        }
        let vars = Variables::new(self.requests.env.variables.clone());
        let editor = &mut self.requests.editor;
        // without a script the variables are known now, so a missing one is said at once
        if editor.request.pre_script.trim().is_empty() {
            if let Err(missing) = editor.request.resolve(&vars) {
                editor.error = Some(format!(
                    "Not sent: {} not set{}",
                    crate::request::describe_missing(&missing),
                    if self.requests.environment.is_none() { ". Choose an environment." } else { "" }
                ));
                return;
            }
        }
        editor.error = None;
        editor.sending = true;
        let request = editor.request.clone();
        let mut scope = crate::script::Scope { environment: self.requests.env.variables.clone(), ..Default::default() };
        let (store, tls, follow) = (self.store.clone(), self.tls.clone(), editor.follow_redirects);
        let (tx, ctx) = (self.requests.sent.0.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let (step, _) = crate::runner::step(&request, &mut scope, &tls, follow);
            let exchange = step.exchange.map(|e| store.add(e));
            let _ = tx.send(Sent { exchange, report: Report { tests: step.tests, logs: step.logs }, error: step.error, variables: scope.environment });
            ctx.request_repaint();
        });
    }

    /// Answers that have arrived
    pub fn collect_answers(&mut self) {
        while let Ok(note) = self.requests.token.1.try_recv() {
            self.requests.editor.oauth_busy = false;
            self.requests.editor.oauth_note = Some(note);
        }
        while let Ok(sent) = self.requests.sent.1.try_recv() {
            let editor = &mut self.requests.editor;
            editor.sending = false;
            if sent.exchange.is_some() {
                editor.last = sent.exchange;
            }
            // an exchange that has its own error says it itself
            editor.error = sent.error.filter(|_| sent.exchange.is_none_or(|id| self.store.get(id).is_none_or(|e| e.error.is_none())));
            if !sent.report.tests.is_empty() {
                editor.response_tab = ResponseTab::Tests;
            }
            editor.report = sent.report;
            // what the scripts set stays set for the next request
            if sent.variables != self.requests.env.variables {
                self.requests.env.variables = sent.variables;
            }
        }
    }

    pub fn requests_panels(&mut self, ctx: &egui::Context) {
        let p = style::palette(ctx.style().visuals.dark_mode);
        egui::SidePanel::left("collections")
            .default_width(250.0)
            .min_width(180.0)
            .frame(egui::Frame::new().fill(p.surface).inner_margin(egui::Margin::same(10)).stroke(egui::Stroke::new(1.0, p.line)))
            .show(ctx, |ui| self.sidebar(ui));
        egui::SidePanel::right("answer")
            .default_width((ctx.screen_rect().width() * 0.42).max(320.0))
            .min_width(280.0)
            .frame(egui::Frame::new().fill(p.base).inner_margin(egui::Margin::same(12)).stroke(egui::Stroke::new(1.0, p.line)))
            .show(ctx, |ui| self.answer(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(p.base).inner_margin(egui::Margin::same(12))).show(ctx, |ui| self.editor(ui));
        self.prompt_dialog(ctx);
        self.environment_dialog(ctx);
        self.import_dialog(ctx);
        self.run_window(ctx);
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        style::section(ui, "Environment");
        ui.horizontal(|ui| {
            let current = self.requests.environment.clone();
            let mut chosen = None;
            egui::ComboBox::from_id_salt("environment")
                .selected_text(current.clone().unwrap_or_else(|| "None".into()))
                .width(150.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(current.is_none(), "None").clicked() {
                        chosen = Some(None);
                    }
                    for name in &self.requests.environments {
                        if ui.selectable_label(current.as_deref() == Some(name), name).clicked() {
                            chosen = Some(Some(name.clone()));
                        }
                    }
                });
            if let Some(name) = chosen {
                self.select_environment(name);
            }
            if let Some(name) = current {
                if ui.small_button("Edit").clicked() {
                    self.open_environment(&name);
                }
            }
            if ui.small_button("+").on_hover_text("New environment").clicked() {
                self.requests.prompt = Some(Prompt { kind: PromptKind::Environment, text: String::new() });
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            style::section(ui, "Collections");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("+").on_hover_text("New collection").clicked() {
                    self.requests.prompt = Some(Prompt { kind: PromptKind::Collection, text: String::new() });
                }
                if ui.small_button("Import").on_hover_text("From curl, Postman or a HAR file").clicked() {
                    self.requests.import = Some(super::runs::ImportDialog::default());
                }
            });
        });
        let mut action: Option<Action> = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let tree = self.requests.tree.clone();
            if tree.is_empty() {
                ui.label(RichText::new("Make a collection with + to keep requests, or use Import.").color(p.muted));
            }
            let open = self.requests.editor.path.clone();
            for node in &tree {
                tree_node(ui, node, open.as_deref(), &p, &mut action);
            }
        });
        match action {
            Some(Action::Open(path)) => self.open_request(path),
            Some(Action::NewRequest(dir)) => self.requests.prompt = Some(Prompt { kind: PromptKind::Request(dir), text: String::new() }),
            Some(Action::NewFolder(dir)) => self.requests.prompt = Some(Prompt { kind: PromptKind::Folder(dir), text: String::new() }),
            Some(Action::Run(path)) => self.start_run(path),
            Some(Action::Delete(path)) => {
                if let Err(e) = self.workspace.delete(&path) {
                    self.problem = Some(format!("Cannot delete: {e}"));
                }
                if self.requests.editor.path.as_deref().is_some_and(|p| p.starts_with(&path)) {
                    self.requests.editor = Editor::new(Request::default(), None);
                }
                self.reload_workspace();
            }
            None => {}
        }
    }

    fn open_environment(&mut self, name: &str) {
        if let Ok(env) = self.workspace.load_environment(name) {
            let rows = env.variables.iter().map(|(k, v)| (k.clone(), v.clone(), env.secrets.contains(k))).collect();
            self.requests.env_dialog = Some(EnvDialog { name: name.to_string(), rows });
        }
    }

    fn prompt_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.requests.prompt.take() else { return };
        let title = match prompt.kind {
            PromptKind::Collection => "New collection",
            PromptKind::Folder(_) => "New folder",
            PromptKind::Request(_) => "New request",
            PromptKind::Environment => "New environment",
        };
        let (mut accepted, mut keep) = (false, true);
        egui::Window::new(title).max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0)).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(RichText::new(title).heading());
            ui.label(RichText::new("Name").color(style::palette(ui.visuals().dark_mode).muted));
            let field = ui.add(egui::TextEdit::singleline(&mut prompt.text).desired_width(300.0));
            field.request_focus();
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                accepted = true;
            }
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!prompt.text.trim().is_empty(), style::primary(ui, "OK")).clicked() {
                    accepted = true;
                }
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
            });
        });
        let name = prompt.text.trim().to_string();
        if accepted && !name.is_empty() {
            let result = match &prompt.kind {
                PromptKind::Collection => self.workspace.new_folder(&self.workspace.root.clone(), &name).map(|p| {
                    self.requests.folder = Some(p);
                }),
                PromptKind::Folder(parent) => self.workspace.new_folder(parent, &name).map(|_| ()),
                PromptKind::Request(dir) => {
                    let request = Request { name: name.clone(), ..Default::default() };
                    self.workspace.save_request(dir, None, &request).map(|path| {
                        self.requests.folder = Some(dir.clone());
                        self.requests.editor = Editor::new(request, Some(path));
                    })
                }
                PromptKind::Environment => self.workspace.save_environment(&name, &Environment::default()).map(|()| {
                    self.requests.environments = self.workspace.environments();
                    self.select_environment(Some(name.clone()));
                    self.open_environment(&name);
                }),
            };
            match result {
                Ok(()) => {
                    self.problem = None;
                    self.reload_workspace();
                }
                Err(e) => self.problem = Some(format!("Cannot make {name}: {e}")),
            }
            return;
        }
        if keep && !accepted {
            self.requests.prompt = Some(prompt);
        }
    }

    fn environment_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.requests.env_dialog.take() else { return };
        let p = style::palette(ctx.style().visuals.dark_mode);
        let (mut save, mut delete, mut keep) = (false, false, true);
        egui::Window::new(format!("Environment {}", dialog.name)).max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0))
            .id(egui::Id::new("environment dialog"))
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(RichText::new(format!("Environment {}", dialog.name)).heading());
                ui.label(RichText::new("Use a value in a request as {{name}}. A secret is kept out of the files, so that they can be shared.").color(p.muted));
                ui.add_space(6.0);
                let mut remove = None;
                egui::Grid::new("variables").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label(RichText::new("Name").small().color(p.muted));
                    ui.label(RichText::new("Value").small().color(p.muted));
                    ui.label(RichText::new("Secret").small().color(p.muted));
                    ui.end_row();
                    for (i, (name, value, secret)) in dialog.rows.iter_mut().enumerate() {
                        ui.add_sized([150.0, 22.0], egui::TextEdit::singleline(name).font(egui::TextStyle::Monospace));
                        ui.add_sized([260.0, 22.0], egui::TextEdit::singleline(value).password(*secret).font(egui::TextStyle::Monospace));
                        ui.checkbox(secret, "");
                        if ui.small_button("×").on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                        ui.end_row();
                    }
                });
                if let Some(i) = remove {
                    dialog.rows.remove(i);
                }
                if ui.button("Add a variable").clicked() {
                    dialog.rows.push((String::new(), String::new(), false));
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(style::primary(ui, "OK")).clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if ui.button(RichText::new("Delete environment").color(p.bad)).clicked() {
                            delete = true;
                        }
                    });
                });
            });
        if save {
            let mut env = Environment::default();
            for (name, value, secret) in &dialog.rows {
                let name = name.trim();
                if !name.is_empty() {
                    env.variables.insert(name.to_string(), value.clone());
                    if *secret {
                        env.secrets.push(name.to_string());
                    }
                }
            }
            if let Err(e) = self.workspace.save_environment(&dialog.name, &env) {
                self.problem = Some(format!("Cannot save the environment: {e}"));
            }
            self.reload_workspace();
        } else if delete {
            let _ = self.workspace.delete_environment(&dialog.name);
            self.select_environment(None);
        } else if keep {
            self.requests.env_dialog = Some(dialog);
        }
    }

    fn editor(&mut self, ui: &mut Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        let mut send = false;
        let mut listen = false;
        let mut save = false;
        let sending = self.requests.editor.sending;
        let dirty = self.requests.editor.dirty();
        let mut vars = Variables::new(self.requests.env.variables.clone());
        let vars_for_token = vars.clone();
        let mut get_token: Option<crate::oauth::OAuth2> = None;
        let editor = &mut self.requests.editor;
        ui.horizontal(|ui| {
            let name = ui.add(
                egui::TextEdit::singleline(&mut editor.request.name)
                    .font(egui::TextStyle::Heading)
                    .frame(false)
                    .desired_width(ui.available_width() - 100.0)
                    .hint_text("Name of the request"),
            );
            name.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Name of the request"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button = ui.add_enabled(dirty || editor.path.is_none(), egui::Button::new("Save")).on_hover_text("Ctrl+S");
                button.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Save"));
                save = button.clicked();
                if dirty {
                    ui.label(RichText::new("changed").small().color(p.muted));
                }
                ui.menu_button("Code", |ui| {
                    ui.label(RichText::new("Copy as").small().color(p.muted));
                    for (language, label) in crate::codegen::LANGUAGES {
                        if ui.button(label).clicked() {
                            // a variable that has no value stays as {{name}}: the code is still useful
                            for name in editor.request.resolve(&vars).err().into_iter().flatten() {
                                vars.set(&name, &format!("{{{{{name}}}}}"));
                            }
                            if let Some(code) = editor.request.resolve(&vars).ok().and_then(|r| crate::codegen::generate(language, &r)) {
                                ui.ctx().copy_text(code);
                            }
                            ui.close();
                        }
                    }
                });
                if !super::live::is_websocket(&editor.request.url) && ui.button("Listen").on_hover_text("Open the address as a stream of server-sent events").clicked() {
                    listen = true;
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("method").selected_text(RichText::new(&editor.request.method).strong().color(method_color(&editor.request.method, &p))).width(86.0).show_ui(ui, |ui| {
                for m in METHODS {
                    ui.selectable_value(&mut editor.request.method, m.to_string(), m);
                }
            });
            let websocket = super::live::is_websocket(&editor.request.url);
            let width = ui.available_width() - 112.0;
            let url = ui.add(egui::TextEdit::singleline(&mut editor.request.url).font(egui::TextStyle::Monospace).desired_width(width));
            url.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "URL"));
            if url.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                send = true;
            }
            let label = if sending { "Sending…" } else if websocket { "Connect" } else { "Send" };
            let button = egui::Button::new(RichText::new(label).color(p.on_accent).strong())
                .fill(p.accent)
                .corner_radius(8)
                .min_size(Vec2::new(96.0, 30.0));
            let response = ui.add_enabled(!sending, button).on_hover_text("Enter in the address, or Ctrl+Enter");
            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
            send |= response.clicked();
        });
        if let Some(error) = &editor.error {
            ui.label(RichText::new(format!("⚠ {error}")).color(p.warn));
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in [(Tab::Params, "Params"), (Tab::Headers, "Headers"), (Tab::Body, "Body"), (Tab::Auth, "Auth"), (Tab::Scripts, "Scripts")] {
                let count = match tab {
                    Tab::Params => crate::request::query_params(&editor.request.url).len(),
                    Tab::Headers => editor.request.headers.iter().filter(|h| h.enabled).count(),
                    Tab::Body => usize::from(!editor.request.body.is_empty()),
                    Tab::Auth => usize::from(!editor.request.auth.is_none()),
                    Tab::Scripts => usize::from(!editor.request.pre_script.trim().is_empty()) + usize::from(!editor.request.test_script.trim().is_empty()),
                };
                let text = if count > 0 && matches!(tab, Tab::Params | Tab::Headers | Tab::Scripts) { format!("{label} ({count})") } else { label.to_string() };
                ui.selectable_value(&mut editor.tab, tab, text);
            }
            ui.add_space(12.0);
            ui.checkbox(&mut editor.follow_redirects, "Follow redirects");
        });
        ui.separator();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match editor.tab {
            Tab::Params => {
                // the address is the one place the query lives: the table reads and writes it
                let mut params = crate::request::query_params(&editor.request.url);
                let (mut remove, mut changed) = (None, false);
                let room = (ui.available_width() - 50.0).max(200.0);
                egui::Grid::new("request params").num_columns(3).spacing([8.0, 6.0]).show(ui, |ui| {
                    for (i, (name, value)) in params.iter_mut().enumerate() {
                        changed |= ui.add_sized([room * 0.33, 22.0], egui::TextEdit::singleline(name).font(egui::TextStyle::Monospace)).changed();
                        changed |= ui.add_sized([room * 0.67, 22.0], egui::TextEdit::singleline(value).font(egui::TextStyle::Monospace)).changed();
                        if ui.small_button("×").on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                        ui.end_row();
                    }
                });
                if let Some(i) = remove {
                    params.remove(i);
                    changed = true;
                }
                if ui.button("Add a parameter").clicked() {
                    params.push(("name".into(), String::new()));
                    changed = true;
                }
                if changed {
                    editor.request.url = crate::request::with_query(&editor.request.url, &params);
                }
                ui.label(RichText::new("These are the part of the address after ?. Edit either.").small().color(p.muted));
            }
            Tab::Headers => {
                let mut remove = None;
                // the fields share the width: a third for the name, the rest for the value
                let room = (ui.available_width() - 90.0).max(200.0);
                egui::Grid::new("request headers").num_columns(4).spacing([8.0, 6.0]).show(ui, |ui| {
                    for (i, h) in editor.request.headers.iter_mut().enumerate() {
                        ui.checkbox(&mut h.enabled, "").on_hover_text("Send this header");
                        ui.add_sized([room * 0.33, 22.0], egui::TextEdit::singleline(&mut h.name).font(egui::TextStyle::Monospace));
                        ui.add_sized([room * 0.67, 22.0], egui::TextEdit::singleline(&mut h.value).font(egui::TextStyle::Monospace));
                        if ui.small_button("×").on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                        ui.end_row();
                    }
                });
                if let Some(i) = remove {
                    editor.request.headers.remove(i);
                }
                if ui.button("Add a header").clicked() {
                    editor.request.headers.push(Header { name: String::new(), value: String::new(), enabled: true });
                }
            }
            Tab::Body => {
                use crate::request::{BodyMode, GraphQl, Part};
                let form = editor.request.body_mode == BodyMode::Raw && crate::request::is_form(&editor.request.headers);
                let mode = editor.request.body_mode;
                let drop_type = |headers: &mut Vec<Header>| headers.retain(|h| !h.name.eq_ignore_ascii_case("content-type"));
                ui.horizontal(|ui| {
                    if ui.selectable_label(mode == BodyMode::Raw && !form, "Raw").clicked() && (form || mode != BodyMode::Raw) {
                        if form {
                            drop_type(&mut editor.request.headers);
                        }
                        editor.request.body_mode = BodyMode::Raw;
                    }
                    if ui.selectable_label(form, "Form").on_hover_text("name=value pairs, sent as application/x-www-form-urlencoded").clicked() && !form {
                        editor.request.body_mode = BodyMode::Raw;
                        drop_type(&mut editor.request.headers);
                        editor.request.headers.push(Header { name: "Content-Type".into(), value: "application/x-www-form-urlencoded".into(), enabled: true });
                    }
                    if ui.selectable_label(mode == BodyMode::Multipart, "Multipart").on_hover_text("Fields and files, sent as multipart/form-data").clicked() && mode != BodyMode::Multipart {
                        editor.request.body_mode = BodyMode::Multipart;
                        if editor.request.multipart.is_empty() {
                            editor.request.multipart.push(Part { name: "name".into(), enabled: true, ..Default::default() });
                        }
                    }
                    if ui.selectable_label(mode == BodyMode::GraphQl, "GraphQL").on_hover_text("A query and its variables, sent as JSON").clicked() && mode != BodyMode::GraphQl {
                        editor.request.body_mode = BodyMode::GraphQl;
                        editor.request.graphql.get_or_insert_with(GraphQl::default);
                        if editor.request.method == "GET" {
                            editor.request.method = "POST".into();
                        }
                    }
                });
                if mode == BodyMode::Multipart {
                    let (mut remove, room) = (None, (ui.available_width() - 130.0).max(260.0));
                    egui::Grid::new("request multipart").num_columns(5).spacing([8.0, 6.0]).show(ui, |ui| {
                        for (i, part) in editor.request.multipart.iter_mut().enumerate() {
                            ui.checkbox(&mut part.enabled, "").on_hover_text("Send this field");
                            ui.add_sized([room * 0.25, 22.0], egui::TextEdit::singleline(&mut part.name).font(egui::TextStyle::Monospace).hint_text("name"));
                            if part.file.is_empty() {
                                ui.add_sized([room * 0.5, 22.0], egui::TextEdit::singleline(&mut part.value).font(egui::TextStyle::Monospace).hint_text("text"));
                            } else {
                                ui.add_sized([room * 0.5, 22.0], egui::TextEdit::singleline(&mut part.file).font(egui::TextStyle::Monospace).hint_text("/path/to/file"));
                            }
                            let is_file = !part.file.is_empty();
                            if ui.selectable_label(is_file, "File").on_hover_text("Send a file, read when the request is sent").clicked() {
                                if is_file {
                                    part.file.clear();
                                } else {
                                    part.file = "~/".into();
                                    part.value.clear();
                                }
                            }
                            if ui.small_button("×").on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
                    if let Some(i) = remove {
                        editor.request.multipart.remove(i);
                    }
                    if ui.button("Add a field").clicked() {
                        editor.request.multipart.push(Part { name: String::new(), enabled: true, ..Default::default() });
                    }
                } else if mode == BodyMode::GraphQl {
                    let g = editor.request.graphql.get_or_insert_with(GraphQl::default);
                    ui.label(RichText::new("Query").strong());
                    ui.add(egui::TextEdit::multiline(&mut g.query).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).desired_rows(10).hint_text("{ viewer { login } }").code_editor());
                    ui.label(RichText::new("Variables (JSON)").strong());
                    ui.add(egui::TextEdit::multiline(&mut g.variables).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).desired_rows(4).hint_text("{\"id\": 1}").code_editor());
                    ui.horizontal(|ui| {
                        ui.label("Operation name");
                        ui.add(egui::TextEdit::singleline(&mut g.operation).font(egui::TextStyle::Monospace).desired_width(160.0));
                    });
                } else if form {
                    // the pairs are the body, written with the escapes a form needs
                    let mut pairs: Vec<(String, String)> = editor.request.body.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').map_or((crate::request::form_decode(p), String::new()), |(n, v)| (crate::request::form_decode(n), crate::request::form_decode(v)))).collect();
                    let (mut remove, mut changed) = (None, false);
                    let room = (ui.available_width() - 50.0).max(200.0);
                    egui::Grid::new("request form").num_columns(3).spacing([8.0, 6.0]).show(ui, |ui| {
                        for (i, (name, value)) in pairs.iter_mut().enumerate() {
                            changed |= ui.add_sized([room * 0.33, 22.0], egui::TextEdit::singleline(name).font(egui::TextStyle::Monospace)).changed();
                            changed |= ui.add_sized([room * 0.67, 22.0], egui::TextEdit::singleline(value).font(egui::TextStyle::Monospace)).changed();
                            if ui.small_button("×").on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
                    if let Some(i) = remove {
                        pairs.remove(i);
                        changed = true;
                    }
                    if ui.button("Add a field").clicked() {
                        pairs.push(("name".into(), String::new()));
                        changed = true;
                    }
                    if changed {
                        editor.request.body = pairs.iter().map(|(n, v)| format!("{}={}", crate::request::form_encode(n), crate::request::form_encode(v))).collect::<Vec<_>>().join("&");
                    }
                } else {
                    ui.add(
                        egui::TextEdit::multiline(&mut editor.request.body)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .desired_rows(14)
                            .code_editor(),
                    );
                    if !editor.request.body.is_empty() && ui.small_button("Lay out JSON").clicked() {
                        if let Some(pretty) = crate::content::pretty_json(&editor.request.body) {
                            editor.request.body = pretty;
                        }
                    }
                }
            }
            Tab::Scripts => {
                ui.label(RichText::new("Before the request is sent").strong());
                ui.add(
                    egui::TextEdit::multiline(&mut editor.request.pre_script)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .desired_rows(6)
                        .hint_text("pm.environment.set(\"stamp\", Date.now());")
                        .code_editor(),
                );
                ui.add_space(8.0);
                ui.label(RichText::new("After the answer arrives: tests").strong());
                ui.add(
                    egui::TextEdit::multiline(&mut editor.request.test_script)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .desired_rows(8)
                        .hint_text("pm.test(\"is ok\", () => pm.response.to.have.status(200));")
                        .code_editor(),
                );
                ui.label(RichText::new("JavaScript with pm.environment, pm.variables, pm.request, pm.response, pm.test, pm.expect and pm.sendRequest. A script cannot reach files or programs.").small().color(p.muted));
            }
            Tab::Auth => {
                let kind = match editor.request.auth {
                    Auth::None => "None",
                    Auth::Basic { .. } => "Basic",
                    Auth::Bearer { .. } => "Bearer token",
                    Auth::OAuth2(_) => "OAuth 2.0",
                };
                egui::ComboBox::from_id_salt("auth").selected_text(kind).show_ui(ui, |ui| {
                    if ui.selectable_label(kind == "None", "None").clicked() {
                        editor.request.auth = Auth::None;
                    }
                    if ui.selectable_label(kind == "Basic", "Basic").clicked() && kind != "Basic" {
                        editor.request.auth = Auth::Basic { user: String::new(), password: String::new() };
                    }
                    if ui.selectable_label(kind == "Bearer token", "Bearer token").clicked() && kind != "Bearer token" {
                        editor.request.auth = Auth::Bearer { token: String::new() };
                    }
                    if ui.selectable_label(kind == "OAuth 2.0", "OAuth 2.0").clicked() && kind != "OAuth 2.0" {
                        editor.request.auth = Auth::OAuth2(Default::default());
                    }
                });
                match &mut editor.request.auth {
                    Auth::None => {}
                    Auth::Basic { user, password } => {
                        egui::Grid::new("basic").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                            ui.label("User");
                            ui.add(egui::TextEdit::singleline(user).desired_width(260.0));
                            ui.end_row();
                            ui.label("Password");
                            ui.add(egui::TextEdit::singleline(password).password(true).desired_width(260.0));
                            ui.end_row();
                        });
                    }
                    Auth::Bearer { token } => {
                        ui.add(egui::TextEdit::singleline(token).font(egui::TextStyle::Monospace).desired_width(420.0));
                    }
                    Auth::OAuth2(cfg) => {
                        egui::Grid::new("oauth").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                            ui.label("Grant");
                            egui::ComboBox::from_id_salt("grant").selected_text(cfg.grant.label()).show_ui(ui, |ui| {
                                for (g, label) in crate::oauth::Grant::ALL {
                                    ui.selectable_value(&mut cfg.grant, g, label);
                                }
                            });
                            ui.end_row();
                            let field = |ui: &mut Ui, label: &str, value: &mut String, secret: bool| {
                                ui.label(label);
                                ui.add(egui::TextEdit::singleline(value).password(secret).font(egui::TextStyle::Monospace).desired_width(340.0));
                                ui.end_row();
                            };
                            field(ui, "Token URL", &mut cfg.token_url, false);
                            if cfg.grant == crate::oauth::Grant::AuthorizationCode {
                                field(ui, "Authorization URL", &mut cfg.auth_url, false);
                            }
                            field(ui, "Client ID", &mut cfg.client_id, false);
                            field(ui, "Client secret", &mut cfg.client_secret, true);
                            field(ui, "Scope", &mut cfg.scope, false);
                            if cfg.grant == crate::oauth::Grant::Password {
                                field(ui, "Username", &mut cfg.username, false);
                                field(ui, "Password", &mut cfg.password, true);
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui.add_enabled(!editor.oauth_busy, egui::Button::new(if editor.oauth_busy { "Waiting…" } else { "Get token" })).on_hover_text("Ask for a token now. A token is also asked for when the request is sent.").clicked() {
                                get_token = Some(cfg.filled(&vars_for_token));
                            }
                            match &editor.oauth_note {
                                Some(Ok(done)) => drop(ui.label(RichText::new(done).color(p.good))),
                                Some(Err(why)) => drop(ui.label(RichText::new(why).color(p.warn))),
                                None => {}
                            }
                        });
                        if cfg.grant == crate::oauth::Grant::AuthorizationCode {
                            ui.label(RichText::new(format!("The browser comes back to {}: allow that address in the provider's settings.", cfg.redirect_uri())).small().color(p.muted));
                        }
                    }
                }
                ui.label(RichText::new("Put secrets in an environment and use {{name}}: the request is kept in a file, the environment's secrets are not.").small().color(p.muted));
            }
        });
        if send {
            self.send_request();
        }
        if listen {
            self.start_live(super::live::Kind::Events);
        }
        if let Some(cfg) = get_token {
            self.requests.editor.oauth_busy = true;
            self.requests.editor.oauth_note = None;
            let (tls, tx, ctx) = (self.tls.clone(), self.requests.token.0.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                let got = match cfg.grant {
                    crate::oauth::Grant::AuthorizationCode => crate::oauth::authorize(&cfg, &tls, &crate::oauth::open_browser, std::time::Duration::from_secs(300)),
                    _ => {
                        cfg.forget();
                        crate::oauth::token(&cfg, &tls)
                    }
                };
                let _ = tx.send(got.map(|t| format!("Got a token ({}…){}", t.access.chars().take(6).collect::<String>(), if t.refresh.is_some() { ", with a refresh token" } else { "" })));
                ctx.request_repaint();
            });
        }
        if save {
            self.save_request();
        }
    }

    fn answer(&mut self, ui: &mut Ui) {
        if self.live_panel(ui) {
            return;
        }
        let p = style::palette(ui.visuals().dark_mode);
        let editor = &mut self.requests.editor;
        let exchange = editor.last.and_then(|id| self.store.get(id));
        let Some(e) = exchange else {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() / 2.0 - 40.0).max(20.0));
                ui.add(egui::Image::new((self.icons.app.id(), Vec2::splat(48.0))));
                ui.add_space(6.0);
                ui.label(RichText::new(if editor.sending { "Waiting for the answer" } else { "Send the request to see the answer" }).size(15.0));
            });
            return;
        };
        ui.horizontal(|ui| {
            match e.status {
                Some(s) => detail::pill(ui, &format!("{s} {}", e.reason).trim().to_string(), if s >= 400 { p.bad } else { p.good }),
                None => detail::pill(ui, "no answer", p.bad),
            }
            ui.label(RichText::new([e.duration.map(time).unwrap_or_default(), size(e.response_body.len() as u64)].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" · ")).color(p.muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Copy as curl").clicked() {
                    ui.ctx().copy_text(e.curl());
                }
                if ui.button("Open").on_hover_text("In its own window, with the request").clicked() {
                    self.details.push(e.id);
                }
            });
        });
        if let Some(error) = &e.error {
            ui.label(RichText::new(format!("⚠ {error}")).color(p.warn));
        }
        if let Some(note) = &e.note {
            ui.label(RichText::new(note).small().color(p.muted));
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut editor.response_tab, ResponseTab::Body, "Body");
            ui.selectable_value(&mut editor.response_tab, ResponseTab::Headers, format!("Headers ({})", e.response_headers.len()));
            if !editor.report.tests.is_empty() || !editor.report.logs.is_empty() {
                let passed = editor.report.tests.iter().filter(|t| t.passed).count();
                ui.selectable_value(&mut editor.response_tab, ResponseTab::Tests, format!("Tests ({passed}/{})", editor.report.tests.len()));
            }
        });
        ui.separator();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match editor.response_tab {
            ResponseTab::Body => detail::body_block(ui, "answer body", &e.response_headers, &e.response_body, &e.url(), 2000.0),
            ResponseTab::Headers => detail::show_headers(ui, "answer headers", &e.response_headers),
            ResponseTab::Tests => {
                for t in &editor.report.tests {
                    ui.horizontal_wrapped(|ui| {
                        detail::pill(ui, if t.passed { "pass" } else { "fail" }, if t.passed { p.good } else { p.bad });
                        ui.label(&t.name);
                        if let Some(error) = &t.error {
                            ui.label(RichText::new(error).color(p.muted));
                        }
                    });
                }
                for line in &editor.report.logs {
                    ui.label(RichText::new(line).monospace().color(p.muted));
                }
            }
        });
    }

    pub(super) fn mode_toggle(&mut self, ui: &mut Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        for (mode, label) in [(Mode::Capture, "Capture"), (Mode::Requests, "Requests")] {
            let on = self.mode == mode;
            let button = egui::Button::new(RichText::new(label).color(if on { p.text } else { p.muted })).selected(on).corner_radius(15).min_size(Vec2::new(0.0, 26.0));
            let response = ui.add(button);
            response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, label));
            if response.clicked() {
                self.mode = mode;
            }
        }
    }
}

enum Action {
    Open(PathBuf),
    NewRequest(PathBuf),
    NewFolder(PathBuf),
    Delete(PathBuf),
    Run(PathBuf),
}

fn tree_node(ui: &mut Ui, node: &Node, open: Option<&std::path::Path>, p: &style::Palette, action: &mut Option<Action>) {
    match node {
        Node::Folder { name, path, children } => {
            let header = egui::CollapsingHeader::new(RichText::new(name).strong()).id_salt(path).default_open(true).show(ui, |ui| {
                for child in children {
                    tree_node(ui, child, open, p, action);
                }
            });
            header.header_response.context_menu(|ui| {
                if ui.button("Run all").on_hover_text("Send each request in order, with its scripts").clicked() {
                    *action = Some(Action::Run(path.clone()));
                    ui.close();
                }
                if ui.button("New request").clicked() {
                    *action = Some(Action::NewRequest(path.clone()));
                    ui.close();
                }
                if ui.button("New folder").clicked() {
                    *action = Some(Action::NewFolder(path.clone()));
                    ui.close();
                }
                if ui.button("Delete").clicked() {
                    *action = Some(Action::Delete(path.clone()));
                    ui.close();
                }
            });
        }
        Node::Request { name, path, method } => {
            let selected = open == Some(path.as_path());
            ui.horizontal(|ui| {
                ui.add_sized([46.0, 18.0], egui::Label::new(RichText::new(method).small().strong().color(method_color(method, p))));
                let response = ui.selectable_label(selected, name);
                if response.clicked() {
                    *action = Some(Action::Open(path.clone()));
                }
                response.context_menu(|ui| {
                    if ui.button("Delete").clicked() {
                        *action = Some(Action::Delete(path.clone()));
                        ui.close();
                    }
                });
            });
        }
    }
}

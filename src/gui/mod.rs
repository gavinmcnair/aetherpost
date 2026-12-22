//! The window: command bar, the live list, status bar, and a detail window for each exchange.

pub mod style;
mod detail;
mod https;
mod attach;
mod browser;
mod compare;
mod list;
mod live;
mod rules;
mod mocks;
mod requests;
mod runs;
mod settings;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use eframe::egui::{self, Align, Layout, Margin, RichText, Stroke, Vec2};

use crate::config::{self, Config};
use crate::exchange::{Exchange, Store};
use crate::rules::Engine;
use crate::tls::Tls;
use crate::workspace::Workspace;
use requests::{Mode, Requests};
use crate::filter::Filter;
use crate::proxy::Proxy;

pub const NAME: &str = "Aetherpost";
pub const DEFAULT_ADDRESS: &str = "127.0.0.1:8080";

/// What the command line asked for
#[derive(Default)]
pub struct Launch {
    pub address: Option<String>,
    /// Start listening at once
    pub start: bool,
    /// Open in Requests
    pub requests: bool,
    /// A request file to open
    pub open: Option<std::path::PathBuf>,
    /// Send the open request at once
    pub send: bool,
    /// Capture in this window even if the background part is running
    pub standalone: bool,
    /// Open a browser through the proxy at once
    pub browser: bool,
    /// Open the settings at once
    pub settings: bool,
}

pub fn run(launch: Launch) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("aetherpost")
            .with_title(NAME)
            .with_icon(style::window_icon())
            .with_inner_size([1100.0, 640.0])
            .with_min_inner_size([560.0, 300.0]),
        event_loop_builder: Some(Box::new(|builder| {
            use winit::platform::wayland::EventLoopBuilderExtWayland;
            builder.with_wayland();
        })),
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(NAME, options, Box::new(move |cc| {
        let mut config = Config::load();
        if let Some(address) = launch.address {
            config.listen = address;
        }
        let mut app = App::new(cc.egui_ctx.clone(), Store::default(), config);
        if !launch.standalone {
            app.attach();
        }
        // it all happens by itself: the capture starts, and the authority for HTTPS is made
        if !app.running() {
            app.start_stop();
        }
        app.settings_open = launch.settings;
        if launch.browser {
            app.open_browser(None);
        }
        if launch.requests || launch.open.is_some() {
            app.mode = Mode::Requests;
        }
        if let Some(path) = launch.open {
            app.open_request_file(path);
        }
        if launch.send {
            app.request_send();
        }
        Ok(Box::new(app))
    }))
}

/// What the status bar counts, found in the same pass as the filter
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Counts {
    pub total: usize,
    pub ok: usize,
    pub failed: usize,
    pub open: usize,
}

pub struct App {
    pub ctx: egui::Context,
    store: Store,
    proxy: Option<Proxy>,
    pub tls: Arc<Tls>,
    pub engine: Arc<Engine>,
    rules_dialog: Option<rules::RulesDialog>,
    mocks: mocks::State,
    pause_edits: rules::PauseEdits,
    repeat: Option<compare::RepeatDialog>,
    compares: Vec<compare::Compare>,
    config: Config,
    /// False in tests, which must not write the user's settings
    pub persist: bool,
    /// Set when a background part is running and the window shows its capture
    pub attached: Option<attach::Attach>,
    pub mode: Mode,
    pub workspace: Workspace,
    requests: Requests,
    /// The HTTPS settings dialog, while it is open
    https: Option<https::Dialog>,
    listen: String,
    filter_text: String,
    filter: Filter,
    /// Positions in the store of what the filter lets through
    visible: Vec<usize>,
    counts: Counts,
    cache_key: (u64, String),
    selected: Option<u64>,
    details: Vec<u64>,
    icons: style::Icons,
    /// Shown in the status bar, in place
    problem: Option<String>,
    theme: Receiver<bool>,
    focus_filter: bool,
    browsers: Vec<crate::browser::Browser>,
    browser_menu: bool,
    browser_long_press: bool,
    trust_answer: Arc<std::sync::Mutex<Option<String>>>,
    /// Browsers started from here, and still open
    launched: Vec<(&'static str, std::process::Child)>,
    settings_open: bool,
}

impl App {
    pub fn new(ctx: egui::Context, store: Store, config: Config) -> Self {
        ctx.set_fonts(style::fonts(""));
        style::apply(&ctx);
        // AETHERPOST_THEME=light or dark sets the theme, rather than the desktop's choice
        let pinned = std::env::var("AETHERPOST_THEME").ok().and_then(|t| match t.as_str() {
            "light" => Some(egui::Theme::Light),
            "dark" => Some(egui::Theme::Dark),
            _ => None,
        });
        ctx.set_theme(pinned.unwrap_or(egui::Theme::Dark));
        let (sender, theme) = channel();
        if pinned.is_none() {
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                if let Some(dark) = style::prefers_dark() {
                    let _ = sender.send(dark);
                    ctx.request_repaint();
                }
            });
        }
        let icons = style::Icons::load(&ctx);
        let mut app = App {
            ctx,
            store,
            proxy: None,
            attached: None,
            tls: Tls::new(Some(config::ca_dir()), config.https.clone()),
            engine: Arc::new(Engine::new(crate::rules::load())),
            rules_dialog: None,
            mocks: mocks::State::default(),
            pause_edits: Default::default(),
            repeat: None,
            compares: Vec::new(),
            listen: config.listen.clone(),
            persist: true,
            mode: Mode::Capture,
            workspace: Workspace::user(config.workspace.as_deref()),
            requests: Requests::new(),
            config,
            https: None,
            filter_text: String::new(),
            filter: Filter::parse(""),
            visible: Vec::new(),
            counts: Counts::default(),
            cache_key: (u64::MAX, String::new()),
            selected: None,
            details: Vec::new(),
            icons,
            problem: None,
            theme,
            focus_filter: false,
            browsers: crate::browser::installed(),
            browser_menu: false,
            browser_long_press: false,
            trust_answer: Default::default(),
            launched: Vec::new(),
            settings_open: false,
        };
        app.requests.environment = app.config.environment.clone();
        app.reload_workspace();
        app
    }

    /// Writes the settings, unless this is a test
    pub fn save_config(&mut self) {
        if self.persist {
            if let Err(e) = self.config.save() {
                self.problem = Some(format!("Settings could not be saved: {e}"));
            }
        }
    }

    pub fn running(&self) -> bool {
        match &self.attached {
            Some(a) => a.running(),
            None => self.proxy.is_some(),
        }
    }

    /// Shows the capture of the background part, if one is running
    pub fn attach(&mut self) -> bool {
        self.attach_at(crate::daemon::socket_path())
    }

    pub fn attach_at(&mut self, path: std::path::PathBuf) -> bool {
        self.attached = attach::Attach::connect(path, self.store.clone(), self.ctx.clone());
        self.fetch_rules();
        self.attached.is_some()
    }

    pub fn start_stop(&mut self) {
        if let Some(a) = &self.attached {
            let request = if a.running() { serde_json::json!({"cmd": "stop"}) } else { serde_json::json!({"cmd": "start", "listen": self.listen.trim()}) };
            self.problem = a.command(&request).err();
            return;
        }
        if self.proxy.take().is_some() {
            return;
        }
        if self.tls.policy().enabled {
            if let Err(e) = self.tls.ca() {
                self.problem = Some(format!("No certificate authority: {e}"));
                return;
            }
        }
        let wanted = self.listen.trim().to_string();
        let mut started = Proxy::start_full(&wanted, self.store.clone(), self.tls.clone(), self.engine.clone());
        let mut moved = false;
        if started.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) {
            // taken (by another Aetherpost, perhaps): any free port will do, and the rocket knows which
            if let Some((host, _)) = wanted.rsplit_once(':') {
                started = Proxy::start_full(&format!("{host}:0"), self.store.clone(), self.tls.clone(), self.engine.clone());
                moved = started.is_ok();
            }
        }
        match started {
            Ok(proxy) => {
                self.listen = proxy.addr().to_string();
                if !moved {
                    // a port taken for the moment is not the new setting
                    self.config.listen = self.listen.clone();
                    self.save_config();
                }
                self.problem = moved.then(|| format!("{wanted} was taken: listening on {} instead", self.listen));
                self.proxy = Some(proxy);
            }
            Err(e) => self.problem = Some(format!("Cannot listen on {}: {e}", self.listen.trim())),
        }
    }

    pub fn paused(&self) -> bool {
        match &self.attached {
            Some(a) => a.paused(),
            None => self.store.paused(),
        }
    }

    /// Pause keeps the traffic flowing and stops writing it down
    pub fn pause_resume(&mut self) {
        let on = !self.paused();
        match &self.attached {
            Some(a) => self.problem = a.command(&serde_json::json!({"cmd": "pause", "on": on})).err(),
            None => self.store.set_paused(on),
        }
    }

    /// Listens somewhere else
    pub fn relisten(&mut self) {
        if self.running() {
            self.start_stop();
        }
        self.start_stop();
    }

    pub fn clear(&mut self) {
        if let Some(a) = &self.attached {
            self.problem = a.command(&serde_json::json!({"cmd": "clear"})).err();
        }
        self.store.clear();
        self.selected = None;
        self.details.clear();
    }

    /// Finds what the filter lets through, when the exchanges or the filter have changed
    fn refresh(&mut self) {
        let key = (self.store.version(), self.filter_text.clone());
        if key == self.cache_key {
            return;
        }
        if key.1 != self.cache_key.1 {
            self.filter = Filter::parse(&key.1);
        }
        let (filter, mut counts) = (&self.filter, Counts::default());
        let mut visible = Vec::new();
        self.store.with(|items| {
            for (i, e) in items.iter().enumerate() {
                counts.total += 1;
                match () {
                    _ if e.open => counts.open += 1,
                    _ if e.failed() => counts.failed += 1,
                    _ => counts.ok += 1,
                }
                if filter.matches(e) {
                    visible.push(i);
                }
            }
        });
        self.visible = visible;
        self.counts = counts;
        self.cache_key = key;
    }

    fn command_bar(&mut self, ui: &mut egui::Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        ui.horizontal_centered(|ui| {
            ui.add(egui::Image::new((self.icons.app.id(), Vec2::splat(22.0))));
            ui.label(RichText::new(NAME).heading().strong());
            ui.add_space(10.0);
            self.mode_toggle(ui);
            ui.add_space(10.0);
            if self.mode == Mode::Capture {
            // the one main action: pause the writing down, or go on with it
            let (icon, text, fill) = match (self.running(), self.paused()) {
                (false, _) => (&self.icons.start, "Start", p.accent),
                (true, false) => (&self.icons.stop, "Pause", p.accent),
                (true, true) => (&self.icons.start, "Resume", p.warn),
            };
            let button = egui::Button::image_and_text(
                egui::Image::new((icon.id(), Vec2::splat(14.0))).tint(p.on_accent),
                RichText::new(text).color(p.on_accent).strong(),
            )
            .fill(fill)
            .corner_radius(8)
            .min_size(Vec2::new(96.0, 30.0));
            let response = ui.add(button).on_hover_text("Pause: traffic goes on, but is not listed. Resume: list it again.");
            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, text));
            if response.clicked() {
                if self.running() {
                    self.pause_resume();
                } else {
                    self.start_stop();
                }
            }
            self.browser_button(ui);
            self.rules_button(ui);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.https_toggle(ui);
                ui.add_space(4.0);
                let clear = ui
                    .add_enabled(!self.store.is_empty(), egui::Button::image(egui::Image::new((self.icons.clear.id(), Vec2::splat(16.0))).tint(p.muted)))
                    .on_hover_text("Clear the list (Ctrl+K)");
                clear.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Clear"));
                if clear.clicked() {
                    self.clear();
                }
                ui.add_space(4.0);
                let field = ui
                    .add(egui::TextEdit::singleline(&mut self.filter_text).desired_width(230.0).hint_text("Filter  (Ctrl+L)").id(egui::Id::new("filter")))
                    .on_hover_text("Words match anywhere. Exact: host:  method:  status:404 or 4xx  type:json  has:error");
                field.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Filter"));
                if self.focus_filter {
                    field.request_focus();
                    self.focus_filter = false;
                }
                if !self.filter_text.is_empty() && ui.small_button("×").on_hover_text("Clear the filter").clicked() {
                    self.filter_text.clear();
                }
            });
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        if self.mode == Mode::Requests {
            ui.horizontal_centered(|ui| match &self.problem {
                Some(problem) => ui.label(RichText::new(problem).color(p.bad)),
                None => ui.label(RichText::new(self.workspace.root.display().to_string()).color(p.muted)),
            });
            return;
        }
        let counts = self.counts;
        ui.horizontal_centered(|ui| {
            // the right side is laid out first, so that it always fits
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.filter_text.is_empty() {
                    ui.label(RichText::new(format!("{} of {} shown", self.visible.len(), counts.total)).color(p.muted));
                }
                // the left side, cut off first when room runs out
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.set_clip_rect(ui.max_rect());
                    if let Some(problem) = &self.problem {
                        ui.label(RichText::new(problem).color(p.bad));
                        return;
                    }
                    // where it listens, first: the thing to point a program at
                    if let Some(a) = &self.attached {
                        if !a.reachable() {
                            ui.label(RichText::new("The background part is not answering").color(p.warn));
                        } else if a.running() {
                            ui.label(RichText::new(format!("Background part is listening on {}", a.listen())).color(p.good));
                        } else {
                            ui.label(RichText::new("Background part, not capturing").color(p.muted));
                        }
                        ui.add_space(10.0);
                    } else if let Some(proxy) = &self.proxy {
                        ui.label(RichText::new(format!("Listening on {}", proxy.addr())).color(p.good));
                        ui.add_space(10.0);
                    }
                    let mut count = |ui: &mut egui::Ui, n: usize, word: &str, color: egui::Color32, filter: Option<&str>| {
                        if n == 0 {
                            return;
                        }
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.0, color);
                        let label = ui.add(egui::Label::new(format!("{n} {word}")).sense(egui::Sense::click()));
                        label.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{n} {word}")));
                        if let (true, Some(filter)) = (label.clicked(), filter) {
                            self.filter_text = filter.into();
                        }
                        ui.add_space(6.0);
                    };
                    count(ui, counts.ok, "ok", p.good, Some("status:2xx"));
                    count(ui, counts.failed, "failed", p.bad, Some("has:error"));
                    count(ui, counts.open, "waiting", p.warn, None);
                });
            });
        });
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let typing = ctx.wants_keyboard_input();
        let (clear, filter, escape, up, down) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::K),
                i.modifiers.command && i.key_pressed(egui::Key::L),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
            )
        });
        let (save, send, capture, requests) = ctx.input(|i| {
            let c = i.modifiers.command;
            (c && i.key_pressed(egui::Key::S), c && i.key_pressed(egui::Key::Enter), c && i.key_pressed(egui::Key::Num1), c && i.key_pressed(egui::Key::Num2))
        });
        if capture {
            self.mode = Mode::Capture;
        }
        if requests {
            self.mode = Mode::Requests;
        }
        if self.mode == Mode::Requests && save {
            self.save_request();
        }
        if self.mode == Mode::Requests && send {
            self.request_send();
        }
        if escape && self.mode == Mode::Requests && (self.requests.prompt.take().is_some() || self.requests.env_dialog.take().is_some()) {
            return;
        }
        if clear && self.mode == Mode::Capture {
            self.clear();
        }
        if filter {
            self.focus_filter = true;
        }
        if escape && self.https.is_some() {
            self.https = None;
        } else if escape {
            // each Esc takes away one thing: a window, then the filter, then the pane
            if self.details.pop().is_none() {
                if !self.filter_text.is_empty() {
                    self.filter_text.clear();
                } else {
                    self.selected = None;
                }
            }
        }
        if typing {
            return;
        }
        if up || down {
            let position = self.selected.and_then(|id| {
                let items = self.visible.iter().map(|&i| self.store.with(|e| e[i].id));
                items.enumerate().find(|(_, x)| *x == id).map(|(n, _)| n)
            });
            let next = match (position, up) {
                (None, _) => Some(self.visible.len().saturating_sub(1)),
                (Some(n), true) => n.checked_sub(1),
                (Some(n), false) => Some(n + 1).filter(|n| *n < self.visible.len()),
            };
            if let Some(n) = next.filter(|n| *n < self.visible.len()) {
                self.selected = Some(self.store.with(|e| e[self.visible[n]].id));
            }
        }
    }

    pub fn open(&mut self, id: u64) {
        self.selected = Some(id);
        if !self.details.contains(&id) {
            self.details.push(id);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frame(ctx);
    }
}

impl App {
    pub fn frame(&mut self, ctx: &egui::Context) {
        if let Ok(dark) = self.theme.try_recv() {
            ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
        }
        self.keys(ctx);
        if let Some(text) = self.trust_answer.lock().unwrap().take() {
            self.problem = Some(text);
        }
        self.collect_answers();
        if let Some(id) = ctx.data_mut(|d| d.remove_temp::<u64>(egui::Id::new("edit exchange"))) {
            self.edit_exchange(id);
        }
        self.tool_requests(ctx);
        self.refresh();
        let p = style::palette(ctx.style().visuals.dark_mode);

        egui::TopBottomPanel::top("command bar")
            .frame(egui::Frame::new().fill(p.surface).inner_margin(Margin::symmetric(12, 9)).stroke(Stroke::new(1.0, p.line)))
            .show(ctx, |ui| self.command_bar(ui));
        egui::TopBottomPanel::bottom("status bar")
            .frame(egui::Frame::new().fill(p.surface).inner_margin(Margin::symmetric(10, 4)).stroke(Stroke::new(1.0, p.line)))
            .show(ctx, |ui| self.status_bar(ui));
        match self.mode {
            Mode::Capture => {
                // the selected exchange, beside the list: its headers and body
                if let Some(e) = self.selected.and_then(|id| self.store.get(id)) {
                    egui::SidePanel::right("detail pane")
                        .resizable(true)
                        .default_width((ctx.screen_rect().width() * 0.36).clamp(320.0, 560.0))
                        .min_width(260.0)
                        .frame(egui::Frame::new().fill(p.base).inner_margin(Margin::symmetric(12, 8)).stroke(Stroke::new(1.0, p.line)))
                        .show(ctx, |ui| {
                            let mut close = false;
                            detail::contents(ui, &e, Some(&mut close));
                            if close {
                                self.selected = None;
                            }
                        });
                }
                egui::CentralPanel::default().frame(egui::Frame::new().fill(p.base)).show(ctx, |ui| self.list(ui));
                self.https_dialog(ctx);
                self.rules_dialog(ctx);
                self.mock_dialog(ctx);
                self.repeat_dialog(ctx);
                self.compare_windows(ctx);
            }
            Mode::Requests => self.requests_panels(ctx),
        }

        self.settings_dialog(ctx);
        self.pause_windows(ctx);
        let mut open = std::mem::take(&mut self.details);
        open.retain(|&id| detail::window(ctx, &self.store, id));
        // windows opened while drawing these are kept
        let added: Vec<u64> = self.details.drain(..).filter(|id| !open.contains(id)).collect();
        open.extend(added);
        self.details = open;

        if self.running() || self.store.version() != self.cache_key.0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

impl App {
    /// What the context menus of the list asked for
    fn tool_requests(&mut self, ctx: &egui::Context) {
        let take = |name: &str| ctx.data_mut(|d| d.remove_temp::<(u64, u64)>(egui::Id::new(name)));
        if let Some((id, _)) = take("repeat") {
            self.repeat_exchange(id, 1, 1, 0);
        }
        if let Some((id, _)) = take("repeat many") {
            self.open_repeat(id);
        }
        if let Some((a, b)) = take("compare") {
            self.compare(a, b);
        }
        if let Some((id, what)) = take("rule for") {
            if let Some(e) = self.store.get(id) {
                let mut rule = crate::rules::Rule { host: e.host.clone(), ..Default::default() };
                match what {
                    0 => {
                        rule.name = format!("Breakpoint on {}", e.host);
                        self.add_rule(rule);
                    }
                    1 => {
                        rule.name = format!("Block {}", e.host);
                        rule.action = crate::rules::Action::Block { status: 403 };
                        self.add_rule(rule);
                    }
                    _ => {
                        rule.method = e.method.clone();
                        rule.path = e.path.split('?').next().unwrap_or("").to_string();
                        self.open_rules(Some(rule));
                    }
                }
            }
        }
    }
}

/// The text of an exchange as a person would paste it into a ticket
pub fn report(e: &Exchange) -> String {
    detail::report(e)
}

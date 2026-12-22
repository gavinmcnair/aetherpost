//! The mock server: a button in the command bar and a dialog for its address and routes.

use super::egui::{self, Align, Layout, RichText, Vec2};
use super::{App, style};
use crate::mock::{self, Mock, Route};

pub struct State {
    open: bool,
    address: String,
    /// Routes as TOML, an OpenAPI description (JSON), or the path of a file with one of them
    text: String,
    message: Option<Result<String, String>>,
    server: Option<Mock>,
}

impl Default for State {
    fn default() -> Self {
        State { open: false, address: "127.0.0.1:8081".into(), text: String::new(), message: None, server: None }
    }
}

impl State {
    #[cfg(test)]
    pub fn open_with(&mut self, text: &str) {
        self.open = true;
        self.text = text.into();
        self.address = "127.0.0.1:0".into();
    }

    #[cfg(test)]
    pub fn addr(&self) -> Option<std::net::SocketAddr> {
        self.server.as_ref().map(Mock::addr)
    }
}

/// The routes in what was typed or given: a file, an OpenAPI description, or routes in TOML
fn routes(text: &str) -> Result<Vec<Route>, String> {
    let given = text.trim();
    let source = match std::fs::read_to_string(given) {
        Ok(file) if !given.contains('\n') => file,
        _ => given.to_string(),
    };
    let found = if source.trim_start().starts_with('{') { mock::from_openapi(&source) } else { mock::from_toml(&source) }?;
    if found.is_empty() {
        return Err("There are no routes in this".into());
    }
    Ok(found)
}

impl App {
    /// The entry of the ☰ menu
    pub(super) fn mock_menu_item(&mut self, ui: &mut egui::Ui) {
        let label = match &self.mocks.server {
            Some(m) => format!("Mock server… (on {})", m.addr()),
            None => "Mock server…".to_string(),
        };
        if ui.button(label).on_hover_text("Answer requests with canned responses, from routes or an OpenAPI description").clicked() {
            self.mocks.open = true;
            ui.close();
        }
    }

    pub(super) fn mock_dialog(&mut self, ctx: &egui::Context) {
        if !self.mocks.open {
            return;
        }
        let p = style::palette(ctx.style().visuals.dark_mode);
        let (mut toggle, mut close) = (false, false);
        let running = self.mocks.server.is_some();
        let state = &mut self.mocks;
        egui::Window::new("Mock server").max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0)).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(RichText::new("Mock server").heading());
            ui.label(RichText::new("Answers with the routes below. Every request it gets is in the list.").color(p.muted));
            ui.horizontal(|ui| {
                ui.label("Listen on");
                ui.add_enabled(!running, egui::TextEdit::singleline(&mut state.address).font(egui::TextStyle::Monospace).desired_width(170.0));
            });
            ui.label(RichText::new("Routes: TOML, an OpenAPI description (JSON), or a file's path").color(p.muted));
            ui.add_enabled(
                !running,
                egui::TextEdit::multiline(&mut state.text)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(460.0)
                    .desired_rows(10)
                    .hint_text("[[route]]\nmethod = \"GET\"\npath = \"/users/{id}\"\nbody = '{\"id\": \"{{id}}\"}'"),
            );
            match &state.message {
                Some(Ok(done)) => drop(ui.label(RichText::new(done).color(p.good))),
                Some(Err(why)) => drop(ui.label(RichText::new(why).color(p.warn))),
                None => {}
            }
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, fill) = if running { ("Stop", p.bad) } else { ("Start", p.accent) };
                let button = egui::Button::new(RichText::new(text).color(p.on_accent).strong()).fill(fill).corner_radius(8).min_size(Vec2::new(96.0, 30.0));
                if ui.add_enabled(running || !state.text.trim().is_empty(), button).clicked() {
                    toggle = true;
                }
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });
        if toggle {
            if let Some(server) = self.mocks.server.take() {
                server.stop();
                self.mocks.message = Some(Ok("Stopped.".into()));
            } else {
                self.mocks.message = Some(match routes(&self.mocks.text).and_then(|r| {
                    let count = r.len();
                    Mock::start(self.mocks.address.trim(), r, self.store.clone()).map(|m| (m, count)).map_err(|e| format!("Cannot listen on {}: {e}", self.mocks.address))
                }) {
                    Ok((server, count)) => {
                        let said = format!("Answering {count} route{} at http://{}", if count == 1 { "" } else { "s" }, server.addr());
                        self.mocks.server = Some(server);
                        Ok(said)
                    }
                    Err(e) => Err(e),
                });
            }
        }
        if close {
            self.mocks.open = false;
        }
    }
}

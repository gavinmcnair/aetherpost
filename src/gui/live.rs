//! WebSocket and event-stream connections: a log of what goes back and forth, in place of the
//! answer. A connection runs on a thread of its own and writes into the log.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::egui::{self, Align, Layout, RichText, ScrollArea};
use super::{App, detail, style};
use crate::request::Resolved;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    WebSocket,
    Events,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Sent,
    Received,
    Note,
    Problem,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub at: SystemTime,
    pub dir: Dir,
    pub text: String,
}

pub struct Live {
    pub kind: Kind,
    pub url: String,
    lines: Arc<Mutex<Vec<Line>>>,
    outgoing: Sender<String>,
    stop: Arc<AtomicBool>,
    /// Whether the thread is still connected
    alive: Arc<AtomicBool>,
    input: String,
}

impl Live {
    #[cfg(test)]
    pub fn lines(&self) -> Vec<Line> {
        self.lines.lock().map(|l| l.clone()).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn say(&mut self, text: &str) {
        let _ = self.outgoing.send(text.into());
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn push(lines: &Mutex<Vec<Line>>, ctx: &egui::Context, dir: Dir, text: impl Into<String>) {
    if let Ok(mut l) = lines.lock() {
        // a stream can go on for ever: the oldest lines go
        if l.len() >= 5000 {
            l.drain(..1000);
        }
        l.push(Line { at: SystemTime::now(), dir, text: text.into() });
    }
    ctx.request_repaint();
}

pub fn is_websocket(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.starts_with("ws://") || u.starts_with("wss://")
}

impl App {
    /// Opens the connection for the request that is being edited
    pub(super) fn start_live(&mut self, kind: Kind) {
        let vars = crate::variables::Variables::new(self.requests.env.variables.clone());
        let resolved: Resolved = match self.requests.editor.request.resolve(&vars) {
            Ok(r) => r,
            Err(missing) => {
                self.requests.editor.error = Some(format!("Not opened: {} not set", missing.iter().map(|m| format!("{{{{{m}}}}}")).collect::<Vec<_>>().join(", ")));
                return;
            }
        };
        self.requests.editor.error = None;
        let (lines, stop, alive) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(true)));
        let (outgoing, incoming) = channel::<String>();
        let (tls, ctx) = (self.tls.clone(), self.ctx.clone());
        let (l, s, a, url, headers) = (lines.clone(), stop.clone(), alive.clone(), resolved.url.clone(), resolved.headers.clone());
        std::thread::spawn(move || {
            match kind {
                Kind::WebSocket => match crate::ws::connect(&url, &headers, &tls) {
                    Err(e) => push(&l, &ctx, Dir::Problem, format!("Could not connect: {e}")),
                    Ok(mut socket) => {
                        push(&l, &ctx, Dir::Note, "Connected");
                        loop {
                            if s.load(Ordering::SeqCst) {
                                let _ = socket.send(&crate::ws::Message::Close(None, String::new()));
                                push(&l, &ctx, Dir::Note, "Closed by you");
                                break;
                            }
                            while let Ok(text) = incoming.try_recv() {
                                match socket.send(&crate::ws::Message::Text(text.clone())) {
                                    Ok(()) => push(&l, &ctx, Dir::Sent, text),
                                    Err(e) => push(&l, &ctx, Dir::Problem, format!("Could not send: {e}")),
                                }
                            }
                            match socket.poll(Duration::from_millis(100)) {
                                Ok(Some(crate::ws::Message::Text(t))) => push(&l, &ctx, Dir::Received, t),
                                Ok(Some(crate::ws::Message::Binary(b))) => push(&l, &ctx, Dir::Received, format!("({} bytes of binary)", b.len())),
                                Ok(Some(crate::ws::Message::Close(code, reason))) => {
                                    push(&l, &ctx, Dir::Note, format!("Closed by the server{}{}", code.map_or(String::new(), |c| format!(" ({c})")), if reason.is_empty() { String::new() } else { format!(": {reason}") }));
                                    break;
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    push(&l, &ctx, Dir::Problem, format!("Connection lost: {e}"));
                                    break;
                                }
                            }
                        }
                    }
                },
                Kind::Events => {
                    push(&l, &ctx, Dir::Note, "Listening");
                    let result = crate::sse::listen_while(
                        &url,
                        &headers,
                        &tls,
                        Some(Duration::from_millis(250)),
                        |e| {
                            let label = if e.name == "message" { String::new() } else { format!("[{}] ", e.name) };
                            push(&l, &ctx, Dir::Received, format!("{label}{}", e.data));
                            !s.load(Ordering::SeqCst)
                        },
                        || !s.load(Ordering::SeqCst),
                    );
                    match result {
                        Ok(_) if s.load(Ordering::SeqCst) => push(&l, &ctx, Dir::Note, "Stopped by you"),
                        Ok(_) => push(&l, &ctx, Dir::Note, "The server ended the stream"),
                        Err(e) => push(&l, &ctx, Dir::Problem, format!("Stopped: {e}")),
                    }
                }
            }
            a.store(false, Ordering::SeqCst);
            ctx.request_repaint();
        });
        self.requests.editor.live = Some(Live { kind, url: resolved.url, lines, outgoing, stop, alive, input: String::new() });
    }

    /// The log, with the box to type a message in; returns false if there is no connection to show
    pub(super) fn live_panel(&mut self, ui: &mut egui::Ui) -> bool {
        let p = style::palette(ui.visuals().dark_mode);
        let Some(live) = &mut self.requests.editor.live else { return false };
        let alive = live.alive.load(Ordering::SeqCst);
        let lines = live.lines.lock().map(|l| l.clone()).unwrap_or_default();
        let mut close = false;
        ui.horizontal(|ui| {
            let (text, color) = match (alive, live.kind) {
                (true, Kind::WebSocket) => ("connected", p.good),
                (true, Kind::Events) => ("listening", p.good),
                (false, _) => ("closed", p.muted),
            };
            detail::pill(ui, text, color);
            ui.label(RichText::new(&live.url).monospace().color(p.muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(if alive { "Disconnect" } else { "Close" }).clicked() {
                    close = true;
                }
                if ui.button("Clear").clicked() {
                    if let Ok(mut l) = live.lines.lock() {
                        l.clear();
                    }
                }
            });
        });
        ui.separator();
        let room = if live.kind == Kind::WebSocket { 36.0 } else { 0.0 };
        ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).max_height((ui.available_height() - room).max(60.0)).show(ui, |ui| {
            for line in &lines {
                let when = line.at.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() % 86400).unwrap_or(0);
                let (arrow, color) = match line.dir {
                    Dir::Sent => ("→", p.accent),
                    Dir::Received => ("←", p.good),
                    Dir::Note => ("·", p.muted),
                    Dir::Problem => ("!", p.bad),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{:02}:{:02}:{:02}", when / 3600, when / 60 % 60, when % 60)).small().color(p.muted));
                    ui.label(RichText::new(arrow).color(color).strong());
                    ui.label(RichText::new(&line.text).monospace().color(if line.dir == Dir::Note { p.muted } else { p.text }));
                });
            }
        });
        if live.kind == Kind::WebSocket {
            ui.horizontal(|ui| {
                let field = ui.add_enabled(alive, egui::TextEdit::singleline(&mut live.input).font(egui::TextStyle::Monospace).desired_width((ui.available_width() - 70.0).max(80.0)).hint_text("A message to send"));
                let go = ui.add_enabled(alive && !live.input.is_empty(), egui::Button::new("Send")).clicked();
                if (go || (field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))) && alive && !live.input.is_empty() {
                    let _ = live.outgoing.send(std::mem::take(&mut live.input));
                    field.request_focus();
                }
            });
        }
        if close {
            self.requests.editor.live = None;
        }
        true
    }
}

//! The live list of exchanges.

use eframe::egui::{self, Align, Color32, Layout, RichText, Sense, Ui, Vec2};
use egui_extras::{Column, TableBuilder};

use super::{App, style};
use crate::exchange::Exchange;

const ROW_HEIGHT: f32 = 20.0;

pub fn size(bytes: u64) -> String {
    match bytes {
        0 => String::new(),
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / 1048576.0),
    }
}

pub fn time(d: std::time::Duration) -> String {
    match d.as_millis() {
        0 => "<1 ms".to_string(),
        ms if ms < 1000 => format!("{ms} ms"),
        ms if ms < 60_000 => format!("{:.2} s", ms as f64 / 1000.0),
        ms => format!("{}:{:02}", ms / 60_000, ms / 1000 % 60),
    }
}

/// "0 B" where `size` shows nothing
fn amount(bytes: u64) -> String {
    if bytes == 0 { "0 B".to_string() } else { size(bytes) }
}

/// What the row shows, copied out so that the store is not held while drawing
struct Row {
    id: u64,
    state: &'static str,
    method: String,
    host: String,
    path: String,
    status: String,
    kind: &'static str,
    size: String,
    time: String,
    failed: bool,
    open: bool,
    tunnel: bool,
}

impl Row {
    fn of(e: &Exchange) -> Row {
        let bytes = if e.tunnel { e.bytes_up + e.bytes_down } else { e.response_body.len() as u64 };
        Row {
            id: e.id,
            state: match () {
                _ if e.open => "waiting",
                _ if e.failed() => "failed",
                _ => "done",
            },
            method: e.method.clone(),
            host: e.host.clone(),
            // a tunnel has no path to show: say what it is and how much went through
            path: if e.tunnel && e.note.as_deref().is_some_and(|t| t.contains("did not accept")) {
                "Not opened: this program does not accept the certificate".to_string()
            } else if e.tunnel {
                format!("Encrypted tunnel, not opened  (sent {}, received {})", amount(e.bytes_up), amount(e.bytes_down))
            } else {
                e.path.clone()
            },
            status: e.status.filter(|_| !e.tunnel).map(|s| s.to_string()).unwrap_or_default(),
            kind: e.kind().unwrap_or(""),
            size: size(bytes),
            time: e.duration.map(time).unwrap_or_default(),
            failed: e.failed(),
            open: e.open,
            tunnel: e.tunnel,
        }
    }
}

impl App {
    pub(super) fn list(&mut self, ui: &mut Ui) {
        if self.store.is_empty() {
            self.empty(ui);
            return;
        }
        let p = style::palette(ui.visuals().dark_mode);
        let rows: Vec<usize> = self.visible.clone();
        let https_on = self.attached.as_ref().map_or_else(|| self.tls.policy().enabled, |a| a.https());
        if !https_on && self.store.with(|items| items.iter().any(|e| e.tunnel)) {
            // why the paths are missing, and the way out
            egui::Frame::new().fill(p.warn.gamma_multiply(0.18)).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("HTTPS is passing through unopened, so its paths, headers and bodies are not shown.");
                    if ui.button("Open HTTPS…").clicked() {
                        self.open_https();
                    }
                });
            });
        }
        // only when nothing has been opened: a browser that is trusted shows the odd program
        // (Chrome's own services) that pins its certificates, and that is nothing to act on
        let refused = https_on
            && self.store.with(|items| {
                items.iter().any(|e| e.note.as_deref().is_some_and(|t| t.contains("did not accept the Aetherpost certificate")))
                    && !items.iter().any(|e| e.scheme == "https" && !e.tunnel && e.status.is_some())
            });
        if refused {
            egui::Frame::new().fill(p.warn.gamma_multiply(0.18)).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("A program did not accept the certificate. Trust it, or open the browser with the rocket, which needs nothing.");
                    if ui.button("Trust in browsers").clicked() {
                        self.trust(false);
                    }
                    if ui.button("Trust on this computer…").clicked() {
                        self.trust(true);
                    }
                });
            });
        }
        // text in the rows must not take the pointer: a click anywhere on a row selects it
        ui.style_mut().interaction.selectable_labels = false;
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .stick_to_bottom(true)
            .auto_shrink(false);
        for width in [18.0, 40.0, 48.0, 58.0] {
            table = table.column(Column::exact(width).clip(true));
        }
        // the host can be dragged narrower, the rest stays small: the path gets what is left
        table = table.column(Column::initial(150.0).at_least(60.0).resizable(true).clip(true));
        for width in [44.0, 56.0, 50.0] {
            table = table.column(Column::exact(width).clip(true));
        }
        table = table.column(Column::remainder().at_least(220.0).clip(true));

        let mut clicked = None;
        let mut opened = None;
        let selected = self.selected;
        let store = self.store.clone();
        table
            .header(24.0, |mut header| {
                for (title, hint) in [
                    ("", ""),
                    ("#", "The order the requests were made in"),
                    ("Status", "The answer of the server"),
                    ("Method", ""),
                    ("Host", ""),
                    ("Type", "The kind of content in the answer"),
                    ("Size", "What came back"),
                    ("Time", "From the request to the whole answer"),
                    ("Path", ""),
                ] {
                    header.col(|ui| {
                        let label = ui.add(egui::Label::new(RichText::new(title).strong()).selectable(false));
                        if !hint.is_empty() {
                            label.on_hover_text(hint);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, rows.len(), |mut row| {
                    let Some(r) = store.with(|items| items.get(rows[row.index()]).map(Row::of)) else { return };
                    row.set_selected(selected == Some(r.id));
                    let tint = |color: Color32| if r.tunnel { p.muted } else { color };
                    row.col(|ui| {
                        let (rect, response) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                        let color = match () {
                            _ if r.open => p.warn,
                            _ if r.failed => p.bad,
                            _ if r.tunnel => p.muted,
                            _ => p.good,
                        };
                        ui.painter().circle_filled(rect.center(), 4.0, color);
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, r.state));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(r.id.to_string()).color(p.muted));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&r.status).color(if r.failed { p.bad } else { p.text }));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&r.method).color(tint(p.text)));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&r.host).monospace());
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(r.kind).color(p.muted));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&r.size).color(p.muted));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&r.time).color(p.muted));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&r.path).monospace()).on_hover_text(&r.path);
                    });
                    let response = row.response();
                    if response.clicked() {
                        clicked = Some(r.id);
                    }
                    response.context_menu(|ui| {
                        if ui.button("Open in a window").clicked() {
                            opened = Some(r.id);
                            ui.close();
                        }
                        if !r.tunnel && ui.button("Edit and send").clicked() {
                            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("edit exchange"), r.id));
                            ui.close();
                        }
                        if !r.tunnel && ui.button("Repeat").clicked() {
                            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("repeat"), (r.id, 0u64)));
                            ui.close();
                        }
                        if !r.tunnel && ui.button("Repeat…").clicked() {
                            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("repeat many"), (r.id, 0u64)));
                            ui.close();
                        }
                        if let Some(other) = selected.filter(|s| *s != r.id) {
                            if ui.button(format!("Compare with #{other}")).clicked() {
                                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("compare"), (other, r.id)));
                                ui.close();
                            }
                        }
                        ui.separator();
                        for (label, what) in [("Breakpoint on this host", 0u64), ("Block this host", 1), ("Rule for this request…", 2)] {
                            if ui.button(label).clicked() {
                                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("rule for"), (r.id, what)));
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.button("Copy as curl").clicked() {
                            if let Some(e) = store.get(r.id) {
                                ui.ctx().copy_text(e.curl());
                            }
                            ui.close();
                        }
                        if ui.button("Copy URL").clicked() {
                            if let Some(e) = store.get(r.id) {
                                ui.ctx().copy_text(e.url());
                            }
                            ui.close();
                        }
                    });
                });
            });
        if let Some(id) = clicked {
            self.selected = Some(id);
        }
        if let Some(id) = opened {
            self.open(id);
        }
        if rows.is_empty() {
            // nothing matches the filter: said once, in place
            ui.label(RichText::new("Nothing matches the filter").color(p.muted));
        }
    }

    fn empty(&self, ui: &mut Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() / 2.0 - 70.0).max(20.0));
            ui.add(egui::Image::new((self.icons.app.id(), Vec2::splat(64.0))));
            ui.add_space(8.0);
            let line = match &self.proxy {
                Some(proxy) => format!("Waiting for requests on {}", proxy.addr()),
                None => format!("Ready to listen on {}", self.listen.trim()),
            };
            ui.label(RichText::new(line).size(16.0));
            let https = self.attached.as_ref().map_or_else(|| self.tls.policy().enabled, |a| a.https());
            ui.label(RichText::new(match (self.running(), https) {
                (true, true) => "Press Browser to open one that is ready, or set a program's HTTP proxy to this address. HTTPS is opened.",
                (true, false) => "Press Browser, or set a program's HTTP proxy to this address. HTTPS passes through unopened.",
                (false, _) => "Press Start, then set a program's HTTP proxy to the address.",
            }).color(p.muted));
        });
    }
}

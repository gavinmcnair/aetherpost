//! Repeating an exchange, and comparing two.

use eframe::egui::{self, Align, Layout, RichText, ScrollArea};

use super::{App, detail, style};
use crate::client;
use crate::diff::{self, Kind};
use crate::request::Request;
use crate::variables::Variables;

pub struct RepeatDialog {
    id: u64,
    count: u32,
    concurrency: u32,
    delay_ms: u32,
}

pub struct Compare {
    title: String,
    lines: Vec<(Kind, String)>,
}

impl App {
    pub fn open_repeat(&mut self, id: u64) {
        self.repeat = Some(RepeatDialog { id, count: 10, concurrency: 1, delay_ms: 0 });
    }

    pub fn repeat_exchange(&mut self, id: u64, count: usize, concurrency: usize, delay_ms: u64) {
        let Some(e) = self.store.get(id).filter(|e| !e.tunnel) else { return };
        match Request::from_exchange(&e).resolve(&Variables::default()) {
            Ok(resolved) => {
                let ctx = self.ctx.clone();
                client::repeat(resolved, self.tls.clone(), self.store.clone(), count, concurrency, std::time::Duration::from_millis(delay_ms), move || ctx.request_repaint());
            }
            Err(_) => self.problem = Some("That request has variables that are not set".into()),
        }
    }

    pub fn compare(&mut self, a: u64, b: u64) {
        let (Some(x), Some(y)) = (self.store.get(a), self.store.get(b)) else { return };
        let lines = diff::lines(&detail::report(&x), &detail::report(&y));
        self.compares.push(Compare { title: format!("Compare · #{a} and #{b}"), lines });
    }

    pub(super) fn repeat_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.repeat.take() else { return };
        let (mut go, mut keep) = (false, true);
        egui::Window::new("Repeat").max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0)).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(RichText::new("Repeat").heading());
            ui.label(RichText::new("Sends the request again. The answers are added to the list.").color(style::palette(ui.visuals().dark_mode).muted));
            egui::Grid::new("repeat").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Times");
                ui.add(egui::DragValue::new(&mut dialog.count).range(1..=10_000));
                ui.end_row();
                ui.label("At once").on_hover_text("How many are sent at the same time");
                ui.add(egui::DragValue::new(&mut dialog.concurrency).range(1..=200));
                ui.end_row();
                ui.label("Pause between");
                ui.add(egui::DragValue::new(&mut dialog.delay_ms).range(0..=60_000).suffix(" ms"));
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(style::primary(ui, "Start")).clicked() {
                    go = true;
                    keep = false;
                }
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
            });
        });
        if go {
            self.repeat_exchange(dialog.id, dialog.count as usize, dialog.concurrency as usize, u64::from(dialog.delay_ms));
        }
        if keep {
            self.repeat = Some(dialog);
        }
    }

    pub(super) fn compare_windows(&mut self, ctx: &egui::Context) {
        let p = style::palette(ctx.style().visuals.dark_mode);
        let mut closed = Vec::new();
        for (i, c) in self.compares.iter().enumerate() {
            let mut open = true;
            egui::Window::new(&c.title).max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0)).id(egui::Id::new(("compare", i, &c.title))).open(&mut open).default_size([760.0, 560.0]).show(ctx, |ui| {
                if c.lines.iter().all(|(k, _)| *k == Kind::Same) {
                    ui.label(RichText::new("They are the same.").color(p.good));
                }
                ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                    for (kind, line) in &c.lines {
                        let (mark, color) = match kind {
                            Kind::Same => ("  ", p.muted),
                            Kind::Removed => ("− ", p.bad),
                            Kind::Added => ("+ ", p.good),
                        };
                        ui.label(RichText::new(format!("{mark}{line}")).monospace().color(color));
                    }
                });
            });
            if !open {
                closed.push(i);
            }
        }
        for i in closed.into_iter().rev() {
            self.compares.remove(i);
        }
    }
}

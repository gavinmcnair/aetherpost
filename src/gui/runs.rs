//! Bringing requests in, and running a folder of them: the two dialogs of the collections.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::egui::{self, Align, Layout, RichText, ScrollArea};

use super::{App, style};
use crate::runner::Step;

#[derive(Default)]
pub struct ImportDialog {
    pub text: String,
    /// What happened last: Ok for done, Err for why not
    pub result: Option<Result<String, String>>,
}

pub struct RunWindow {
    name: String,
    steps: Arc<Mutex<Vec<Step>>>,
    done: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl RunWindow {
    #[cfg(test)]
    pub fn finished(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn results(&self) -> Vec<Step> {
        self.steps.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl App {
    /// Runs the requests below the folder, one after the other, with the environment's variables
    pub fn start_run(&mut self, folder: PathBuf) {
        let requests = crate::runner::collect(&self.workspace, &folder);
        let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if requests.is_empty() {
            self.problem = Some(format!("There are no requests in {name} to run."));
            return;
        }
        if let Some(old) = self.requests.run.take() {
            old.stop.store(true, Ordering::SeqCst);
        }
        let window = RunWindow { name, steps: Arc::default(), done: Arc::default(), stop: Arc::default() };
        let (steps, done, stop) = (window.steps.clone(), window.done.clone(), window.stop.clone());
        let mut scope = crate::script::Scope { environment: self.requests.env.variables.clone(), ..Default::default() };
        let (tls, ctx) = (self.tls.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            // one request at a time, so that it can be stopped between two
            let mut at = 0;
            let mut guard = 0;
            while at < requests.len() && !stop.load(Ordering::SeqCst) && guard < requests.len() * 20 {
                guard += 1;
                let (step, next) = crate::runner::step(&requests[at], &mut scope, &tls, true);
                if let Ok(mut all) = steps.lock() {
                    all.push(step);
                }
                ctx.request_repaint();
                at = match next.as_deref() {
                    None => at + 1,
                    Some("") => break,
                    Some(name) => requests.iter().position(|r| r.name == name).unwrap_or(requests.len()),
                };
            }
            done.store(true, Ordering::SeqCst);
            ctx.request_repaint();
        });
        self.requests.run = Some(window);
    }

    pub fn run_window(&mut self, ctx: &egui::Context) {
        let Some(window) = &self.requests.run else { return };
        let p = style::palette(ctx.style().visuals.dark_mode);
        let steps = window.steps.lock().map(|s| s.clone()).unwrap_or_default();
        let finished = window.done.load(Ordering::SeqCst);
        let mut open = true;
        let failed = steps.iter().filter(|s| s.failed()).count();
        let passed: usize = steps.iter().map(|s| s.tests.iter().filter(|t| t.passed).count()).sum();
        let broken: usize = steps.iter().map(|s| s.tests.iter().filter(|t| !t.passed).count()).sum();
        egui::Window::new(format!("Run: {}", window.name)).max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0)).id(egui::Id::new("run window")).open(&mut open).default_size([560.0, 420.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let summary = if finished {
                    format!("{} request{}, {failed} failed · {passed} test{} passed, {broken} failed", steps.len(), if steps.len() == 1 { "" } else { "s" }, if passed == 1 { "" } else { "s" })
                } else {
                    format!("Running… {} done", steps.len())
                };
                ui.label(RichText::new(summary).color(if finished && failed == 0 { p.good } else if failed > 0 { p.bad } else { p.muted }));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !finished && ui.button("Stop").clicked() {
                        window.stop.store(true, Ordering::SeqCst);
                    }
                });
            });
            ui.separator();
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for s in &steps {
                    ui.horizontal_wrapped(|ui| {
                        let bad = s.failed();
                        super::detail::pill(ui, &s.status.map_or("---".to_string(), |c| c.to_string()), if bad { p.bad } else { p.good });
                        ui.label(RichText::new(&s.method).strong());
                        ui.label(&s.url);
                        ui.label(RichText::new(format!("{} ms", s.duration.as_millis())).color(p.muted));
                    });
                    if let Some(e) = &s.error {
                        ui.label(RichText::new(format!("    {e}")).color(p.warn));
                    }
                    for t in &s.tests {
                        let line = match &t.error {
                            None => format!("    pass  {}", t.name),
                            Some(e) => format!("    fail  {}: {e}", t.name),
                        };
                        ui.label(RichText::new(line).color(if t.passed { p.muted } else { p.bad }));
                    }
                    for l in &s.logs {
                        ui.label(RichText::new(format!("    log: {l}")).monospace().color(p.muted));
                    }
                }
            });
        });
        if !open {
            if let Some(w) = self.requests.run.take() {
                w.stop.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn import_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.requests.import.take() else { return };
        let p = style::palette(ctx.style().visuals.dark_mode);
        let (mut go, mut keep) = (false, true);
        egui::Window::new("Import").max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0)).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(RichText::new("Import").heading());
            ui.label(RichText::new("Paste a curl command, or the contents of a Postman collection or environment, an OpenAPI description (JSON or YAML) or a HAR file. Or type the path of a file.").color(p.muted));
            ui.add(egui::TextEdit::multiline(&mut dialog.text).font(egui::TextStyle::Monospace).desired_width(440.0).desired_rows(8));
            match &dialog.result {
                Some(Ok(done)) => drop(ui.label(RichText::new(done).color(p.good))),
                Some(Err(why)) => drop(ui.label(RichText::new(why).color(p.warn))),
                None => {}
            }
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!dialog.text.trim().is_empty(), style::primary(ui, "Import")).clicked() {
                    go = true;
                }
                if ui.button(if matches!(dialog.result, Some(Ok(_))) { "Close" } else { "Cancel" }).clicked() {
                    keep = false;
                }
            });
        });
        if go {
            dialog.result = Some(crate::import::apply(&self.workspace, &dialog.text));
            if matches!(dialog.result, Some(Ok(_))) {
                dialog.text.clear();
                self.reload_workspace();
            }
        }
        if keep {
            self.requests.import = Some(dialog);
        }
    }
}

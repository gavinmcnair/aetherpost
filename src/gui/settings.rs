//! The settings: what is rarely changed, out of the command bar.

use eframe::egui::{self, RichText};

use super::{App, style};

impl App {
    pub(super) fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let p = style::palette(ctx.style().visuals.dark_mode);
        let mut open = true;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0))
            .show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.label(RichText::new("CAPTURE").small().strong().color(p.muted));
                ui.horizontal(|ui| {
                    ui.label("Listen on");
                    let field = ui.add(egui::TextEdit::singleline(&mut self.listen).font(egui::TextStyle::Monospace).desired_width(170.0));
                    field.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Listen on"));
                    let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Apply").on_hover_text("Listen there from now on").clicked() || entered {
                        self.relisten();
                    }
                });
                ui.add_space(10.0);
                ui.label(RichText::new("HTTPS").small().strong().color(p.muted));
                let on = self.attached.as_ref().map_or_else(|| self.tls.policy().enabled, |a| a.https());
                let mut now = on;
                if ui.checkbox(&mut now, "Open HTTPS traffic").on_hover_text("Off: HTTPS passes through unopened").changed() {
                    self.switch_https(now);
                }
                if ui.button("Which hosts…").on_hover_text("Only these hosts, never these hosts").clicked() {
                    self.open_https();
                }
                ui.add_space(10.0);
                ui.label(RichText::new("CERTIFICATE").small().strong().color(p.muted));
                if let Some(path) = self.tls.ca_path() {
                    ui.label(RichText::new(path.display().to_string()).monospace().color(p.muted));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Trust in browsers").on_hover_text("Chrome, Chromium, Brave, Edge and Firefox: adds the certificate to their lists").clicked() {
                        self.trust(false);
                    }
                    if ui.button("Trust on this computer…").on_hover_text("The system's list, for curl and the like. Asks for the password.").clicked() {
                        self.trust(true);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Make a new certificate").on_hover_text("Replaces the authority. Programs must trust the new file.").clicked() {
                        self.regenerate_certificate();
                    }
                    if ui.button("Copy the path").clicked() {
                        if let Some(path) = self.tls.ca_path() {
                            ui.ctx().copy_text(path.display().to_string());
                        }
                    }
                });
                ui.add_space(10.0);
                ui.label(RichText::new("BROWSER").small().strong().color(p.muted));
                ui.horizontal(|ui| {
                    ui.label("The Browser button opens");
                    let shown = self.config.browser.clone().unwrap_or_else(|| self.browsers.first().map_or("none found".into(), |b| b.name.to_string()));
                    egui::ComboBox::from_id_salt("browser choice").selected_text(shown).show_ui(ui, |ui| {
                        let names: Vec<&'static str> = self.browsers.iter().map(|b| b.name).collect();
                        for name in names {
                            if ui.selectable_label(self.config.browser.as_deref() == Some(name), name).clicked() {
                                self.config.browser = Some(name.to_string());
                                self.save_config();
                            }
                        }
                    });
                });
                if let Some(problem) = &self.problem {
                    ui.add_space(8.0);
                    ui.label(RichText::new(problem).color(p.warn));
                }
            });
        self.settings_open = open;
    }
}

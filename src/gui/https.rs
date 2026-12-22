//! SSL proxying: the switch in the command bar and the dialog with the certificate and the rules.

use eframe::egui::{self, Align, Layout, RichText};

use super::{App, style};
use crate::tls::Policy;

pub struct Dialog {
    include: String,
    exclude: String,
    /// Why there is no certificate, if there is none
    problem: Option<String>,
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

impl App {
    /// The ☰ menu: what is rarely needed
    pub(super) fn https_toggle(&mut self, ui: &mut egui::Ui) {
        let menu = ui.menu_button(RichText::new("☰").size(18.0), |ui| {
            if ui.button("Settings…").on_hover_text("The address it listens on, HTTPS, the certificate, the browser").clicked() {
                self.settings_open = true;
                ui.close();
            }
            self.mock_menu_item(ui);
        });
        menu.response.on_hover_text("Menu");
    }

    pub(super) fn switch_https(&mut self, on: bool) {
        if let Some(a) = &self.attached {
            self.problem = a.command(&serde_json::json!({"cmd": "https", "on": on})).err();
            return;
        }
        let mut policy = self.tls.policy();
        policy.enabled = on;
        if on {
            // the authority is made now, so that its file is there to install
            if let Err(e) = self.tls.ca() {
                self.problem = Some(format!("No certificate authority: {e}"));
                return;
            }
        }
        self.set_policy(policy);
    }

    /// Asks the computer to trust the authority; the answer comes back in the status bar
    pub(super) fn trust(&mut self, system: bool) {
        let Some(pem) = self.tls.ca_path().filter(|p| p.is_file()).or_else(|| self.tls.ca().ok().and_then(|_| self.tls.ca_path())) else {
            self.problem = Some("There is no certificate yet".into());
            return;
        };
        self.problem = Some(if system { "Waiting for the password…".into() } else { "Adding the certificate…".into() });
        let (answer, ctx) = (self.trust_answer.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let result = if system { crate::trust::trust_on_computer(&pem) } else { crate::trust::trust_in_browsers(&pem) };
            *answer.lock().unwrap() = Some(result.unwrap_or_else(|e| e));
            ctx.request_repaint();
        });
    }

    pub(super) fn regenerate_certificate(&mut self) {
        if let Some(a) = &self.attached {
            self.problem = a.command(&serde_json::json!({"cmd": "regenerate"})).err();
            return;
        }
        match self.tls.regenerate() {
            Ok(path) => self.problem = Some(format!("New certificate made: {}  Trust it again in the browser.", path.display())),
            Err(e) => self.problem = Some(format!("No new certificate: {e}")),
        }
    }

    fn set_policy(&mut self, policy: Policy) {
        if let Some(a) = &self.attached {
            // the background part keeps it; this is a copy to show
            match a.command(&serde_json::json!({"cmd": "set_policy", "policy": policy})) {
                Ok(_) => self.tls.set_policy(policy),
                Err(e) => self.problem = Some(e),
            }
            return;
        }
        self.tls.set_policy(policy.clone());
        self.config.https = policy;
        self.config.https_chosen = true;
        self.save_config();
    }

    pub fn open_https(&mut self) {
        if let Some(a) = &self.attached {
            match a.command(&serde_json::json!({"cmd": "get_policy"})).and_then(|v| serde_json::from_value::<Policy>(v["policy"].clone()).map_err(|e| e.to_string())) {
                Ok(policy) => self.tls.set_policy(policy),
                Err(e) => self.problem = Some(e),
            }
        }
        let policy = self.tls.policy();
        let problem = self.tls.ca().err().map(|e| e.to_string());
        self.https = Some(Dialog { include: policy.include.join("\n"), exclude: policy.exclude.join("\n"), problem });
    }

    pub(super) fn https_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.https.take() else { return };
        let p = style::palette(ctx.style().visuals.dark_mode);
        let path = self.tls.ca_path().map(|p| p.display().to_string()).unwrap_or_default();
        let mut keep = true;
        let mut accepted = false;
        egui::Window::new("HTTPS").max_size(ctx.screen_rect().size() - egui::vec2(32.0, 32.0))
            .collapsible(false)
            .resizable(true)
            .default_width(620.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new("Open HTTPS").heading());
                ui.label(RichText::new("The traffic of the hosts you allow is opened, so that it can be read. The rest passes through.").color(p.muted));
                style::section(ui, "Certificate");
                match &dialog.problem {
                    Some(problem) => {
                        ui.label(RichText::new(format!("⚠ {problem}")).color(p.warn));
                    }
                    None => {
                        ui.label("A program accepts what is opened only once it trusts this certificate:");
                        let commands = format!(
                            "sudo cp '{path}' /usr/local/share/ca-certificates/aetherpost.crt && sudo update-ca-certificates"
                        );
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&path).monospace());
                            if ui.button("Copy path").clicked() {
                                ui.ctx().copy_text(path.clone());
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Install for the system").color(p.muted));
                            if ui.button("Copy command").on_hover_text(&commands).clicked() {
                                ui.ctx().copy_text(commands.clone());
                            }
                        });
                        ui.label(
                            RichText::new("Firefox and Chromium keep their own list: import the file in their certificate settings.")
                                .small()
                                .color(p.muted),
                        );
                        ui.label(RichText::new("The key stays on this computer. Whoever has it can read what you open.").small().color(p.muted));
                    }
                }
                style::section(ui, "Hosts");
                egui::Grid::new("https hosts").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Only these hosts").on_hover_text("One on each line. example.com, *.example.com or *. Empty: every host.");
                    ui.add(egui::TextEdit::multiline(&mut dialog.include).desired_rows(3).desired_width(380.0).font(egui::TextStyle::Monospace));
                    ui.end_row();
                    ui.label("Never these hosts").on_hover_text("One on each line. Wins over the list above. Banks and anything that pins its certificate belong here.");
                    ui.add(egui::TextEdit::multiline(&mut dialog.exclude).desired_rows(3).desired_width(380.0).font(egui::TextStyle::Monospace));
                    ui.end_row();
                });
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
            let mut policy = self.tls.policy();
            policy.include = lines(&dialog.include);
            policy.exclude = lines(&dialog.exclude);
            self.set_policy(policy);
        }
        if keep {
            self.https = Some(dialog);
        }
    }
}

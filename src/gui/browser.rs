//! The rocket: opens a browser that goes through the proxy. Held down (or a right click), it
//! lists the other browsers installed.

use super::{App, egui, style};
use eframe::egui::{RichText, Vec2};

/// How long a press must last to count as a long one
const LONG_PRESS: f64 = 0.45;

impl App {
    pub(super) fn browser_button(&mut self, ui: &mut egui::Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        let button = egui::Button::image_and_text(egui::Image::new((self.icons.rocket.id(), Vec2::splat(18.0))).tint(p.text), RichText::new("Browser").color(p.text))
            .corner_radius(8)
            .min_size(Vec2::new(0.0, 30.0));
        let response = ui.add(button).on_hover_text("Open a browser through the proxy. Hold, or right-click, for the others.");
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Open a browser"));

        let held = response.is_pointer_button_down_on();
        let key = response.id.with("held since");
        if held {
            let now = ui.input(|i| i.time);
            let since = ui.ctx().data_mut(|d| *d.get_temp_mut_or_insert_with(key, || now));
            if now - since > LONG_PRESS && !self.browser_long_press {
                self.browser_long_press = true;
                self.browser_menu = true;
            }
            // the time passes without anything else moving
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
        } else {
            ui.ctx().data_mut(|d| d.remove_temp::<f64>(key));
        }
        if response.secondary_clicked() {
            self.browser_menu = true;
        }
        if response.clicked() {
            // the release that ends a long press is not a click
            if self.browser_long_press {
                self.browser_long_press = false;
            } else {
                self.browser_menu = false;
                self.open_browser(None);
            }
        } else if !held {
            self.browser_long_press = false;
        }

        self.browser_chips(ui);

        if self.browser_menu {
            let mut chosen = None;
            let last = self.config.browser.clone();
            egui::Popup::menu(&response).open_bool(&mut self.browser_menu).show(|ui| {
                if self.browsers.is_empty() {
                    ui.label(RichText::new("No browser found").color(p.muted));
                }
                for (i, browser) in self.browsers.iter().enumerate() {
                    let name = if last.as_deref() == Some(browser.name) { format!("{}  (last used)", browser.name) } else { browser.name.to_string() };
                    if ui.button(name).clicked() {
                        chosen = Some(i);
                    }
                }
            });
            if let Some(i) = chosen {
                self.browser_menu = false;
                self.open_browser(Some(i));
            }
        }
    }

    /// A chip for each browser that is open: a click closes it
    fn browser_chips(&mut self, ui: &mut egui::Ui) {
        let p = style::palette(ui.visuals().dark_mode);
        // the ones that were closed by their own window are let go
        self.launched.retain_mut(|(_, child)| child.try_wait().ok().flatten().is_none());
        if self.launched.is_empty() {
            return;
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        let mut close = None;
        for (i, (name, _)) in self.launched.iter().enumerate() {
            let chip = egui::Button::new(RichText::new(format!("    {name}  ×")).color(p.text)).corner_radius(15).min_size(Vec2::new(0.0, 26.0));
            let response = ui.add(chip).on_hover_text(format!("{name} is open through the proxy. Click to close it."));
            let dot = egui::Rect::from_center_size(response.rect.left_center() + egui::vec2(14.0, 0.0), Vec2::splat(8.0));
            ui.painter().circle_filled(dot.center(), 3.5, p.good);
            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Close {name}")));
            if response.clicked() {
                close = Some(i);
            }
        }
        if let Some(i) = close {
            crate::browser::close(&self.launched[i].1);
        }
    }

    /// The one chosen, or the one used last, or the first that is installed
    pub(super) fn open_browser(&mut self, index: Option<usize>) {
        let wanted = self.config.browser.clone();
        let index = index.or_else(|| self.browsers.iter().position(|b| Some(b.name) == wanted.as_deref())).or(if self.browsers.is_empty() { None } else { Some(0) });
        let Some(browser) = index.and_then(|i| self.browsers.get(i)).cloned() else {
            self.problem = Some("No browser was found on this computer".into());
            return;
        };
        let listening = match &self.attached {
            Some(a) => a.listen(),
            None => self.proxy.as_ref().map(|p| p.addr().to_string()).unwrap_or_default(),
        };
        if !self.running() || listening.is_empty() {
            self.problem = Some("The capture is not running: start it first".into());
            return;
        }
        let proxy = listening.replacen("0.0.0.0", "127.0.0.1", 1).replacen("[::]", "127.0.0.1", 1);
        // read from the file: the authority may have been made anew by the background part
        let spki = if self.persist && (self.tls.policy().enabled || self.attached.as_ref().is_some_and(|a| a.https())) {
            crate::tls::Ca::load_or_create(&crate::config::ca_dir()).ok().map(|ca| ca.spki_hash())
        } else {
            None
        };
        // tests must not write the user's settings
        let profiles = if self.persist { crate::config::dir().join("browser") } else { std::env::temp_dir().join(format!("aetherpost-profiles-{}", std::process::id())) };
        let pem = spki.as_ref().map(|_| crate::config::ca_dir().join("ca.pem"));
        match crate::browser::launch(&browser, &proxy, spki.as_deref(), pem.as_deref(), &profiles) {
            Ok((child, note)) => {
                self.problem = note;
                self.launched.push((browser.name, child));
            }
            Err(e) => self.problem = Some(format!("{} could not be started: {e}", browser.name)),
        }
        self.config.browser = Some(browser.name.to_string());
        self.save_config();
    }
}

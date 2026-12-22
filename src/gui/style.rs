//! Fonts, colours and icons, matched to the desktop where possible.

use std::process::Command;
use std::sync::Arc;

use eframe::egui::{self, ColorImage, FontData, FontDefinitions, FontFamily, TextureHandle, TextureOptions};


/// Asks fontconfig for the file of the font that the desktop uses for this pattern
fn system_font(pattern: &str) -> Option<FontData> {
    let output = Command::new("fc-match").args(["-f", "%{file}\n%{index}", pattern]).output().ok()?;
    let output = String::from_utf8(output.stdout).ok()?;
    let mut lines = output.lines();
    let file = lines.next()?;
    // bitmap and Type 1 fonts cannot be used
    if ![".ttf", ".otf", ".ttc", ".otc"].iter().any(|e| file.to_lowercase().ends_with(e)) {
        return None;
    }
    let mut font = FontData::from_owned(std::fs::read(file).ok()?);
    font.index = lines.next().and_then(|i| i.parse().ok()).unwrap_or(0);
    Some(font)
}

/// Puts the desktop fonts first, keeping egui's own ones as fallbacks for symbols
pub fn fonts(language: &str) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let script = match language {
        "ja" => Some("sans-serif:lang=ja"),
        "zh_CN" => Some("sans-serif:lang=zh-cn"),
        "zh_TW" => Some("sans-serif:lang=zh-tw"),
        "ku" => Some("sans-serif:lang=ckb"),
        _ => None,
    };
    let mut add = |name: &str, pattern: &str, family: FontFamily, position: usize| {
        if let Some(font) = system_font(pattern) {
            fonts.font_data.insert(name.into(), Arc::new(font));
            let list = fonts.families.entry(family).or_default();
            list.insert(position.min(list.len()), name.into());
        }
    };
    add("system-sans", "sans-serif", FontFamily::Proportional, 0);
    add("system-mono", "monospace", FontFamily::Monospace, 0);
    if let Some(pattern) = script {
        add("system-script", pattern, FontFamily::Proportional, 1);
        add("system-script", pattern, FontFamily::Monospace, 1);
    }
    fonts
}

/// The light/dark preference of the desktop, from the XDG settings portal
pub fn prefers_dark() -> Option<bool> {
    let connection = zbus::blocking::Connection::session().ok()?;
    let reply = connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "ReadOne",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .ok()?;
    let value: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    // 0: no preference, 1: dark, 2: light
    match u32::try_from(value).ok()? {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

pub struct Icons {
    pub app: TextureHandle,
    pub start: TextureHandle,
    pub stop: TextureHandle,
    pub clear: TextureHandle,
    pub rocket: TextureHandle,
}

impl Icons {
    pub fn load(ctx: &egui::Context) -> Self {
        let load = |name: &str, size: usize, shapes: &[Shape]| {
            let image = ColorImage::from_rgba_unmultiplied([size, size], &draw(size, shapes));
            ctx.load_texture(name, image, TextureOptions::LINEAR)
        };
        Icons {
            app: load("app", 128, &app_icon()),
            start: load("start", 32, &[Shape::Triangle([[9.0, 6.0], [27.0, 16.0], [9.0, 26.0]], rgb(WHITE))]),
            stop: load("stop", 32, &[Shape::Rect([8.0, 7.0], [14.0, 25.0], 2.0, rgb(WHITE)), Shape::Rect([18.0, 7.0], [24.0, 25.0], 2.0, rgb(WHITE))]),
            // a rocket pointing up and to the right: body, nose, two fins and a flame
            rocket: load(
                "rocket",
                32,
                &[
                    Shape::Line([11.0, 21.0], [20.0, 12.0], 10.0, rgb(WHITE)),
                    Shape::Triangle([[27.5, 4.5], [25.5, 14.0], [18.0, 6.5]], rgb(WHITE)),
                    Shape::Triangle([[6.0, 14.0], [14.0, 13.0], [11.0, 20.0]], rgb(WHITE)),
                    Shape::Triangle([[18.0, 26.0], [19.0, 18.0], [12.0, 21.0]], rgb(WHITE)),
                    Shape::Triangle([[3.0, 29.0], [8.0, 19.0], [13.0, 24.0]], rgb(WHITE)),
                ],
            ),
            // a bin: lid and body
            clear: load(
                "clear",
                32,
                &[
                    Shape::Rect([6.0, 8.0], [26.0, 11.0], 1.5, rgb(GREY)),
                    Shape::Rect([12.0, 5.0], [20.0, 9.0], 1.5, rgb(GREY)),
                    Shape::Rect([9.0, 12.0], [23.0, 27.0], 2.0, rgb(GREY)),
                ],
            ),
        }
    }
}

/// Tinted where they are drawn
const WHITE: [u8; 3] = [255, 255, 255];
const GREY: [u8; 3] = [100, 112, 128];

fn rgb([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}

/// Simple shapes, in pixel coordinates
#[derive(Clone, Copy)]
enum Shape {
    Circle([f32; 2], f32, [u8; 4]),
    /// A circle outline, with the width of the stroke
    Ring([f32; 2], f32, f32, [u8; 4]),
    Line([f32; 2], [f32; 2], f32, [u8; 4]),
    /// Corners and the radius of the rounding
    Rect([f32; 2], [f32; 2], f32, [u8; 4]),
    Triangle([[f32; 2]; 3], [u8; 4]),
}

impl Shape {
    fn contains(&self, [x, y]: [f32; 2]) -> bool {
        let distance = |[ax, ay]: [f32; 2]| ((x - ax).powi(2) + (y - ay).powi(2)).sqrt();
        match *self {
            Shape::Circle(center, radius, _) => distance(center) <= radius,
            Shape::Ring(center, radius, width, _) => (distance(center) - radius).abs() <= width / 2.0,
            Shape::Line([ax, ay], [bx, by], width, _) => {
                let (dx, dy) = (bx - ax, by - ay);
                let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                distance([ax + t * dx, ay + t * dy]) <= width / 2.0
            }
            Shape::Rect([x0, y0], [x1, y1], radius, _) => {
                let cx = x.clamp(x0 + radius, x1 - radius);
                let cy = y.clamp(y0 + radius, y1 - radius);
                x >= x0 && x <= x1 && y >= y0 && y <= y1 && distance([cx, cy]) <= radius
            }
            Shape::Triangle([a, b, c], _) => {
                let side = |[px, py]: [f32; 2], [qx, qy]: [f32; 2]| (qx - px) * (y - py) - (qy - py) * (x - px);
                let (s1, s2, s3) = (side(a, b), side(b, c), side(c, a));
                (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0) || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0)
            }
        }
    }

    fn color(&self) -> [u8; 4] {
        match *self {
            Shape::Circle(.., c) | Shape::Ring(.., c) | Shape::Line(.., c) | Shape::Rect(.., c) | Shape::Triangle(.., c) => c,
        }
    }
}

/// Paints the shapes over each other, with 4x4 supersampling for smooth edges
fn draw(size: usize, shapes: &[Shape]) -> Vec<u8> {
    const SAMPLES: usize = 4;
    let mut rgba = Vec::with_capacity(size * size * 4);
    for py in 0..size {
        for px in 0..size {
            let mut sum = [0.0f32; 4];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let point = [
                        px as f32 + (sx as f32 + 0.5) / SAMPLES as f32,
                        py as f32 + (sy as f32 + 0.5) / SAMPLES as f32,
                    ];
                    // premultiplied "over" compositing of the shapes containing this sample
                    let mut color = [0.0f32; 4];
                    for shape in shapes.iter().filter(|s| s.contains(point)) {
                        let c = shape.color();
                        let alpha = f32::from(c[3]) / 255.0;
                        for i in 0..3 {
                            color[i] = f32::from(c[i]) / 255.0 * alpha + color[i] * (1.0 - alpha);
                        }
                        color[3] = alpha + color[3] * (1.0 - alpha);
                    }
                    for i in 0..4 {
                        sum[i] += color[i];
                    }
                }
            }
            let n = (SAMPLES * SAMPLES) as f32;
            let alpha = sum[3] / n;
            for i in 0..3 {
                let value = if alpha > 0.0 { sum[i] / n / alpha } else { 0.0 };
                rgba.push((value * 255.0).round() as u8);
            }
            rgba.push((alpha * 255.0).round() as u8);
        }
    }
    rgba
}

/// A line through a ring with an arrow: a request passing the proxy, on a rounded square
fn app_icon() -> Vec<Shape> {
    let violet = |alpha| [167, 139, 250, alpha];
    vec![
        Shape::Rect([8.0, 8.0], [120.0, 120.0], 26.0, rgb([24, 19, 40])),
        Shape::Line([24.0, 64.0], [104.0, 64.0], 6.0, violet(255)),
        Shape::Triangle([[88.0, 44.0], [112.0, 64.0], [88.0, 84.0]], violet(255)),
        Shape::Circle([54.0, 64.0], 24.0, rgb([24, 19, 40])),
        Shape::Ring([54.0, 64.0], 20.0, 6.0, violet(255)),
    ]
}

pub fn window_icon() -> egui::IconData {
    egui::IconData { rgba: draw(128, &app_icon()), width: 128, height: 128 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_shapes() {
        let image = draw(4, &[Shape::Rect([0.0, 0.0], [2.0, 4.0], 0.0, [10, 20, 30, 255])]);
        assert_eq!(&image[0..4], [10, 20, 30, 255]);
        assert_eq!(image[3 * 4 + 3], 0, "outside the shape is transparent");
        let half = draw(1, &[Shape::Rect([0.0, 0.0], [0.5, 1.0], 0.0, [255, 0, 0, 255])]);
        assert_eq!(half, [255, 0, 0, 128]);
    }
}

/// The colours of Aetherpost, for one theme
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Behind everything
    pub base: egui::Color32,
    /// Bars and panels that sit on the base
    pub surface: egui::Color32,
    /// Fields, and the table
    pub field: egui::Color32,
    /// Every other row of the table
    pub stripe: egui::Color32,
    pub line: egui::Color32,
    pub text: egui::Color32,
    pub muted: egui::Color32,
    /// The colour of Aetherpost: violet
    pub accent: egui::Color32,
    /// Text on the accent
    pub on_accent: egui::Color32,
    pub good: egui::Color32,
    pub warn: egui::Color32,
    pub bad: egui::Color32,
}

pub const DARK: Palette = Palette {
    base: egui::Color32::from_rgb(13, 17, 23),
    surface: egui::Color32::from_rgb(20, 26, 34),
    field: egui::Color32::from_rgb(9, 12, 17),
    stripe: egui::Color32::from_rgb(17, 22, 30),
    line: egui::Color32::from_rgb(38, 46, 58),
    text: egui::Color32::from_rgb(222, 228, 236),
    muted: egui::Color32::from_rgb(130, 142, 158),
    accent: egui::Color32::from_rgb(167, 139, 250),
    on_accent: egui::Color32::from_rgb(22, 10, 48),
    good: egui::Color32::from_rgb(74, 222, 128),
    warn: egui::Color32::from_rgb(251, 191, 36),
    bad: egui::Color32::from_rgb(248, 113, 113),
};

pub const LIGHT: Palette = Palette {
    base: egui::Color32::from_rgb(246, 248, 251),
    surface: egui::Color32::from_rgb(255, 255, 255),
    field: egui::Color32::from_rgb(238, 242, 247),
    stripe: egui::Color32::from_rgb(243, 246, 250),
    line: egui::Color32::from_rgb(222, 227, 234),
    text: egui::Color32::from_rgb(22, 27, 34),
    muted: egui::Color32::from_rgb(96, 108, 124),
    accent: egui::Color32::from_rgb(124, 58, 237),
    on_accent: egui::Color32::WHITE,
    good: egui::Color32::from_rgb(22, 163, 74),
    warn: egui::Color32::from_rgb(202, 138, 4),
    bad: egui::Color32::from_rgb(220, 38, 38),
};

pub fn palette(ui_or_ctx_dark: bool) -> Palette {
    if ui_or_ctx_dark { DARK } else { LIGHT }
}

/// Gives both themes the look of the suite
pub fn apply(ctx: &egui::Context) {
    for (theme, palette) in [(egui::Theme::Dark, DARK), (egui::Theme::Light, LIGHT)] {
        ctx.style_mut_of(theme, |style| look(style, &palette, theme == egui::Theme::Dark));
    }
}

fn look(style: &mut egui::Style, p: &Palette, dark: bool) {
    use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};
    style.text_styles = [
        (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.5, FontFamily::Monospace)),
    ]
    .into();
    let spacing = &mut style.spacing;
    spacing.item_spacing = egui::vec2(8.0, 6.0);
    spacing.button_padding = egui::vec2(10.0, 4.0);
    spacing.interact_size.y = 26.0;
    spacing.menu_margin = egui::Margin::same(8);
    spacing.window_margin = egui::Margin::same(14);

    let v = &mut style.visuals;
    *v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = p.base;
    v.window_fill = p.surface;
    v.extreme_bg_color = p.field;
    v.faint_bg_color = p.stripe;
    v.code_bg_color = p.stripe;
    v.hyperlink_color = p.accent;
    v.override_text_color = None;
    v.window_stroke = Stroke::new(1.0, p.line);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if dark { 120 } else { 40 }) };
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if dark { 100 } else { 30 }) };
    v.selection.bg_fill = p.accent.gamma_multiply(if dark { 0.28 } else { 0.22 });
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.bad;
    v.striped = false;
    let radius = CornerRadius::same(6);
    let widgets = &mut v.widgets;
    widgets.noninteractive.bg_fill = p.surface;
    widgets.noninteractive.weak_bg_fill = p.surface;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    widgets.noninteractive.corner_radius = radius;
    let raised = if dark { Color32::from_rgb(30, 37, 48) } else { Color32::from_rgb(238, 242, 247) };
    let hovered = if dark { Color32::from_rgb(40, 49, 62) } else { Color32::from_rgb(226, 232, 240) };
    for (state, fill) in [
        (&mut widgets.inactive, raised),
        (&mut widgets.hovered, hovered),
        (&mut widgets.active, p.accent.gamma_multiply(0.35)),
        (&mut widgets.open, hovered),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = radius;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.0, p.text);
        state.expansion = 0.0;
    }
    // a faint edge, so that checkboxes and fields stand out on panels
    widgets.inactive.bg_stroke = Stroke::new(1.0, p.line.gamma_multiply(0.7));
    widgets.hovered.bg_stroke = Stroke::new(1.0, p.line);
    widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    widgets.open.bg_stroke = Stroke::new(1.0, p.line);
}

/// A small upper-case title over a group of things
pub fn section(ui: &mut egui::Ui, title: &str) {
    let p = palette(ui.visuals().dark_mode);
    ui.add_space(4.0);
    ui.label(egui::RichText::new(title.trim_end_matches(':').to_uppercase()).size(11.5).strong().color(p.muted));
    ui.add_space(2.0);
}

/// The button that does what the dialog is for
pub fn primary(ui: &egui::Ui, text: &str) -> egui::Button<'static> {
    let p = palette(ui.visuals().dark_mode);
    egui::Button::new(egui::RichText::new(text.to_string()).color(p.on_accent).strong()).fill(p.accent)
}

/// A section title that can carry a tooltip
pub fn section_with_info(ui: &mut egui::Ui, title: &str) -> egui::Response {
    let p = palette(ui.visuals().dark_mode);
    ui.add_space(4.0);
    let response = ui.label(egui::RichText::new(title.trim_end_matches(':').to_uppercase()).size(11.5).strong().color(p.muted));
    ui.add_space(2.0);
    response
}

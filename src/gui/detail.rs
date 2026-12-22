//! Everything about one exchange, in a window of its own.

use std::fmt::Write as _;

use eframe::egui::{self, Align, Layout, RichText, ScrollArea, Ui};

use super::list::{size, time};
use super::style;
use crate::content;
use crate::exchange::{Exchange, Headers, Store, header};

/// How much of a body is shown
const SHOWN: usize = 64 * 1024;

pub(super) fn pill(ui: &mut Ui, text: &str, color: egui::Color32) {
    let response = egui::Frame::new()
        .fill(color.gamma_multiply(0.16))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.6)))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(8, 1))
        .show(ui, |ui| ui.label(RichText::new(text).color(color).small().strong()))
        .response;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
}

pub(super) fn show_headers(ui: &mut Ui, id: &str, headers: &Headers) {
    let p = style::palette(ui.visuals().dark_mode);
    if headers.is_empty() {
        ui.label(RichText::new("No headers").color(p.muted));
        return;
    }
    egui::Grid::new(id).num_columns(2).spacing([12.0, 3.0]).show(ui, |ui| {
        for (name, value) in headers {
            ui.label(RichText::new(name).color(p.muted));
            ui.add(egui::Label::new(RichText::new(value).monospace()).wrap());
            ui.end_row();
        }
    });
}

/// The body as text, or a line saying what it is; and a note when it was decoded or could not be
fn body_text(headers: &Headers, body: &[u8]) -> Option<(String, Option<String>)> {
    body_text_to(headers, body, SHOWN)
}

fn body_text_to(headers: &Headers, body: &[u8], limit: usize) -> Option<(String, Option<String>)> {
    if body.is_empty() {
        return None;
    }
    let (decoded, problem) = content::decode(headers, body);
    let mut note = problem;
    if decoded.iter().take(512).any(|&b| b == 0) {
        return Some((format!("Binary, {}", size(decoded.len() as u64)), note));
    }
    let shown = &decoded[..decoded.len().min(limit)];
    let mut text = String::from_utf8_lossy(shown).into_owned();
    let is_json = header(headers, "content-type").is_some_and(|t| t.to_ascii_lowercase().contains("json"));
    let is_xml = header(headers, "content-type").is_some_and(|t| t.to_ascii_lowercase().contains("xml"));
    if decoded.len() <= limit.min(4 * SHOWN) {
        let pretty = if is_json { content::pretty_json(&text) } else if is_xml { content::pretty_xml(&text) } else { None };
        if let Some(pretty) = pretty {
            text = pretty;
        }
    }
    if decoded.len() > limit {
        let _ = write!(text, "\n… and {} more", size((decoded.len() - limit) as u64));
    }
    if note.is_none() && decoded.len() != body.len() {
        let encoding = header(headers, "content-encoding").unwrap_or("compressed");
        note = Some(format!("{encoding}, {} on the wire", size(body.len() as u64)));
    }
    Some((text, note))
}

pub(super) fn show_body(ui: &mut Ui, id: &str, headers: &Headers, bytes: &[u8]) {
    let p = style::palette(ui.visuals().dark_mode);
    if let Some((text, note)) = body_text(headers, bytes) {
        if let Some(note) = note {
            ui.label(RichText::new(note).small().color(p.muted));
        }
        egui::Frame::new().fill(p.field).corner_radius(6).inner_margin(8).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.push_id(id, |ui| {
                ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
            });
        });
    }
}

/// Draws the window. Returns false once it is closed.
pub fn window(ctx: &egui::Context, store: &Store, id: u64) -> bool {
    let Some(e) = store.get(id) else { return false };
    let mut open = true;
    // short, so that the window is never made wider than the screen by its own title
    let host: String = if e.host.chars().count() > 36 { format!("{}…", e.host.chars().take(35).collect::<String>()) } else { e.host.clone() };
    let title = format!("{} · {host}", e.method);
    egui::Window::new(title)
        .id(egui::Id::new(("exchange", id)))
        .open(&mut open)
        .default_size([620.0, 560.0])
        .constrain(true)
        .resizable(true)
        .show(ctx, |ui| contents(ui, &e, None));
    open
}

/// A block with its own edge and a title bar in the colour of what it holds, so that one
/// block ends where the next begins
fn card(ui: &mut Ui, color: egui::Color32, title: &str, line: &str, copy: Option<String>, body: impl FnOnce(&mut Ui)) {
    let p = style::palette(ui.visuals().dark_mode);
    let frame = egui::Frame::new().fill(p.surface).stroke(egui::Stroke::new(1.0, p.line)).corner_radius(8);
    let shown = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        // the title bar
        let bar = egui::Frame::new().fill(color.gamma_multiply(0.14)).corner_radius(egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }).inner_margin(egui::Margin::symmetric(10, 6));
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(11.5).strong().color(color));
                if let Some(text) = copy {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Copy").on_hover_text("As text, to paste").clicked() {
                            ui.ctx().copy_text(text);
                        }
                    });
                }
            });
            if !line.is_empty() {
                ui.add(egui::Label::new(RichText::new(line).monospace().strong()).wrap());
            }
        });
        egui::Frame::new().inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
    });
    // a coloured edge down the left, drawn over the frame's own
    let r = shown.response.rect;
    ui.painter().rect_filled(egui::Rect::from_min_max(r.left_top(), egui::pos2(r.left() + 3.0, r.bottom())), egui::CornerRadius { nw: 8, sw: 8, ne: 0, se: 0 }, color);
    ui.add_space(10.0);
}

/// Name and value to a row, the rows alternately shaded
fn headers_table(ui: &mut Ui, id: &str, headers: &Headers) {
    let p = style::palette(ui.visuals().dark_mode);
    if headers.is_empty() {
        ui.label(RichText::new("No headers").color(p.muted));
        return;
    }
    let name_width = headers.iter().map(|(n, _)| n.len()).max().unwrap_or(8).clamp(8, 26) as f32 * 8.6;
    for (i, (name, value)) in headers.iter().enumerate() {
        egui::Frame::new().fill(if i % 2 == 0 { p.stripe } else { egui::Color32::TRANSPARENT }).corner_radius(4).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.push_id((id, i), |ui| {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(name_width, 0.0), Layout::left_to_right(Align::TOP), |ui| {
                        ui.set_width(name_width);
                        ui.add(egui::Label::new(RichText::new(name).color(p.muted)).truncate());
                    });
                    ui.add(egui::Label::new(RichText::new(value).monospace()).wrap());
                });
            });
        });
    }
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Text,
    Hex,
    Image,
    Protobuf,
}

/// Which body it is, so that what was chosen for one is not carried to the next
fn signature(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.len().hash(&mut h);
    bytes[..bytes.len().min(64)].hash(&mut h);
    bytes[bytes.len().saturating_sub(64)..].hash(&mut h);
    h.finish()
}

/// The lines that hold `find`, with the match shaded
fn found_lines(text: &str, find: &str, color: egui::Color32, shade: egui::Color32) -> (egui::text::LayoutJob, usize) {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::monospace(12.5);
    let plain = egui::TextFormat { font_id: font.clone(), color, ..Default::default() };
    let marked = egui::TextFormat { font_id: font, color, background: shade, ..Default::default() };
    let needle = find.to_lowercase();
    let mut lines = 0;
    for line in text.lines() {
        let lower = line.to_lowercase();
        // lower-casing can change the length of odd letters: then the line is shown unshaded
        let hits: Vec<usize> = if lower.len() == line.len() { lower.match_indices(&needle).map(|(i, _)| i).collect() } else if lower.contains(&needle) { vec![usize::MAX] } else { Vec::new() };
        if hits.is_empty() {
            continue;
        }
        lines += 1;
        if lines > 500 {
            break;
        }
        let mut at = 0;
        for i in hits {
            if i == usize::MAX || i < at {
                continue;
            }
            job.append(&line[at..i], 0.0, plain.clone());
            job.append(&line[i..i + needle.len()], 0.0, marked.clone());
            at = i + needle.len();
        }
        job.append(&line[at..], 0.0, plain.clone());
        job.append("\n", 0.0, plain.clone());
    }
    (job, lines)
}

/// The body in a picture, or why not. The texture is made once for each body.
fn show_image(ui: &mut Ui, id: &str, sig: u64, decoded: &[u8]) {
    let p = style::palette(ui.visuals().dark_mode);
    let key = egui::Id::new(("texture", id, sig));
    let cached: Option<Option<egui::TextureHandle>> = ui.data(|d| d.get_temp(key));
    let texture = match cached {
        Some(t) => t,
        None => {
            let made = if decoded.len() > 32 * 1024 * 1024 {
                None
            } else {
                image::load_from_memory(decoded).ok().map(|img| {
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    ui.ctx().load_texture(format!("{id}-{sig}"), egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()), egui::TextureOptions::LINEAR)
                })
            };
            ui.data_mut(|d| d.insert_temp(key, made.clone()));
            made
        }
    };
    match texture {
        Some(t) => {
            let natural = t.size_vec2();
            let scale = (ui.available_width() / natural.x).min(280.0 / natural.y).min(1.0);
            ui.label(RichText::new(format!("{} × {} pixels", natural.x, natural.y)).small().color(p.muted));
            ui.image((t.id(), natural * scale));
        }
        None => {
            ui.label(RichText::new("This picture could not be shown").color(p.muted));
        }
    }
}

/// The body under its own small title: what it is and how big, with the ways to look at it
/// and to take it away
pub(super) fn body_block(ui: &mut Ui, id: &str, headers: &Headers, bytes: &[u8], url: &str, height: f32) {
    let p = style::palette(ui.visuals().dark_mode);
    if bytes.is_empty() {
        return;
    }
    ui.add_space(6.0);
    let (decoded, _) = content::decode(headers, bytes);
    let sig = signature(&decoded);
    let binary = content::is_binary(&decoded);
    let picture = content::is_image(&decoded);
    let (labelled, grpc) = content::labelled_protobuf(headers);
    // a binary body that reads as protobuf is offered as such, though nothing says it is
    let protobuf = if picture || decoded.len() > 4 * 1024 * 1024 { None } else { content::protobuf_raw(&decoded, grpc).filter(|_| labelled || binary) };
    let html = header(headers, "content-type").is_some_and(|t| t.to_ascii_lowercase().contains("html"));
    let kind = header(headers, "content-type").map(|t| t.split(';').next().unwrap_or(t).trim().to_string()).unwrap_or_default();
    let view_key = egui::Id::new(("view", id, sig));
    let find_key = egui::Id::new(("find", id, sig));
    let saved_key = egui::Id::new(("saved", id, sig));
    let mut view: View = ui.data(|d| d.get_temp(view_key)).unwrap_or(if picture { View::Image } else if protobuf.is_some() { View::Protobuf } else if binary { View::Hex } else { View::Text });
    let mut find: String = ui.data(|d| d.get_temp(find_key)).unwrap_or_default();
    ui.label(RichText::new(format!("Body · {}{}", size(decoded.len() as u64), if kind.is_empty() { String::new() } else { format!(" · {kind}") })).small().strong().color(p.muted));
    ui.horizontal_wrapped(|ui| {
        if picture {
            ui.selectable_value(&mut view, View::Image, "Picture");
        }
        if protobuf.is_some() {
            ui.selectable_value(&mut view, View::Protobuf, "Protobuf");
        }
        ui.selectable_value(&mut view, View::Text, "Text");
        ui.selectable_value(&mut view, View::Hex, "Hex");
        if view == View::Text && !binary {
            ui.add(egui::TextEdit::singleline(&mut find).hint_text("Find").desired_width(110.0));
        }
        if ui.small_button("Copy").on_hover_text("The whole body, as text").clicked() {
            ui.ctx().copy_text(if binary { content::hex_dump(&decoded, usize::MAX) } else { String::from_utf8_lossy(&decoded).into_owned() });
        }
        if html && ui.small_button("Preview").on_hover_text("Open the page in your browser, as a file, with its pictures and styles fetched from where it came from").clicked() {
            let origin = url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/") + "/";
            let dir = std::env::temp_dir().join(format!("aetherpost-preview-{}", std::env::var("USER").unwrap_or_default()));
            let said = match content::preview_file(&dir, &origin, &decoded, &format!("{sig:x}.html")) {
                Ok(file) => match std::process::Command::new("xdg-open").arg(&file).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() {
                    Ok(_) => format!("Opened {}", file.display()),
                    Err(e) => format!("Not opened (xdg-open: {e}): {}", file.display()),
                },
                Err(e) => format!("Not opened: {e}"),
            };
            ui.data_mut(|d| d.insert_temp(saved_key, said));
        }
        if ui.small_button("Save").on_hover_text("Into your Downloads folder, as it is").clicked() {
            let name = content::file_name(url, "body", headers);
            let said = match content::save_to(&content::downloads_dir(), &name, &decoded) {
                Ok(at) => format!("Saved {}", at.display()),
                Err(e) => format!("Not saved: {e}"),
            };
            ui.data_mut(|d| d.insert_temp(saved_key, said));
        }
    });
    if let Some(said) = ui.data(|d| d.get_temp::<String>(saved_key)) {
        ui.add(egui::Label::new(RichText::new(said).small().color(p.muted)).wrap());
    }
    ui.data_mut(|d| {
        d.insert_temp(view_key, view);
        d.insert_temp(find_key, find.clone());
    });
    ScrollArea::vertical().id_salt(("body", id)).max_height(height).auto_shrink([false, true]).show(ui, |ui| match view {
        View::Image => show_image(ui, id, sig, &decoded),
        View::Protobuf => {
            egui::Frame::new().fill(p.field).corner_radius(6).inner_margin(8).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Read without the schema: only field numbers, so no names").small().color(p.muted));
                ui.add(egui::Label::new(RichText::new(protobuf.clone().unwrap_or_default()).monospace().size(12.5)).extend());
            });
        }
        View::Hex => {
            egui::Frame::new().fill(p.field).corner_radius(6).inner_margin(8).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(content::hex_dump(&decoded, 16 * 1024)).monospace().size(12.0)).extend());
            });
        }
        View::Text if !find.is_empty() && !binary => {
            let text = body_text_to(headers, bytes, usize::MAX).map(|(t, _)| t).unwrap_or_default();
            let (job, lines) = found_lines(&text, &find, ui.visuals().text_color(), p.accent.gamma_multiply(0.35));
            ui.label(RichText::new(if lines == 0 { "No line has it".to_string() } else { format!("{lines} line{} with it", if lines == 1 { "" } else { "s" }) }).small().color(p.muted));
            if lines > 0 {
                egui::Frame::new().fill(p.field).corner_radius(6).inner_margin(8).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(job).wrap());
                });
            }
        }
        View::Text => show_body(ui, id, headers, bytes),
    });
}

pub(super) fn contents(ui: &mut Ui, e: &Exchange, mut close: Option<&mut bool>) {
    let p = style::palette(ui.visuals().dark_mode);
    // what it is: method, how it went, and the address
    ui.horizontal(|ui| {
        pill(ui, &e.method, p.accent);
        match (e.status, e.open) {
            (_, true) => pill(ui, "waiting", p.warn),
            (Some(s), _) if !e.tunnel => pill(ui, &s.to_string(), if s >= 400 { p.bad } else { p.good }),
            _ => {}
        }
        if e.tunnel {
            pill(ui, "HTTPS tunnel", p.muted);
        }
        if let Some(took) = e.duration {
            ui.label(RichText::new(time(took)).small().color(p.muted));
        }
        if let Some(close) = close.as_deref_mut() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("×").on_hover_text("Close (Esc)").clicked() {
                    *close = true;
                }
            });
        }
    });
    ui.add_space(4.0);
    // a long address takes a few lines and then scrolls: the headers matter more
    egui::ScrollArea::vertical().id_salt("url").max_height(54.0).auto_shrink([false, true]).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(e.url()).size(13.0).strong()).wrap());
    });
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        if !e.tunnel && ui.button("Edit and send").on_hover_text("Open it in Requests").clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("edit exchange"), e.id));
        }
        if !e.tunnel && ui.button("Copy as curl").clicked() {
            ui.ctx().copy_text(e.curl());
        }
        if ui.button("Copy all").on_hover_text("The whole view, as text").clicked() {
            ui.ctx().copy_text(report(e));
        }
    });
    if let Some(error) = &e.error {
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(format!("⚠ {error}")).color(p.warn)).wrap());
    }
    if let Some(note) = &e.note {
        ui.add(egui::Label::new(RichText::new(note).color(p.muted)).wrap());
    }
    if e.tunnel && e.error.is_none() {
        ui.add(egui::Label::new(RichText::new("The traffic is encrypted and passes through unopened. Open this host in the HTTPS settings to see it.").color(p.muted)).wrap());
    }
    ui.add_space(8.0);
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        // both sides are always there, whatever happened, so that nothing is ever hidden
        let line = request_line(e);
        card(ui, p.accent, "REQUEST", &line, Some(headers_block(&line, &e.request_headers)), |ui| {
            headers_table(ui, "request headers", &e.request_headers);
            body_block(ui, "request body", &e.request_headers, &e.request_body, &e.url(), 320.0);
        });
        match response_line(e) {
            Some(line) => {
                let color = match e.status {
                    Some(s) if s >= 400 => p.bad,
                    Some(s) if s >= 300 => p.warn,
                    _ => p.good,
                };
                card(ui, color, "RESPONSE", &line, Some(headers_block(&line, &e.response_headers)), |ui| {
                    headers_table(ui, "response headers", &e.response_headers);
                    body_block(ui, "response body", &e.response_headers, &e.response_body, &e.url(), 320.0);
                });
            }
            None => {
                let (color, text) = if e.error.is_some() { (p.bad, "No response: it failed first") } else { (p.warn, "Waiting for the response…") };
                card(ui, color, "RESPONSE", "", None, |ui| {
                    ui.label(RichText::new(text).color(p.muted));
                });
            }
        }
        if !e.frames.is_empty() || header(&e.response_headers, "upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket")) {
            card(ui, p.accent, &format!("MESSAGES ({})", e.frames.len()), "", None, |ui| {
                if e.frames.is_empty() {
                    ui.label(RichText::new("None seen yet").color(p.muted));
                }
                if e.frames.len() >= crate::exchange::MAX_FRAMES {
                    ui.label(RichText::new(format!("Only the first {} are kept", crate::exchange::MAX_FRAMES)).color(p.muted));
                }
                egui::Grid::new("ws frames").num_columns(3).spacing([10.0, 4.0]).striped(true).show(ui, |ui| {
                    for f in &e.frames {
                        ui.label(RichText::new(if f.up { "↑" } else { "↓" }).color(if f.up { p.accent } else { p.good }));
                        ui.label(RichText::new(frame_kind(f.opcode)).color(p.muted));
                        ui.add(egui::Label::new(RichText::new(frame_text(f)).monospace()).wrap());
                        ui.end_row();
                    }
                });
            });
        }
        card(ui, p.muted, "TIMING", "", None, |ui| {
            egui::Grid::new("timing").num_columns(2).spacing([14.0, 4.0]).show(ui, |ui| {
                let mut row = |name: &str, value: String| {
                    if !value.is_empty() {
                        ui.label(RichText::new(name).color(p.muted));
                        ui.label(value);
                        ui.end_row();
                    }
                };
                if let Some(at) = e.started {
                    let seconds = at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    row("Started", format!("{:02}:{:02}:{:02} UTC", seconds / 3600 % 24, seconds / 60 % 60, seconds % 60));
                }
                row("Took", e.duration.map(time).unwrap_or_default());
                if e.tunnel {
                    row("Sent", size(e.bytes_up));
                    row("Received", size(e.bytes_down));
                } else {
                    row("Sent", size(e.request_body.len() as u64));
                    row("Received", size(e.response_body.len() as u64));
                }
            });
        });
    });
}

/// `GET /path HTTP/1.1`, as it went over the wire
fn request_line(e: &Exchange) -> String {
    let version = if e.version.is_empty() { "HTTP/1.1" } else { &e.version };
    if e.tunnel {
        format!("CONNECT {}:{} {version}", e.host, e.port)
    } else {
        format!("{} {} {version}", e.method, if e.path.is_empty() { "/" } else { &e.path })
    }
}

/// `HTTP/1.1 200 OK`; None until there is an answer
fn response_line(e: &Exchange) -> Option<String> {
    let status = e.status?;
    let version = if e.version.is_empty() { "HTTP/1.1" } else { &e.version };
    Some(format!("{version} {status} {}", e.reason).trim_end().to_string())
}

fn headers_block(line: &str, headers: &Headers) -> String {
    let mut out = format!("{line}\n");
    headers_text(&mut out, headers);
    out
}

fn frame_kind(opcode: u8) -> &'static str {
    match opcode {
        0 => "more",
        1 => "text",
        2 => "binary",
        8 => "close",
        9 => "ping",
        10 => "pong",
        _ => "?",
    }
}

/// What a frame holds, for one line of the list
fn frame_text(f: &crate::exchange::WsFrame) -> String {
    let shown = match std::str::from_utf8(&f.data) {
        Ok(text) if f.opcode != 2 => text.replace('\n', "⏎"),
        _ if f.data.is_empty() => String::new(),
        _ => format!("{} bytes", f.len),
    };
    if f.len > f.data.len() && f.opcode != 2 { format!("{shown}… ({} bytes)", f.len) } else { shown }
}

fn headers_text(out: &mut String, headers: &Headers) {
    for (name, value) in headers {
        let _ = writeln!(out, "{name}: {value}");
    }
}

/// The text of an exchange as a person would paste it into a ticket
pub fn report(e: &Exchange) -> String {
    let mut out = format!("{} {}\n", e.method, e.url());
    if let Some(status) = e.status.filter(|_| !e.tunnel) {
        let _ = writeln!(out, "{status} {}", e.reason);
    }
    if let Some(error) = &e.error {
        let _ = writeln!(out, "Error: {error}");
    }
    if !e.request_headers.is_empty() {
        out.push_str("\nRequest\n");
        headers_text(&mut out, &e.request_headers);
        if let Some((text, _)) = body_text(&e.request_headers, &e.request_body) {
            let _ = write!(out, "\n{text}\n");
        }
    }
    if !e.response_headers.is_empty() {
        out.push_str("\nResponse\n");
        headers_text(&mut out, &e.response_headers);
        if let Some((text, _)) = body_text(&e.response_headers, &e.response_body) {
            let _ = write!(out, "\n{text}\n");
        }
    }
    out
}

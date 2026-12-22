//! Making a body readable: undoing its compression, and laying out JSON.

use std::borrow::Cow;
use std::io::Read;

use crate::exchange::{Headers, header};

const LIMIT: u64 = 64 * 1024 * 1024;

/// The body without its content encoding (gzip, deflate, brotli, zstd). A body that cannot be
/// decoded is returned as it is, with the reason.
pub fn decode<'a>(headers: &Headers, body: &'a [u8]) -> (Cow<'a, [u8]>, Option<String>) {
    let Some(encoding) = header(headers, "content-encoding").map(|v| v.trim().to_ascii_lowercase()) else {
        return (Cow::Borrowed(body), None);
    };
    let mut out = Vec::new();
    let result = match encoding.as_str() {
        "gzip" | "x-gzip" => flate2::read::GzDecoder::new(body).take(LIMIT).read_to_end(&mut out),
        "deflate" => {
            // "deflate" is meant as zlib, but some servers send it raw
            let zlib = flate2::read::ZlibDecoder::new(body).take(LIMIT).read_to_end(&mut out);
            if zlib.is_err() {
                out.clear();
                flate2::read::DeflateDecoder::new(body).take(LIMIT).read_to_end(&mut out)
            } else {
                zlib
            }
        }
        "br" => brotli::Decompressor::new(body, 4096).take(LIMIT).read_to_end(&mut out),
        "zstd" => match ruzstd::StreamingDecoder::new(body) {
            Ok(decoder) => decoder.take(LIMIT).read_to_end(&mut out),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        },
        "identity" | "" => return (Cow::Borrowed(body), None),
        other => return (Cow::Borrowed(body), Some(format!("The content is {other}, which is not decoded yet"))),
    };
    match result {
        Ok(_) => (Cow::Owned(out), None),
        Err(e) => (Cow::Borrowed(body), Some(format!("The {encoding} content could not be decoded: {e}"))),
    }
}

/// JSON with one value to a line and two spaces to a level; None if it is not JSON.
/// Numbers and strings are copied as they were written.
pub fn pretty_json(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() * 2);
    let mut depth = 0usize;
    let mut chars = text.trim().chars().peekable();
    let first = *chars.peek()?;
    if first != '{' && first != '[' {
        return None;
    }
    let indent = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', depth * 2));
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push('"');
                loop {
                    match chars.next()? {
                        '\\' => {
                            out.push('\\');
                            out.push(chars.next()?);
                        }
                        '"' => break,
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            '{' | '[' => {
                out.push(c);
                // empty containers stay on one line
                if matches!(chars.peek(), Some('}' | ']')) {
                    out.push(chars.next()?);
                } else {
                    depth += 1;
                    indent(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.checked_sub(1)?;
                indent(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(',');
                indent(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    (depth == 0).then_some(out)
}

/// Sixteen bytes to a line: where they are, what they are, and how they read as text.
/// Only the first `max` bytes are laid out.
pub fn hex_dump(bytes: &[u8], max: usize) -> String {
    use std::fmt::Write as _;
    let shown = &bytes[..bytes.len().min(max)];
    let mut out = String::with_capacity(shown.len() * 4);
    for (row, chunk) in shown.chunks(16).enumerate() {
        let _ = write!(out, "{:08x}  ", row * 16);
        for i in 0..16 {
            match chunk.get(i) {
                Some(b) => {
                    let _ = write!(out, "{b:02x} ");
                }
                None => out.push_str("   "),
            }
            if i == 7 {
                out.push(' ');
            }
        }
        out.push(' ');
        out.extend(chunk.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }));
        out.push('\n');
    }
    if bytes.len() > shown.len() {
        let _ = writeln!(out, "… and {} more bytes", bytes.len() - shown.len());
    }
    out
}

/// Is it a picture the viewer can draw (PNG, JPEG, GIF, WebP)? Judged by the bytes, not the label.
pub fn is_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(&[0xff, 0xd8, 0xff]) || bytes.starts_with(b"GIF8") || (bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

/// Does it hold bytes that no text has?
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(512).any(|&b| b == 0)
}

/// A name for a body saved to a file: the last part of the path, or `fallback`, with an
/// extension from the content type if it has none. Nothing that could leave the folder.
pub fn file_name(path: &str, fallback: &str, headers: &Headers) -> String {
    let last = path.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("");
    let mut name: String = last.chars().filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    let name_trimmed = name.trim_matches('.').to_string();
    name = if name_trimmed.is_empty() { fallback.to_string() } else { name_trimmed };
    if !name.contains('.') {
        let kind = header(headers, "content-type").unwrap_or("").to_ascii_lowercase();
        let ext = [("json", "json"), ("html", "html"), ("xml", "xml"), ("javascript", "js"), ("css", "css"), ("png", "png"), ("jpeg", "jpg"), ("gif", "gif"), ("webp", "webp"), ("pdf", "pdf"), ("zip", "zip"), ("text/plain", "txt")]
            .iter()
            .find(|(k, _)| kind.contains(k))
            .map_or("bin", |(_, e)| e);
        name = format!("{name}.{ext}");
    }
    name
}

/// Where saved bodies go: the Downloads folder
pub fn downloads_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("AETHERPOST_DOWNLOADS") {
        return dir.into();
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    home.join("Downloads")
}

/// Writes the bytes in the folder under `name`, or `name-1`, `name-2`… if that is taken: nothing is overwritten
pub fn save_to(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    std::fs::create_dir_all(dir)?;
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    for n in 0.. {
        let path = dir.join(if n == 0 { name.to_string() } else { format!("{stem}-{n}{ext}") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// XML with one tag to a line and two spaces to a level; None if the tags do not match up.
/// Text inside a tag that has nothing else in it stays on the tag's line.
pub fn pretty_xml(text: &str) -> Option<String> {
    let src = text.trim();
    if !src.starts_with('<') {
        return None;
    }
    let mut out = String::with_capacity(src.len() * 2);
    let mut stack: Vec<&str> = Vec::new();
    let mut at = 0;
    let line = |out: &mut String, depth: usize, what: &str| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.extend(std::iter::repeat_n(' ', depth * 2));
        out.push_str(what);
    };
    // an open tag whose text and close tag may still follow on the same line
    let mut pending = false;
    while at < src.len() {
        let rest = &src[at..];
        if rest.starts_with('<') {
            let end = if rest.starts_with("<!--") {
                rest.find("-->")? + 3
            } else if rest.starts_with("<![CDATA[") {
                rest.find("]]>")? + 3
            } else {
                // a quote can hold a '>'
                let mut quote = None;
                let mut end = None;
                for (i, c) in rest.char_indices() {
                    match (quote, c) {
                        (Some(q), c) if c == q => quote = None,
                        (None, '"' | '\'') => quote = Some(c),
                        (None, '>') => {
                            end = Some(i + 1);
                            break;
                        }
                        _ => {}
                    }
                }
                end?
            };
            let tag = &rest[..end];
            if let Some(name) = tag.strip_prefix("</") {
                let name = name.trim_end_matches('>').trim();
                if stack.pop()? != name {
                    return None;
                }
                if pending {
                    out.push_str(tag);
                    pending = false;
                } else {
                    line(&mut out, stack.len(), tag);
                }
            } else if tag.starts_with("<?") || tag.starts_with("<!") || tag.ends_with("/>") {
                line(&mut out, stack.len(), tag);
                pending = false;
            } else {
                let name = tag[1..].split(|c: char| c.is_whitespace() || c == '>').next()?;
                line(&mut out, stack.len(), tag);
                stack.push(name);
                pending = true;
            }
            at += end;
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let words = rest[..end].trim();
            if !words.is_empty() {
                if pending {
                    out.push_str(words);
                } else {
                    line(&mut out, stack.len(), words);
                }
            }
            at += end;
            // text after an open tag keeps the close tag beside it; a tag after it does not
            if !words.is_empty() && !rest[end..].starts_with("</") {
                pending = false;
            }
        }
    }
    stack.is_empty().then_some(out)
}

/// What the bytes say if they are protobuf, as `protoc --decode_raw` would: field numbers and
/// values, with no names, because the schema is not on the wire. gRPC frames are unwrapped.
/// None if they are not protobuf.
pub fn protobuf_raw(bytes: &[u8], grpc: bool) -> Option<String> {
    let mut out = String::new();
    if grpc {
        let mut rest = bytes;
        let mut n = 0;
        while !rest.is_empty() {
            if rest.len() < 5 || rest[0] > 1 {
                return None;
            }
            let len = u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]) as usize;
            let body = rest.get(5..5 + len)?;
            if rest[0] == 1 {
                return Some("The message is compressed by gRPC, which is not undone yet".into());
            }
            n += 1;
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("# message {n}\n"));
            message(body, 0, &mut out)?;
            rest = &rest[5 + len..];
        }
    } else {
        message(bytes, 0, &mut out)?;
    }
    (!out.is_empty()).then_some(out)
}

fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let (mut value, mut shift) = (0u64, 0);
    loop {
        let b = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(b & 0x7f).checked_shl(shift)?;
        if b & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// One message laid out into `out`; None if the bytes are not a whole message
fn message(bytes: &[u8], depth: usize, out: &mut String) -> Option<()> {
    use std::fmt::Write as _;
    let pad = "  ".repeat(depth);
    let mut at = 0;
    if bytes.is_empty() {
        return None;
    }
    while at < bytes.len() {
        let key = varint(bytes, &mut at)?;
        let (field, wire) = (key >> 3, key & 7);
        if field == 0 {
            return None;
        }
        match wire {
            0 => {
                let v = varint(bytes, &mut at)?;
                let _ = writeln!(out, "{pad}{field}: {v}");
            }
            1 => {
                let v = u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
                at += 8;
                let _ = writeln!(out, "{pad}{field}: 0x{v:016x}");
            }
            5 => {
                let v = u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
                at += 4;
                let _ = writeln!(out, "{pad}{field}: 0x{v:08x}");
            }
            2 => {
                let len = varint(bytes, &mut at)? as usize;
                let data = bytes.get(at..at.checked_add(len)?)?;
                at += len;
                let text = std::str::from_utf8(data).ok().filter(|t| !t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')));
                let mut inner = String::new();
                if let Some(text) = text {
                    let _ = writeln!(out, "{pad}{field}: {text:?}");
                } else if !data.is_empty() && depth < 8 && message(data, depth + 1, &mut inner).is_some() {
                    let _ = writeln!(out, "{pad}{field} {{");
                    out.push_str(&inner);
                    let _ = writeln!(out, "{pad}}}");
                } else {
                    let hex: String = data.iter().take(64).map(|b| format!("{b:02x}")).collect();
                    let _ = writeln!(out, "{pad}{field}: <{} bytes> {hex}{}", data.len(), if data.len() > 64 { "…" } else { "" });
                }
            }
            _ => return None,
        }
    }
    Some(())
}

/// Is the body protobuf by its label?
pub fn labelled_protobuf(headers: &Headers) -> (bool, bool) {
    let kind = header(headers, "content-type").unwrap_or("").to_ascii_lowercase();
    let grpc = kind.contains("grpc");
    (grpc || kind.contains("protobuf") || kind.contains("x-protobuf"), grpc)
}

/// A page to look at in a browser: the body in a file, told where it came from so that
/// its pictures and styles are looked for there. Returns the file.
pub fn preview_file(dir: &std::path::Path, origin: &str, html: &[u8], name: &str) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::io::Write as _;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let text = String::from_utf8_lossy(html);
    let has_base = text.to_ascii_lowercase().contains("<base ");
    let mut page = String::new();
    if !has_base {
        page.push_str(&format!("<base href=\"{}\">\n", origin.replace('"', "%22")));
    }
    page.push_str(&text);
    let path = dir.join(name);
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?.write_all(page.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn decodes_gzip_and_brotli() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"hello hello hello").unwrap();
        let gz = encoder.finish().unwrap();
        let headers = vec![("Content-Encoding".to_string(), "gzip".to_string())];
        assert_eq!(decode(&headers, &gz).0.as_ref(), b"hello hello hello");

        let mut br = Vec::new();
        brotli::CompressorWriter::new(&mut br, 4096, 5, 22).write_all(b"brotli text").unwrap();
        let headers = vec![("content-encoding".to_string(), "br".to_string())];
        assert_eq!(decode(&headers, &br).0.as_ref(), b"brotli text");

        // a zstd frame holding the text in one raw block: magic, descriptor (single segment), size, block header
        let text = b"zstd text, zstd text";
        let mut zst = vec![0x28, 0xB5, 0x2F, 0xFD, 0x20, text.len() as u8];
        let block = 1u32 | (text.len() as u32) << 3;
        zst.extend(&block.to_le_bytes()[..3]);
        zst.extend(text);
        let headers = vec![("Content-Encoding".to_string(), "zstd".to_string())];
        assert_eq!(decode(&headers, &zst).0.as_ref(), text);
        assert!(decode(&headers, b"nonsense").1.is_some());
        let (body, why) = decode(&vec![("Content-Encoding".to_string(), "gzip".to_string())], b"not gzip");
        assert_eq!(body.as_ref(), b"not gzip");
        assert!(why.is_some());
    }

    #[test]
    fn lays_out_json() {
        assert_eq!(pretty_json(r#"{"a":[1,2],"b":{"c":"x, y"},"d":[]}"#).unwrap(), "{\n  \"a\": [\n    1,\n    2\n  ],\n  \"b\": {\n    \"c\": \"x, y\"\n  },\n  \"d\": []\n}");
        assert_eq!(pretty_json("plain"), None);
        assert_eq!(pretty_json("{\"a\":"), None);
    }

    #[test]
    fn hex_rows_show_offset_bytes_and_text() {
        let dump = hex_dump(b"Hello, world!\x00\x01\xffabc", 100);
        assert!(dump.starts_with("00000000  48 65 6c 6c 6f 2c 20 77  6f 72 6c 64 21 00 01 ff  Hello, world!..."), "{dump}");
        assert!(dump.contains("00000010  61 62 63"), "{dump}");
        assert!(hex_dump(&[0u8; 40], 16).contains("… and 24 more bytes"));
    }

    #[test]
    fn pictures_are_known_by_their_bytes() {
        assert!(is_image(b"\x89PNG\r\n\x1a\nxxxx"));
        assert!(is_image(&[0xff, 0xd8, 0xff, 0xe0]));
        assert!(!is_image(b"<html>"));
    }

    #[test]
    fn saved_names_stay_in_the_folder_and_keep_what_they_are() {
        let json = vec![("Content-Type".to_string(), "application/json; charset=utf-8".to_string())];
        assert_eq!(file_name("/api/users?id=1", "response", &json), "users.json");
        assert_eq!(file_name("/a/logo.png", "response", &json), "logo.png");
        assert_eq!(file_name("/", "response", &json), "response.json");
        assert_eq!(file_name("/../../etc/passwd", "response", &Vec::new()), "passwd.bin");
        assert_eq!(file_name("/..", "response", &Vec::new()), "response.bin");
    }

    #[test]
    fn saving_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("aetherpost-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = save_to(&dir, "x.json", b"one").unwrap();
        let b = save_to(&dir, "x.json", b"two").unwrap();
        assert_eq!(a.file_name().unwrap(), "x.json");
        assert_eq!(b.file_name().unwrap(), "x-1.json");
        assert_eq!(std::fs::read(&a).unwrap(), b"one");
        assert_eq!(std::fs::read(&b).unwrap(), b"two");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn xml_is_laid_out_one_tag_to_a_line() {
        let xml = r#"<?xml version="1.0"?><feed a="x>y"><title>Hi &amp; bye</title><!-- c --><item><id>1</id><empty/></item></feed>"#;
        let want = "<?xml version=\"1.0\"?>\n<feed a=\"x>y\">\n  <title>Hi &amp; bye</title>\n  <!-- c -->\n  <item>\n    <id>1</id>\n    <empty/>\n  </item>\n</feed>";
        assert_eq!(pretty_xml(xml).unwrap(), want);
        assert_eq!(pretty_xml("<a><b></a>"), None);
        assert_eq!(pretty_xml("not xml"), None);
    }

    #[test]
    fn protobuf_is_read_without_its_schema() {
        // 1: 150, 2: "testing", 3 { 1: 1 }
        let bytes = [0x08, 0x96, 0x01, 0x12, 0x07, b't', b'e', b's', b't', b'i', b'n', b'g', 0x1a, 0x02, 0x08, 0x01];
        assert_eq!(protobuf_raw(&bytes, false).unwrap(), "1: 150\n2: \"testing\"\n3 {\n  1: 1\n}\n");
        // the same in a gRPC frame
        let mut framed = vec![0, 0, 0, 0, bytes.len() as u8];
        framed.extend(bytes);
        assert!(protobuf_raw(&framed, true).unwrap().starts_with("# message 1\n1: 150"));
        assert_eq!(protobuf_raw(b"hello world, this is text", false), None);
        assert_eq!(protobuf_raw(&[0x08], false), None);
    }

    #[test]
    fn a_preview_knows_where_the_page_came_from() {
        let dir = std::env::temp_dir().join(format!("aetherpost-preview-{}", std::process::id()));
        let path = preview_file(&dir, "https://example.com/", b"<h1>Hi</h1>", "p.html").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "<base href=\"https://example.com/\">\n<h1>Hi</h1>");
        let own = preview_file(&dir, "https://example.com/", b"<BASE href=x>", "q.html").unwrap();
        assert_eq!(std::fs::read_to_string(own).unwrap(), "<BASE href=x>");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

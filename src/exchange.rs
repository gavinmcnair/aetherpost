//! The exchange: a request and its response. Everything the app shows is one.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub type Headers = Vec<(String, String)>;

/// How many frames of a WebSocket are kept, and how much of each
pub const MAX_FRAMES: usize = 2000;
pub const FRAME_KEPT: usize = 8 * 1024;

/// One frame seen on a WebSocket
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WsFrame {
    /// Sent by the program (true) or by the server
    pub up: bool,
    pub opcode: u8,
    /// The start of the payload
    pub data: Vec<u8>,
    /// Its whole length
    pub len: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Exchange {
    pub id: u64,
    pub started: Option<SystemTime>,
    pub method: String,
    /// "http" or "https"
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Path and query
    pub path: String,
    pub version: String,
    pub request_headers: Headers,
    pub request_body: Vec<u8>,
    pub status: Option<u16>,
    pub reason: String,
    pub response_headers: Headers,
    pub response_body: Vec<u8>,
    pub duration: Option<Duration>,
    pub error: Option<String>,
    /// A CONNECT tunnel that is passed through, not opened
    pub tunnel: bool,
    pub bytes_up: u64,
    pub bytes_down: u64,
    /// Still waiting for the response, or the tunnel is open
    pub open: bool,
    /// Made by the client half of the app, not seen by the proxy
    pub sent: bool,
    /// Something worth saying about how it went, e.g. the redirects that were followed
    pub note: Option<String>,
    /// The messages of a WebSocket that passed through (the first of them: see `MAX_FRAMES`)
    pub frames: Vec<WsFrame>,
    /// The store's version when this last changed: how a reader knows what is new to it
    pub rev: u64,
}

pub fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

impl Exchange {
    pub fn url(&self) -> String {
        if self.tunnel {
            return format!("{}:{}", self.host, self.port);
        }
        let default = if self.scheme == "https" { 443 } else { 80 };
        if self.port == default {
            format!("{}://{}{}", self.scheme, self.host, self.path)
        } else {
            format!("{}://{}:{}{}", self.scheme, self.host, self.port, self.path)
        }
    }

    /// The content type without parameters, e.g. "application/json"
    pub fn mime(&self) -> Option<&str> {
        header(&self.response_headers, "content-type").map(|v| v.split(';').next().unwrap_or(v).trim())
    }

    /// A short name for the kind of content: "json", "html", "image"...
    pub fn kind(&self) -> Option<&'static str> {
        let mime = self.mime()?.to_ascii_lowercase();
        Some(match mime.as_str() {
            m if m.contains("json") => "json",
            m if m.contains("xml") => "xml",
            "text/html" => "html",
            "text/css" => "css",
            m if m.contains("javascript") => "js",
            m if m.starts_with("image/") => "image",
            m if m.starts_with("text/") => "text",
            m if m.starts_with("font/") || m.contains("font") => "font",
            "application/x-www-form-urlencoded" => "form",
            "application/octet-stream" => "binary",
            _ => return None,
        })
    }

    pub fn failed(&self) -> bool {
        self.error.is_some() || self.status.is_some_and(|s| s >= 400)
    }

    /// Everything about it as a curl command
    pub fn curl(&self) -> String {
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let mut parts = vec!["curl".to_string()];
        if self.method != "GET" {
            parts.push(format!("-X {}", self.method));
        }
        for (name, value) in &self.request_headers {
            let lower = name.to_ascii_lowercase();
            if matches!(lower.as_str(), "host" | "content-length" | "proxy-connection" | "connection") {
                continue;
            }
            parts.push(format!("-H {}", quote(&format!("{name}: {value}"))));
        }
        if !self.request_body.is_empty() {
            parts.push(format!("--data-binary {}", quote(&String::from_utf8_lossy(&self.request_body))));
        }
        parts.push(quote(&self.url()));
        parts.join(" ")
    }
}

impl Exchange {
    /// As JSON, with the bodies in base64, for another process
    pub fn to_json(&self) -> serde_json::Value {
        use crate::request::base64;
        let pairs = |h: &Headers| h.iter().map(|(n, v)| serde_json::json!([n, v])).collect::<Vec<_>>();
        serde_json::json!({
            "id": self.id,
            "started": self.started.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()),
            "method": self.method, "scheme": self.scheme, "host": self.host, "port": self.port, "path": self.path, "version": self.version,
            "request_headers": pairs(&self.request_headers), "request_body": base64(&self.request_body),
            "status": self.status, "reason": self.reason,
            "response_headers": pairs(&self.response_headers), "response_body": base64(&self.response_body),
            "duration_us": self.duration.map(|d| d.as_micros() as u64),
            "error": self.error, "tunnel": self.tunnel, "bytes_up": self.bytes_up, "bytes_down": self.bytes_down,
            "open": self.open, "sent": self.sent, "note": self.note,
            "frames": self.frames.iter().map(|f| serde_json::json!([f.up, f.opcode, base64(&f.data), f.len])).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(v: &serde_json::Value) -> Option<Exchange> {
        use crate::request::base64_decode;
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let pairs = |k: &str| -> Headers { v[k].as_array().into_iter().flatten().filter_map(|p| Some((p[0].as_str()?.to_string(), p[1].as_str()?.to_string()))).collect() };
        Some(Exchange {
            id: v["id"].as_u64()?,
            started: v["started"].as_f64().map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs_f64(s)),
            method: text("method"),
            scheme: text("scheme"),
            host: text("host"),
            port: v["port"].as_u64().unwrap_or(0) as u16,
            path: text("path"),
            version: text("version"),
            request_headers: pairs("request_headers"),
            request_body: base64_decode(v["request_body"].as_str().unwrap_or(""))?,
            status: v["status"].as_u64().map(|s| s as u16),
            reason: text("reason"),
            response_headers: pairs("response_headers"),
            response_body: base64_decode(v["response_body"].as_str().unwrap_or(""))?,
            duration: v["duration_us"].as_u64().map(Duration::from_micros),
            error: v["error"].as_str().map(String::from),
            tunnel: v["tunnel"].as_bool().unwrap_or(false),
            bytes_up: v["bytes_up"].as_u64().unwrap_or(0),
            bytes_down: v["bytes_down"].as_u64().unwrap_or(0),
            open: v["open"].as_bool().unwrap_or(false),
            sent: v["sent"].as_bool().unwrap_or(false),
            note: v["note"].as_str().map(String::from),
            frames: v["frames"].as_array().into_iter().flatten().filter_map(|f| Some(WsFrame { up: f[0].as_bool()?, opcode: f[1].as_u64()? as u8, data: base64_decode(f[2].as_str()?)?, len: f[3].as_u64()? as usize })).collect(),
            rev: 0,
        })
    }
}

/// All exchanges seen, shared between the proxy threads and the window
#[derive(Clone, Default)]
pub struct Store {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    items: Vec<Exchange>,
    next_id: u64,
    /// Counts the times the list was cleared, so that a reader can tell it must start again
    epoch: u64,
    /// Changes whenever something does, so that the window knows to redraw
    version: u64,
    /// While set, what the proxy sees is passed along but not written down
    paused: bool,
}

impl Store {
    pub fn set_paused(&self, paused: bool) {
        self.inner.lock().unwrap().paused = paused;
    }

    pub fn paused(&self) -> bool {
        self.inner.lock().unwrap().paused
    }

    /// What the proxy saw: kept, unless paused (then it only gets an id, and later updates find nothing)
    pub fn capture(&self, exchange: Exchange) -> u64 {
        if self.paused() {
            let mut inner = self.inner.lock().unwrap();
            inner.next_id += 1;
            return inner.next_id;
        }
        self.add(exchange)
    }

    pub fn add(&self, mut exchange: Exchange) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        inner.next_id += 1;
        exchange.id = inner.next_id;
        let id = exchange.id;
        inner.version += 1;
        exchange.rev = inner.version;
        inner.items.push(exchange);
        id
    }

    /// Puts an exchange in with the id it has, replacing the one with that id. For a copy of
    /// another store's list; ids must not also be made by `add` here, unless `add` was moved far
    /// away with `start_ids_at`.
    pub fn put(&self, exchange: Exchange) {
        let mut inner = self.inner.lock().unwrap();
        inner.version += 1;
        let mut exchange = exchange;
        exchange.rev = inner.version;
        match inner.items.binary_search_by_key(&exchange.id, |e| e.id) {
            Ok(i) => inner.items[i] = exchange,
            Err(i) => inner.items.insert(i, exchange),
        }
    }

    /// New exchanges get ids from here on, so that they cannot meet those of a copy
    pub fn start_ids_at(&self, first: u64) {
        let mut inner = self.inner.lock().unwrap();
        inner.next_id = inner.next_id.max(first.saturating_sub(1));
    }

    /// What changed after the version, and whether the list was cleared since `epoch` (then
    /// everything is returned: the reader starts again). Returns the version and epoch to ask with next.
    pub fn changes_since(&self, version: u64, epoch: u64) -> (u64, u64, bool, Vec<Exchange>) {
        let inner = self.inner.lock().unwrap();
        let reset = epoch != inner.epoch;
        let list = inner.items.iter().filter(|e| reset || e.rev > version).cloned().collect();
        (inner.version, inner.epoch, reset, list)
    }

    /// Empties the list for a copy of another's, which was cleared there
    pub fn reset_to(&self, epoch: u64) {
        let mut inner = self.inner.lock().unwrap();
        inner.items.clear();
        inner.epoch = epoch;
        inner.version += 1;
    }

    pub fn update(&self, id: u64, change: impl FnOnce(&mut Exchange)) {
        let mut inner = self.inner.lock().unwrap();
        // ids only grow, and the list is in order of them
        if let Ok(i) = inner.items.binary_search_by_key(&id, |e| e.id) {
            change(&mut inner.items[i]);
            inner.version += 1;
            let version = inner.version;
            inner.items[i].rev = version;
        }
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.items.clear();
        inner.epoch += 1;
        inner.version += 1;
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn version(&self) -> u64 {
        self.inner.lock().unwrap().version
    }

    pub fn get(&self, id: u64) -> Option<Exchange> {
        let inner = self.inner.lock().unwrap();
        inner.items.binary_search_by_key(&id, |e| e.id).ok().map(|i| inner.items[i].clone())
    }

    /// Reads the list without copying it
    pub fn with<R>(&self, read: impl FnOnce(&[Exchange]) -> R) -> R {
        read(&self.inner.lock().unwrap().items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_command() {
        let e = Exchange {
            method: "POST".into(),
            scheme: "http".into(),
            host: "example.com".into(),
            port: 8080,
            path: "/a?b=1".into(),
            request_headers: vec![("Host".into(), "example.com".into()), ("X-A".into(), "it's".into())],
            request_body: b"{}".to_vec(),
            ..Default::default()
        };
        assert_eq!(e.curl(), "curl -X POST -H 'X-A: it'\\''s' --data-binary '{}' 'http://example.com:8080/a?b=1'");
    }

    #[test]
    fn an_exchange_goes_through_json_and_back() {
        let e = Exchange {
            id: 9,
            started: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            method: "POST".into(),
            scheme: "https".into(),
            host: "a.test".into(),
            port: 443,
            path: "/x?y=1".into(),
            version: "HTTP/1.1".into(),
            request_headers: vec![("A".into(), "b".into())],
            request_body: vec![0, 255, 1],
            status: Some(201),
            reason: "Created".into(),
            response_headers: vec![("C".into(), "d".into())],
            response_body: b"{}".to_vec(),
            duration: Some(Duration::from_micros(1500)),
            error: Some("x".into()),
            tunnel: true,
            bytes_up: 5,
            bytes_down: 6,
            open: true,
            sent: true,
            note: Some("n".into()),
            frames: vec![WsFrame { up: true, opcode: 1, data: b"hi".to_vec(), len: 2 }],
            rev: 0,
        };
        let back = Exchange::from_json(&e.to_json()).unwrap();
        assert_eq!(format!("{e:?}"), format!("{back:?}"));
        assert!(Exchange::from_json(&serde_json::json!({"method": "GET"})).is_none());
    }

    #[test]
    fn a_reader_gets_what_changed_and_starts_again_after_a_clear() {
        let store = Store::default();
        let a = store.add(Exchange { path: "/a".into(), ..Default::default() });
        let (v1, epoch, reset, all) = store.changes_since(0, 0);
        assert_eq!((reset, all.len()), (false, 1));
        let b = store.add(Exchange { path: "/b".into(), ..Default::default() });
        store.update(a, |e| e.status = Some(200));
        let (v2, _, _, new) = store.changes_since(v1, epoch);
        assert_eq!(new.iter().map(|e| e.id).collect::<Vec<_>>(), vec![a, b]);
        // nothing new, nothing returned
        assert!(store.changes_since(v2, epoch).3.is_empty());
        store.clear();
        let c = store.add(Exchange::default());
        let (_, epoch2, reset, fresh) = store.changes_since(v2, epoch);
        assert_eq!((reset, fresh.iter().map(|e| e.id).collect::<Vec<_>>()), (true, vec![c]));
        assert_ne!(epoch, epoch2);
    }

    #[test]
    fn a_copy_keeps_the_ids_it_is_given_and_makes_its_own_far_away() {
        let copy = Store::default();
        copy.start_ids_at(1 << 40);
        copy.put(Exchange { id: 7, path: "/seven".into(), ..Default::default() });
        copy.put(Exchange { id: 3, path: "/three".into(), ..Default::default() });
        copy.put(Exchange { id: 7, path: "/seven again".into(), ..Default::default() });
        assert_eq!(copy.with(|i| i.iter().map(|e| (e.id, e.path.clone())).collect::<Vec<_>>()), vec![(3, "/three".to_string()), (7, "/seven again".to_string())]);
        assert_eq!(copy.add(Exchange::default()), 1 << 40);
    }

    #[test]
    fn paused_traffic_is_not_kept() {
        let store = Store::default();
        let a = store.capture(Exchange::default());
        store.set_paused(true);
        let b = store.capture(Exchange::default());
        store.update(b, |e| e.status = Some(200));
        store.set_paused(false);
        let c = store.capture(Exchange::default());
        assert!(a < b && b < c);
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn store_updates_by_id() {
        let store = Store::default();
        let a = store.add(Exchange::default());
        let b = store.add(Exchange::default());
        store.update(b, |e| e.status = Some(200));
        assert_eq!(store.get(a).unwrap().status, None);
        assert_eq!(store.get(b).unwrap().status, Some(200));
        assert_eq!(store.len(), 2);
    }
}

//! What the proxy does to traffic: block it, answer it from a file, send it elsewhere, change
//! it, slow it down, or stop it at a breakpoint so that it can be edited by hand.
//!
//! Rules are kept in `~/.config/aetherpost/rules.toml` and apply as they are changed.

use std::sync::{Condvar, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::exchange::{Headers, header};

/// How long a message waits at a breakpoint before it goes on unchanged
const PAUSE_LIMIT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Request,
    Response,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// Answer at once with this status, sending nothing on
    Block { status: u16 },
    /// Answer with a file, or from a folder by the path of the request
    MapLocal { file: String },
    /// Send to another server: `https://staging.example.com:8443`, with an optional path in front
    MapRemote { to: String },
    /// Connect to this address instead of finding the host (`127.0.0.1`, `10.0.0.5:8080`)
    Resolve { address: String },
    SetHeader { on: Side, name: String, value: String },
    RemoveHeader { on: Side, name: String },
    /// Replace text in the body (a compressed body is decoded first)
    ReplaceBody { on: Side, find: String, replace: String },
    SetStatus { status: u16 },
    /// A pause before the request goes on, and a limit on how fast the answer comes back
    Throttle { kbps: u32, latency_ms: u32 },
    Breakpoint { request: bool, response: bool },
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Action::Block { .. } => "Block",
            Action::MapLocal { .. } => "Map local",
            Action::MapRemote { .. } => "Map remote",
            Action::Resolve { .. } => "Host address",
            Action::SetHeader { .. } => "Set header",
            Action::RemoveHeader { .. } => "Remove header",
            Action::ReplaceBody { .. } => "Replace in body",
            Action::SetStatus { .. } => "Set status",
            Action::Throttle { .. } => "Throttle",
            Action::Breakpoint { .. } => "Breakpoint",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub name: String,
    pub enabled: bool,
    /// Empty: any method
    pub method: String,
    /// Empty: any host. `*` stands for any text: `*.example.com`
    pub host: String,
    /// Empty: any path. Matched against the path and query: `/api/*`
    pub path: String,
    pub action: Action,
}

impl Default for Rule {
    fn default() -> Self {
        Rule { name: String::new(), enabled: true, method: String::new(), host: String::new(), path: String::new(), action: Action::Breakpoint { request: true, response: true } }
    }
}

/// Matches with `*` for any text, ignoring case
pub fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.to_lowercase().chars().collect(), text.to_lowercase().chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

impl Rule {
    pub fn matches(&self, method: &str, host: &str, path: &str) -> bool {
        self.enabled
            && (self.method.trim().is_empty() || self.method.trim().eq_ignore_ascii_case(method))
            && (self.host.trim().is_empty() || glob(self.host.trim(), host))
            && (self.path.trim().is_empty() || glob(self.path.trim(), path))
    }

    /// One line saying what it is for
    pub fn summary(&self) -> String {
        let mut what = vec![];
        if !self.method.trim().is_empty() {
            what.push(self.method.trim().to_uppercase());
        }
        what.push(format!("{}{}", if self.host.trim().is_empty() { "any host" } else { self.host.trim() }, self.path.trim()));
        format!("{}: {}", self.action.label(), what.join(" "))
    }
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    #[serde(default)]
    rule: Vec<Rule>,
}

pub fn load() -> Vec<Rule> {
    std::fs::read_to_string(crate::config::dir().join("rules.toml")).ok().and_then(|t| toml::from_str::<File>(&t).ok()).map(|f| f.rule).unwrap_or_default()
}

pub fn save(rules: &[Rule]) -> std::io::Result<()> {
    std::fs::create_dir_all(crate::config::dir())?;
    let text = toml::to_string_pretty(&File { rule: rules.to_vec() }).map_err(std::io::Error::other)?;
    std::fs::write(crate::config::dir().join("rules.toml"), text)
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        418 => "I'm a teapot",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
        Some("json") => "application/json",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("xml") => "application/xml",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// A complete answer made here
pub struct Local {
    pub status: u16,
    pub headers: Headers,
    pub body: Vec<u8>,
    pub rule: String,
}

fn rule_name(r: &Rule) -> String {
    if r.name.trim().is_empty() { r.summary() } else { r.name.trim().to_string() }
}

/// The answer a Block or Map local rule gives, if one applies
pub fn local_answer(matched: &[Rule], path: &str) -> Option<Result<Local, String>> {
    for rule in matched {
        match &rule.action {
            Action::Block { status } => {
                let body = format!("Blocked by Aetherpost: {}\n", rule_name(rule)).into_bytes();
                return Some(Ok(Local {
                    status: *status,
                    headers: vec![("Content-Type".into(), "text/plain".into())],
                    body,
                    rule: rule_name(rule),
                }));
            }
            Action::MapLocal { file } => {
                let base = std::path::PathBuf::from(file.trim());
                let target = if base.is_dir() {
                    let relative = path.split(['?', '#']).next().unwrap_or("").trim_start_matches('/');
                    if relative.split('/').any(|part| part == "..") {
                        return Some(Err("a path with .. is not served".into()));
                    }
                    let joined = base.join(if relative.is_empty() { "index.html" } else { relative });
                    if joined.is_dir() { joined.join("index.html") } else { joined }
                } else {
                    base
                };
                return Some(match std::fs::read(&target) {
                    Ok(body) => Ok(Local {
                        status: 200,
                        headers: vec![("Content-Type".into(), content_type(&target.to_string_lossy()).into())],
                        body,
                        rule: rule_name(rule),
                    }),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Local {
                        status: 404,
                        headers: vec![("Content-Type".into(), "text/plain".into())],
                        body: format!("Aetherpost: {} is not there\n", target.display()).into_bytes(),
                        rule: rule_name(rule),
                    }),
                    Err(e) => Err(format!("cannot read {}: {e}", target.display())),
                });
            }
            _ => {}
        }
    }
    None
}

/// Where a request goes after Map remote: scheme, host, port and the new path
pub fn remap(matched: &[Rule], scheme: &str, host: &str, port: u16, path: &str) -> Option<(String, String, u16, String, String)> {
    let rule = matched.iter().find(|r| matches!(r.action, Action::MapRemote { .. }))?;
    let Action::MapRemote { to } = &rule.action else { return None };
    let (s, rest) = to.trim().split_once("://").map_or((scheme.to_string(), to.trim()), |(s, r)| (s.to_ascii_lowercase(), r));
    let (authority, prefix) = rest.find('/').map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    let default = if s == "https" { 443 } else { 80 };
    let (h, p) = match authority.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() && !authority.ends_with(']') => (h.to_string(), p.parse().unwrap_or(default)),
        _ => (authority.to_string(), default),
    };
    if h.is_empty() {
        return Some((scheme.into(), host.into(), port, path.into(), rule_name(rule)));
    }
    Some((s, h, p, format!("{}{path}", prefix.trim_end_matches('/')), rule_name(rule)))
}

pub fn resolve(matched: &[Rule]) -> Option<String> {
    matched.iter().find_map(|r| match &r.action {
        Action::Resolve { address } if !address.trim().is_empty() => Some(address.trim().to_string()),
        _ => None,
    })
}

/// A message that can be changed: the method and path or the status, headers and body
pub struct Message<'a> {
    pub headers: &'a mut Headers,
    pub body: &'a mut Vec<u8>,
    pub status: Option<&'a mut u16>,
}

/// Applies the header and body edits of the rules for this side. Returns the names of the rules that changed something.
pub fn edit(matched: &[Rule], side: Side, msg: &mut Message) -> Vec<String> {
    let mut applied = Vec::new();
    for rule in matched {
        let changed = match &rule.action {
            Action::SetHeader { on, name, value } if *on == side && !name.trim().is_empty() => {
                match msg.headers.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name.trim())) {
                    Some(existing) => existing.1 = value.clone(),
                    None => msg.headers.push((name.trim().to_string(), value.clone())),
                }
                true
            }
            Action::RemoveHeader { on, name } if *on == side => {
                let before = msg.headers.len();
                msg.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name.trim()));
                before != msg.headers.len()
            }
            Action::ReplaceBody { on, find, replace } if *on == side && !find.is_empty() => {
                let (decoded, _) = crate::content::decode(msg.headers, msg.body);
                let text = String::from_utf8_lossy(&decoded).into_owned();
                if text.contains(find.as_str()) {
                    *msg.body = text.replace(find.as_str(), replace).into_bytes();
                    // the body is plain now
                    msg.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("content-encoding"));
                    true
                } else {
                    false
                }
            }
            Action::SetStatus { status } if side == Side::Response => match msg.status.as_deref_mut() {
                Some(s) => {
                    *s = *status;
                    true
                }
                None => false,
            },
            _ => false,
        };
        if changed {
            applied.push(rule_name(rule));
        }
    }
    applied
}

/// Delay before sending, and the time the answer should take for its size
pub fn throttle(matched: &[Rule]) -> Option<(u32, u32)> {
    matched.iter().find_map(|r| match r.action {
        Action::Throttle { kbps, latency_ms } => Some((kbps, latency_ms)),
        _ => None,
    })
}

pub fn transfer_time(bytes: usize, kbps: u32) -> Duration {
    if kbps == 0 {
        return Duration::ZERO;
    }
    Duration::from_secs_f64((bytes as f64 * 8.0 / (f64::from(kbps) * 1000.0)).min(60.0))
}

pub fn breakpoint(matched: &[Rule], side: Side) -> Option<String> {
    matched.iter().find_map(|r| match r.action {
        Action::Breakpoint { request, response } if (side == Side::Request && request) || (side == Side::Response && response) => Some(rule_name(r)),
        _ => None,
    })
}

/// A message held at a breakpoint, for the user to change
#[derive(Clone, Debug)]
pub struct Pause {
    pub id: u64,
    pub side: Side,
    pub rule: String,
    pub host: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub headers: Headers,
    pub body: Vec<u8>,
}

pub enum Decision {
    Continue(Pause),
    Abort,
}

struct Slot {
    pause: Pause,
    decision: Option<Decision>,
}

/// The rules in force, and what is held at a breakpoint
pub struct Engine {
    rules: RwLock<Vec<Rule>>,
    slots: Mutex<Vec<Slot>>,
    wake: Condvar,
}

impl Engine {
    pub fn new(rules: Vec<Rule>) -> Engine {
        Engine { rules: RwLock::new(rules), slots: Mutex::new(Vec::new()), wake: Condvar::new() }
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.rules.read().unwrap().clone()
    }

    pub fn set_rules(&self, rules: Vec<Rule>) {
        *self.rules.write().unwrap() = rules;
    }

    pub fn matching(&self, method: &str, host: &str, path: &str) -> Vec<Rule> {
        self.rules.read().unwrap().iter().filter(|r| r.matches(method, host, path)).cloned().collect()
    }

    /// Holds the message until `decide` is called for it
    pub fn pause(&self, pause: Pause) -> Decision {
        let (id, side) = (pause.id, pause.side);
        let mut slots = self.slots.lock().unwrap();
        slots.push(Slot { decision: None, pause: pause.clone() });
        let started = std::time::Instant::now();
        loop {
            let position = slots.iter().position(|s| s.pause.id == id && s.pause.side == side);
            let Some(i) = position else { return Decision::Continue(pause) };
            if let Some(decision) = slots[i].decision.take() {
                slots.remove(i);
                return decision;
            }
            let left = PAUSE_LIMIT.saturating_sub(started.elapsed());
            if left.is_zero() {
                slots.remove(i);
                return Decision::Continue(pause);
            }
            slots = self.wake.wait_timeout(slots, left).unwrap().0;
        }
    }

    pub fn paused(&self) -> Vec<Pause> {
        self.slots.lock().unwrap().iter().filter(|s| s.decision.is_none()).map(|s| s.pause.clone()).collect()
    }

    pub fn decide(&self, id: u64, side: Side, decision: Decision) {
        let mut slots = self.slots.lock().unwrap();
        if let Some(slot) = slots.iter_mut().find(|s| s.pause.id == id && s.pause.side == side) {
            slot.decision = Some(decision);
        }
        self.wake.notify_all();
    }
}

/// The headers as lines of `Name: value`, to edit as text, and back
pub fn headers_text(headers: &Headers) -> String {
    headers.iter().map(|(n, v)| format!("{n}: {v}")).collect::<Vec<_>>().join("\n")
}

pub fn parse_headers(text: &str) -> Headers {
    text.lines().filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_string(), v.trim().to_string())).filter(|(n, _)| !n.is_empty()).collect()
}

/// Whether a header says the body is JSON, for laying it out
pub fn is_json(headers: &Headers) -> bool {
    header(headers, "content-type").is_some_and(|t| t.to_ascii_lowercase().contains("json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(host: &str, path: &str, action: Action) -> Rule {
        Rule { host: host.into(), path: path.into(), action, ..Default::default() }
    }

    #[test]
    fn globs() {
        assert!(glob("*.example.com", "API.example.com"));
        assert!(!glob("*.example.com", "example.com"));
        assert!(glob("/api/*", "/api/users?x=1"));
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b", "abc"));
    }

    #[test]
    fn matching_by_method_host_and_path() {
        let mut r = rule("*.test", "/api/*", Action::Block { status: 403 });
        r.method = "post".into();
        assert!(r.matches("POST", "x.test", "/api/a"));
        assert!(!r.matches("GET", "x.test", "/api/a"));
        assert!(!r.matches("POST", "x.test", "/other"));
        r.enabled = false;
        assert!(!r.matches("POST", "x.test", "/api/a"));
    }

    #[test]
    fn block_and_map_local() {
        let block = [rule("", "", Action::Block { status: 451 })];
        let Local { status, body, .. } = local_answer(&block, "/").unwrap().unwrap();
        assert_eq!(status, 451);
        assert!(String::from_utf8(body).unwrap().contains("Blocked"));

        let dir = std::env::temp_dir().join(format!("aetherpost-rules-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.json"), "{}").unwrap();
        let map = [rule("", "", Action::MapLocal { file: dir.display().to_string() })];
        let a = local_answer(&map, "/sub/a.json?x=1").unwrap().unwrap();
        assert_eq!((a.status, a.body.as_slice()), (200, &b"{}"[..]));
        assert_eq!(header(&a.headers, "content-type"), Some("application/json"));
        assert_eq!(local_answer(&map, "/missing").unwrap().unwrap().status, 404);
        assert!(local_answer(&map, "/../etc/passwd").unwrap().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn map_remote_and_resolve() {
        let m = [rule("", "", Action::MapRemote { to: "https://staging.test:8443/v2/".into() })];
        let (scheme, host, port, path, _) = remap(&m, "http", "prod.test", 80, "/users?x=1").unwrap();
        assert_eq!((scheme.as_str(), host.as_str(), port, path.as_str()), ("https", "staging.test", 8443, "/v2/users?x=1"));
        let m = [rule("", "", Action::MapRemote { to: "localhost:3000".into() })];
        let (scheme, host, port, path, _) = remap(&m, "http", "prod.test", 80, "/a").unwrap();
        assert_eq!((scheme.as_str(), host.as_str(), port, path.as_str()), ("http", "localhost", 3000, "/a"));
        assert_eq!(resolve(&[rule("", "", Action::Resolve { address: "127.0.0.1:9".into() })]).as_deref(), Some("127.0.0.1:9"));
    }

    #[test]
    fn edits_headers_bodies_and_status() {
        let rules = [
            rule("", "", Action::SetHeader { on: Side::Response, name: "x-a".into(), value: "1".into() }),
            rule("", "", Action::SetHeader { on: Side::Response, name: "Server".into(), value: "ours".into() }),
            rule("", "", Action::RemoveHeader { on: Side::Response, name: "X-Gone".into() }),
            rule("", "", Action::ReplaceBody { on: Side::Response, find: "old".into(), replace: "new".into() }),
            rule("", "", Action::SetStatus { status: 503 }),
            rule("", "", Action::SetHeader { on: Side::Request, name: "X-Req".into(), value: "no".into() }),
        ];
        let mut headers = vec![("Server".to_string(), "theirs".to_string()), ("X-Gone".to_string(), "y".to_string())];
        let mut body = b"an old body".to_vec();
        let mut status = 200;
        let applied = edit(&rules, Side::Response, &mut Message { headers: &mut headers, body: &mut body, status: Some(&mut status) });
        assert_eq!(applied.len(), 5);
        assert_eq!(status, 503);
        assert_eq!(body, b"an new body");
        assert_eq!(header(&headers, "server"), Some("ours"));
        assert_eq!(header(&headers, "x-a"), Some("1"));
        assert_eq!(header(&headers, "x-gone"), None);
        assert_eq!(header(&headers, "x-req"), None);
    }

    #[test]
    fn a_compressed_body_is_decoded_to_be_edited() {
        use std::io::Write;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(b"hello old").unwrap();
        let mut headers = vec![("Content-Encoding".to_string(), "gzip".to_string())];
        let mut body = enc.finish().unwrap();
        let rules = [rule("", "", Action::ReplaceBody { on: Side::Response, find: "old".into(), replace: "new".into() })];
        edit(&rules, Side::Response, &mut Message { headers: &mut headers, body: &mut body, status: None });
        assert_eq!(body, b"hello new");
        assert_eq!(header(&headers, "content-encoding"), None);
    }

    #[test]
    fn throttle_time() {
        assert_eq!(transfer_time(125_000, 1000), Duration::from_secs(1));
        assert_eq!(transfer_time(10, 0), Duration::ZERO);
    }

    #[test]
    fn a_breakpoint_waits_for_a_decision() {
        let engine = std::sync::Arc::new(Engine::new(vec![]));
        let pause = Pause { id: 7, side: Side::Request, rule: "r".into(), host: "h".into(), method: "GET".into(), path: "/".into(), status: 0, headers: vec![], body: vec![] };
        let waiting = {
            let (engine, pause) = (engine.clone(), pause.clone());
            std::thread::spawn(move || engine.pause(pause))
        };
        for _ in 0..100 {
            if !engine.paused().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(engine.paused().len(), 1);
        let mut edited = pause;
        edited.path = "/changed".into();
        engine.decide(7, Side::Request, Decision::Continue(edited));
        match waiting.join().unwrap() {
            Decision::Continue(p) => assert_eq!(p.path, "/changed"),
            Decision::Abort => panic!("it continues"),
        }
        assert!(engine.paused().is_empty());
    }

    #[test]
    fn headers_as_text() {
        let h = vec![("A".to_string(), "1".to_string()), ("B".to_string(), "x: y".to_string())];
        assert_eq!(parse_headers(&headers_text(&h)), h);
    }

    #[test]
    fn rules_round_trip_in_toml() {
        let rules = vec![
            rule("a.test", "", Action::Block { status: 403 }),
            rule("", "/x", Action::SetHeader { on: Side::Request, name: "A".into(), value: "b".into() }),
            rule("", "", Action::Throttle { kbps: 64, latency_ms: 300 }),
        ];
        let text = toml::to_string_pretty(&File { rule: rules.clone() }).unwrap();
        assert_eq!(toml::from_str::<File>(&text).unwrap().rule, rules, "{text}");
    }
}

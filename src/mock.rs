//! A mock server: answers requests from routes made by hand or from an OpenAPI description, so
//! that a client can be built before the real server exists. Every request that arrives is
//! recorded in the store, like anything else the app sees.

use std::collections::BTreeMap;
use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde_json::Value;

use crate::exchange::{Exchange, Store, header};
use crate::proxy::{read_body, read_head};

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Route {
    /// `*` is any method
    pub method: String,
    /// Segments, where `{name}` is any one segment (its value can be used in the body as
    /// `{{name}}`) and a last `*` is anything that follows
    pub path: String,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub delay_ms: u64,
}

impl Default for Route {
    fn default() -> Self {
        Route { method: "*".into(), path: "/".into(), status: 200, headers: BTreeMap::new(), body: String::new(), delay_ms: 0 }
    }
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    route: Vec<Route>,
}

/// Routes from a TOML file of `[[route]]` tables
pub fn from_toml(text: &str) -> Result<Vec<Route>, String> {
    toml::from_str::<File>(text).map(|f| f.route).map_err(|e| format!("The routes could not be read: {e}"))
}

/// One route for each operation of an OpenAPI 3 description (JSON or YAML): the first success answer,
/// with its example, or one made from its schema
pub fn from_openapi(source: &str) -> Result<Vec<Route>, String> {
    let v: Value = crate::import::json_or_yaml(source)?;
    if v.get("openapi").is_none() {
        return Err("This is not an OpenAPI 3 description".into());
    }
    let mut routes = Vec::new();
    for (path, item) in v["paths"].as_object().into_iter().flatten() {
        for method in ["get", "put", "post", "delete", "options", "head", "patch"] {
            let Some(op) = item.get(method) else { continue };
            let responses = op["responses"].as_object();
            let (code, response) = responses
                .and_then(|r| r.iter().find(|(k, _)| k.starts_with('2')).or_else(|| r.iter().next()))
                .map_or((200, Value::Null), |(k, r)| (k.parse().unwrap_or(200), r.clone()));
            let response = response["$ref"].as_str().and_then(|r| r.strip_prefix('#')).and_then(|r| v.pointer(r)).unwrap_or(&response).clone();
            let mut route = Route { method: method.to_ascii_uppercase(), path: path.clone(), status: code, ..Default::default() };
            if let Some(json) = response.pointer("/content/application~1json") {
                let example = json.get("example").cloned().unwrap_or_else(|| crate::import::sample(&v, &json["schema"], 0));
                route.body = serde_json::to_string_pretty(&example).unwrap_or_default();
                route.headers.insert("Content-Type".into(), "application/json".into());
            }
            routes.push(route);
        }
    }
    Ok(routes)
}

/// The values of the `{name}` segments if the route matches
fn matches(route: &Route, method: &str, path: &str) -> Option<BTreeMap<String, String>> {
    if route.method != "*" && !route.method.eq_ignore_ascii_case(method) {
        return None;
    }
    let (wanted, got): (Vec<&str>, Vec<&str>) = (route.path.trim_matches('/').split('/').collect(), path.trim_matches('/').split('/').collect());
    let mut found = BTreeMap::new();
    for (i, w) in wanted.iter().enumerate() {
        if *w == "*" && i == wanted.len() - 1 {
            return Some(found);
        }
        let g = got.get(i)?;
        match w.strip_prefix('{').and_then(|w| w.strip_suffix('}')) {
            Some(name) => drop(found.insert(name.to_string(), (*g).to_string())),
            None if w == g => {}
            None => return None,
        }
    }
    (wanted.len() == got.len()).then_some(found)
}

fn fill(text: &str, values: &BTreeMap<String, String>) -> String {
    values.iter().fold(text.to_string(), |t, (k, v)| t.replace(&format!("{{{{{k}}}}}"), v))
}

/// The answer for a request: the first route that matches, or 404 with the routes there are
pub fn answer(routes: &[Route], method: &str, path: &str) -> (u16, BTreeMap<String, String>, String, u64) {
    let path = path.split(['?', '#']).next().unwrap_or("/");
    let mut cors: BTreeMap<String, String> = [("Access-Control-Allow-Origin", "*"), ("Access-Control-Allow-Headers", "*"), ("Access-Control-Allow-Methods", "*")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    for route in routes {
        if let Some(values) = matches(route, method, path) {
            let mut headers = cors;
            headers.extend(route.headers.clone());
            if !headers.keys().any(|k| k.eq_ignore_ascii_case("content-type")) && !route.body.is_empty() {
                let kind = if route.body.trim_start().starts_with(['{', '[']) { "application/json" } else { "text/plain" };
                headers.insert("Content-Type".into(), kind.into());
            }
            return (route.status, headers, fill(&route.body, &values), route.delay_ms);
        }
    }
    // a browser's preflight is answered even where nothing is written for it
    if method.eq_ignore_ascii_case("OPTIONS") {
        return (204, cors, String::new(), 0);
    }
    cors.insert("Content-Type".into(), "application/json".into());
    let known: Vec<String> = routes.iter().map(|r| format!("{} {}", r.method, r.path)).collect();
    (404, cors, serde_json::json!({"error": "no route matches", "method": method, "path": path, "routes": known}).to_string(), 0)
}

pub struct Mock {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Mock {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops accepting. A request being answered is finished.
    pub fn stop(&self) {
        if !self.stop.swap(true, Ordering::SeqCst) {
            // the accepting thread is waiting for a connection: this one wakes it
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(500));
        }
    }

    pub fn start(addr: &str, routes: Vec<Route>, store: Store) -> io::Result<Mock> {
        let listener = TcpListener::bind(addr)?;
        let local = listener.local_addr()?;
        let routes = Arc::new(routes);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let (routes, store) = (routes.clone(), store.clone());
                std::thread::spawn(move || {
                    let _ = serve(stream, &routes, &store);
                });
            }
        });
        Ok(Mock { addr: local, stop })
    }
}

fn serve(stream: TcpStream, routes: &[Route], store: &Store) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    while let Some((first, headers)) = read_head(&mut reader)? {
        let mut parts = first.split_whitespace();
        let (method, target) = (parts.next().unwrap_or("GET").to_string(), parts.next().unwrap_or("/").to_string());
        let body = read_body(&mut reader, &headers, false)?;
        let began = std::time::Instant::now();
        let (status, reply_headers, text, delay) = answer(routes, &method, &target);
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        let reason = match status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            404 => "Not Found",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            500 => "Internal Server Error",
            _ => "",
        };
        let close = header(&headers, "connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
        let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
        for (k, v) in &reply_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\nConnection: {}\r\n\r\n", text.len(), if close { "close" } else { "keep-alive" }));
        out.write_all(head.as_bytes())?;
        if method != "HEAD" {
            out.write_all(text.as_bytes())?;
        }
        out.flush()?;
        let host = header(&headers, "host").unwrap_or("mock").to_string();
        let (name, port) = host.rsplit_once(':').map_or((host.clone(), 80), |(n, p)| (n.to_string(), p.parse().unwrap_or(80)));
        store.add(Exchange {
            started: Some(SystemTime::now()),
            method,
            scheme: "http".into(),
            host: name,
            port,
            path: target,
            version: "HTTP/1.1".into(),
            request_headers: headers,
            request_body: body,
            status: Some(status),
            reason: reason.into(),
            response_headers: reply_headers.into_iter().collect(),
            response_body: text.into_bytes(),
            duration: Some(began.elapsed().max(Duration::from_micros(1))),
            note: Some("Answered by the mock server".into()),
            ..Default::default()
        });
        if close {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn get(addr: SocketAddr, method: &str, path: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: mock.test\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn routes_match_by_method_and_segments() {
        let r = Route { method: "GET".into(), path: "/users/{id}/posts".into(), ..Default::default() };
        assert_eq!(matches(&r, "get", "/users/42/posts").unwrap()["id"], "42");
        assert!(matches(&r, "POST", "/users/42/posts").is_none());
        assert!(matches(&r, "GET", "/users/42").is_none());
        assert!(matches(&r, "GET", "/users/42/posts/9").is_none());
        let any = Route { path: "/static/*".into(), ..Default::default() };
        assert!(matches(&any, "PUT", "/static/a/b.css").is_some());
        assert!(matches(&any, "PUT", "/other").is_none());
    }

    #[test]
    fn a_server_answers_from_routes_and_records_what_it_gets() {
        let routes = from_toml(
            r#"
            [[route]]
            method = "GET"
            path = "/users/{id}"
            body = '{"id": "{{id}}", "name": "ada"}'
            [[route]]
            method = "POST"
            path = "/users"
            status = 201
            headers = { Location = "/users/7" }
            "#,
        )
        .unwrap();
        let store = Store::default();
        let mock = Mock::start("127.0.0.1:0", routes, store.clone()).unwrap();
        let ok = get(mock.addr(), "GET", "/users/42?x=1");
        assert!(ok.starts_with("HTTP/1.1 200 OK"), "{ok}");
        assert!(ok.contains("Content-Type: application/json") && ok.ends_with(r#"{"id": "42", "name": "ada"}"#), "{ok}");
        assert!(ok.contains("Access-Control-Allow-Origin: *"));
        let created = get(mock.addr(), "POST", "/users");
        assert!(created.starts_with("HTTP/1.1 201") && created.contains("Location: /users/7"), "{created}");
        let missing = get(mock.addr(), "GET", "/nope");
        assert!(missing.starts_with("HTTP/1.1 404") && missing.contains("GET /users/{id}"), "{missing}");
        assert!(get(mock.addr(), "OPTIONS", "/anything").starts_with("HTTP/1.1 204"));
        assert_eq!(store.len(), 4);
        let first = store.get(1).unwrap();
        assert_eq!((first.method.as_str(), first.path.as_str(), first.status), ("GET", "/users/42?x=1", Some(200)));
    }

    #[test]
    fn a_stopped_server_stops_listening() {
        let mock = Mock::start("127.0.0.1:0", vec![Route::default()], Store::default()).unwrap();
        let addr = mock.addr();
        assert!(get(addr, "GET", "/").starts_with("HTTP/1.1 200"));
        drop(mock);
        std::thread::sleep(Duration::from_millis(100));
        assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err());
    }

    #[test]
    fn routes_come_from_an_openapi_description() {
        let routes = from_openapi(
            r##"{"openapi":"3.0.0","paths":{"/pets/{id}":{"get":{"responses":{"404":{"description":"no"},"200":{"content":{"application/json":{"schema":{"type":"object","properties":{"name":{"type":"string","example":"rex"},"age":{"type":"integer"}}}}}}}}},
                 "/ping":{"post":{"responses":{"204":{"description":"ok"}}}}}}"##,
        )
        .unwrap();
        assert_eq!(routes.len(), 2);
        let (status, headers, body, _) = answer(&routes, "GET", "/pets/3");
        assert_eq!(status, 200);
        assert_eq!(headers["Content-Type"], "application/json");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!((v["name"].as_str(), v["age"].as_i64()), (Some("rex"), Some(0)));
        assert_eq!(answer(&routes, "POST", "/ping").0, 204);
        assert!(from_openapi("{}").is_err());
    }
}

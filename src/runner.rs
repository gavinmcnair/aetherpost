//! Running requests with their scripts, one after the other: the collection runner. The same
//! step is what the window does for a single request, so a script means the same everywhere.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::client;
use crate::exchange::Exchange;
use crate::request::{Header, Request, Resolved};
use crate::script::{self, Scope, ScriptRequest, ScriptResponse, TestResult};
use crate::tls::Tls;
use crate::workspace::{Node, Workspace};

/// What happened to one request
#[derive(Clone, Debug, Default)]
pub struct Step {
    pub name: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub duration: Duration,
    pub tests: Vec<TestResult>,
    pub logs: Vec<String>,
    /// Why nothing could be sent or run: a script mistake, an unknown variable, no connection
    pub error: Option<String>,
    pub exchange: Option<Exchange>,
}

impl Step {
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.tests.iter().any(|t| !t.passed)
    }
}

/// The answer of `pm.sendRequest`, made with the same client as everything else
fn script_send(tls: Arc<Tls>) -> Rc<dyn Fn(&str) -> String> {
    Rc::new(move |text: &str| {
        let reply = |v: serde_json::Value| v.to_string();
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return reply(serde_json::json!({"error": "unreadable request"})) };
        let field = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let headers = v["headers"].as_array().into_iter().flatten().filter_map(|h| Some((h[0].as_str()?.to_string(), h[1].as_str()?.to_string()))).collect();
        let resolved = Resolved { method: field("method"), url: field("url"), headers, body: field("body").into_bytes() };
        let e = client::send(&resolved, &tls, true);
        if let Some(error) = &e.error {
            return reply(serde_json::json!({ "error": error }));
        }
        reply(serde_json::to_value(response_of(&e)).unwrap_or_default())
    })
}

fn response_of(e: &Exchange) -> ScriptResponse {
    ScriptResponse {
        code: e.status.unwrap_or(0),
        status: e.reason.clone(),
        headers: e.response_headers.clone(),
        body: String::from_utf8_lossy(&crate::content::decode(&e.response_headers, &e.response_body).0).into_owned(),
        time: e.duration.map_or(0, |d| d.as_millis() as u64),
    }
}

/// Runs one request: its script, the sending, then its tests. `scope` carries the variables from
/// one request to the next. The second value is the name of the request a script asked to run
/// next (empty: stop).
pub fn step(request: &Request, scope: &mut Scope, tls: &Arc<Tls>, follow_redirects: bool) -> (Step, Option<String>) {
    let mut out = Step { name: request.name.clone(), method: request.method.clone(), url: request.url.clone(), ..Default::default() };
    let before = ScriptRequest {
        method: request.method.clone(),
        url: request.url.clone(),
        headers: request.headers.iter().filter(|h| h.enabled).map(|h| (h.name.clone(), h.value.clone())).collect(),
        body: request.body.clone(),
    };
    let send = script_send(tls.clone());
    let pre = script::run(&request.pre_script, "prerequest", &request.name, &before, None, scope, send.clone());
    out.logs = pre.logs.clone();
    if let Some(error) = pre.error {
        out.error = Some(format!("The pre-request script failed: {error}"));
        return (out, None);
    }
    *scope = pre.scope;
    let mut edited = request.clone();
    (edited.method, edited.url, edited.body) = (pre.request.method.clone(), pre.request.url.clone(), pre.request.body.clone());
    edited.headers = pre.request.headers.iter().map(|(n, v)| Header { name: n.clone(), value: v.clone(), enabled: true }).collect();
    let mut next = pre.next;
    if let crate::request::Auth::OAuth2(cfg) = &edited.auth {
        match crate::oauth::token(&cfg.filled(&scope.variables()), tls) {
            Ok(t) => edited.auth = crate::request::Auth::Bearer { token: t.access },
            Err(e) => {
                out.error = Some(format!("The login failed: {e}"));
                return (out, next);
            }
        }
    }
    let resolved = match edited.resolve(&scope.variables()) {
        Ok(r) => r,
        Err(names) => {
            out.error = Some(format!("Nothing was sent: no value for {}", crate::request::describe_missing(&names)));
            return (out, next);
        }
    };
    out.method = resolved.method.clone();
    out.url = resolved.url.clone();
    let exchange = client::send(&resolved, tls, follow_redirects);
    out.status = exchange.status;
    out.duration = exchange.duration.unwrap_or_default();
    if let Some(error) = &exchange.error {
        out.error = Some(error.clone());
        out.exchange = Some(exchange);
        return (out, next);
    }
    let response = response_of(&exchange);
    let after = ScriptRequest { method: resolved.method.clone(), url: resolved.url.clone(), headers: resolved.headers.clone(), body: String::from_utf8_lossy(&resolved.body).into_owned() };
    let test = script::run(&request.test_script, "test", &request.name, &after, Some(&response), scope, send);
    out.logs.extend(test.logs);
    out.tests = test.tests;
    match test.error {
        Some(error) => out.error = Some(format!("The test script failed: {error}")),
        None => *scope = test.scope,
    }
    next = test.next.or(next);
    out.exchange = Some(exchange);
    (out, next)
}

/// The requests below a path, in the order the files are in. A request file is a list of one.
pub fn collect(ws: &Workspace, path: &std::path::Path) -> Vec<Request> {
    fn walk(ws: &Workspace, nodes: &[Node], out: &mut Vec<Request>) {
        for node in nodes {
            match node {
                Node::Folder { children, .. } => walk(ws, children, out),
                Node::Request { path, .. } => out.extend(ws.load_request(path).ok()),
            }
        }
    }
    if path.is_file() {
        return ws.load_request(path).into_iter().collect();
    }
    let mut out = Vec::new();
    let mut nodes = ws.tree();
    // only what is below the path asked for
    if path != ws.root {
        nodes = tree_below(ws, path);
    }
    walk(ws, &nodes, &mut out);
    out
}

fn tree_below(ws: &Workspace, path: &std::path::Path) -> Vec<Node> {
    fn find(nodes: Vec<Node>, path: &std::path::Path) -> Option<Vec<Node>> {
        for node in nodes {
            if let Node::Folder { path: p, children, .. } = node {
                if p == path {
                    return Some(children);
                }
                if let Some(found) = find(children, path) {
                    return Some(found);
                }
            }
        }
        None
    }
    find(ws.tree(), path).unwrap_or_default()
}

/// Runs the requests in order, `iterations` times over. A script's `setNextRequest` jumps to a
/// request by name, or stops with an empty name. `each` is called after every step.
pub fn run(requests: &[Request], scope: &mut Scope, tls: &Arc<Tls>, iterations: usize, mut each: impl FnMut(&Step)) -> Vec<Step> {
    let mut steps = Vec::new();
    let limit = requests.len().max(1) * iterations.max(1) * 20;
    'rounds: for _ in 0..iterations.max(1) {
        let mut at = 0;
        while at < requests.len() {
            if steps.len() >= limit {
                break 'rounds;
            }
            let (done, next) = step(&requests[at], scope, tls, true);
            each(&done);
            steps.push(done);
            at = match next.as_deref() {
                None => at + 1,
                Some("") => continue 'rounds,
                Some(name) => requests.iter().position(|r| r.name == name).unwrap_or(requests.len()),
            };
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A server that answers JSON: `/login` gives a token, `/me` wants it
    fn server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let (code, body) = if req.starts_with("POST /login") {
                        ("200 OK", r#"{"token":"s3cret"}"#)
                    } else if req.starts_with("GET /me") && req.contains("Bearer s3cret") {
                        ("200 OK", r#"{"name":"ada"}"#)
                    } else {
                        ("401 Unauthorized", r#"{"error":"no"}"#)
                    };
                    let _ = write!(stream, "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        format!("http://{addr}")
    }

    fn tls() -> Arc<Tls> {
        Tls::new(None, Default::default())
    }

    #[test]
    fn a_login_passes_its_token_to_the_next_request() {
        let base = server();
        let login = Request {
            name: "Login".into(),
            method: "POST".into(),
            url: "{{base}}/login".into(),
            body: "{}".into(),
            test_script: "pm.test('has a token', () => pm.expect(pm.response.json().token).to.be.a('string')); pm.environment.set('token', pm.response.json().token);".into(),
            ..Default::default()
        };
        let me = Request {
            name: "Me".into(),
            url: "{{base}}/me".into(),
            auth: crate::request::Auth::Bearer { token: "{{token}}".into() },
            pre_script: "pm.request.headers.add({key: 'X-Run', value: 'yes'});".into(),
            test_script: "pm.test('is ada', () => pm.expect(pm.response.json().name).to.equal('ada'));".into(),
            ..Default::default()
        };
        let mut scope = Scope::default();
        scope.environment.insert("base".into(), base);
        let mut seen = 0;
        let steps = run(&[login, me], &mut scope, &tls(), 1, |_| seen += 1);
        assert_eq!(seen, 2);
        assert!(steps.iter().all(|s| !s.failed()), "{steps:#?}");
        assert_eq!(steps[1].status, Some(200));
        let sent = steps[1].exchange.as_ref().unwrap();
        assert!(sent.request_headers.iter().any(|(n, v)| n == "X-Run" && v == "yes"));
        assert_eq!(scope.environment["token"], "s3cret");
    }

    /// A server that answers with the Authorization header it was sent
    fn echo_auth_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let auth = req.lines().find_map(|l| l.strip_prefix("Authorization: ")).unwrap_or("none").to_string();
                    let body = format!(r#"{{"auth":"{auth}"}}"#);
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn an_oauth_login_gets_a_token_before_the_request_is_sent() {
        let tokens = crate::oauth::tests::token_server(3600);
        let api = echo_auth_server();
        let login = |id: &str| crate::request::Auth::OAuth2(crate::oauth::OAuth2 { token_url: "{{token_url}}".into(), client_id: id.into(), client_secret: if id == "bad" { String::new() } else { "s".into() }, ..Default::default() });
        let request = |id: &str| Request {
            name: "Who".into(),
            url: format!("{api}/who"),
            auth: login(id),
            test_script: "pm.test('sent the token', () => pm.expect(pm.response.json().auth).to.equal('Bearer tok0'));".into(),
            ..Default::default()
        };
        let mut scope = Scope::default();
        scope.environment.insert("token_url".into(), tokens.url.clone());
        let steps = run(&[request("runner-ok")], &mut scope, &tls(), 1, |_| {});
        assert!(!steps[0].failed(), "{:?}", steps[0]);
        // a second request with the same login does not ask again
        run(&[request("runner-ok")], &mut scope, &tls(), 1, |_| {});
        assert_eq!(tokens.hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        // a login that is refused stops the request, and says why
        let steps = run(&[request("bad")], &mut scope, &tls(), 1, |_| {});
        assert!(steps[0].error.as_deref().unwrap().contains("The login failed: The token server answered 400"), "{:?}", steps[0].error);
        assert!(steps[0].exchange.is_none());
    }

    #[test]
    fn failures_are_reported_and_missing_variables_stop_a_request() {
        let base = server();
        let bad = Request { name: "Bad".into(), url: format!("{base}/me"), test_script: "pm.test('ok', () => pm.response.to.be.ok);".into(), ..Default::default() };
        let missing = Request { name: "Missing".into(), url: "{{nowhere}}/x".into(), ..Default::default() };
        let broken = Request { name: "Broken".into(), url: format!("{base}/me"), pre_script: "oops(".into(), ..Default::default() };
        let steps = run(&[bad, missing, broken], &mut Scope::default(), &tls(), 1, |_| {});
        assert!(steps[0].failed() && steps[0].error.is_none());
        assert_eq!(steps[0].tests[0].error.as_deref(), Some("expected status 2xx but got 401"));
        assert!(steps[1].error.as_deref().unwrap().contains("{{nowhere}}"));
        assert!(steps[2].error.as_deref().unwrap().starts_with("The pre-request script failed"));
    }

    #[test]
    fn set_next_request_jumps_and_stops() {
        let base = server();
        let make = |name: &str, script: &str| Request { name: name.into(), url: format!("{base}/me"), test_script: script.into(), ..Default::default() };
        let list = [make("A", "pm.setNextRequest('C');"), make("B", ""), make("C", "pm.setNextRequest('');"), make("D", "")];
        let steps = run(&list, &mut Scope::default(), &tls(), 1, |_| {});
        assert_eq!(steps.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["A", "C"]);
        let twice = run(&list[1..2], &mut Scope::default(), &tls(), 2, |_| {});
        assert_eq!(twice.len(), 2);
    }

    #[test]
    fn collect_follows_the_order_of_an_import() {
        let dir = std::env::temp_dir().join(format!("aetherpost-runner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir.clone(), dir.join("secrets.toml"));
        let rq = |n: &str| Request { name: n.into(), url: "http://x.test".into(), ..Default::default() };
        let folder = crate::import::Folder {
            name: "Shop".into(),
            requests: vec![rq("Zebra first"), rq("Apple second")],
            folders: vec![crate::import::Folder { name: "Sub".into(), requests: vec![rq("Inner")], ..Default::default() }],
            ..Default::default()
        };
        let path = ws.import(&dir, &folder).unwrap();
        let names = |p: &std::path::Path| collect(&ws, p).iter().map(|r| r.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&path), ["Inner", "Zebra first", "Apple second"]);
        assert_eq!(names(&dir).len(), 3);
        assert_eq!(names(&path.join("Sub")), ["Inner"]);
        // saving a request again keeps its file
        let first = ws.tree();
        let Node::Folder { children, .. } = &first[0] else { panic!() };
        let Node::Request { path: file, name, .. } = children.iter().find(|n| matches!(n, Node::Request { .. })).unwrap() else { panic!() };
        assert_eq!(name, "Zebra first");
        let saved = ws.save_request(&path, Some(file), &rq("Zebra first")).unwrap();
        assert_eq!(&saved, file);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! OAuth 2.0 for a request's login: the client-credentials and password grants, and the
//! authorization-code grant with PKCE (the browser comes back to a port on this computer). A
//! token is kept, in memory, until it runs out; then it is refreshed if there is a way to.

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::client;
use crate::proxy::read_head;
use crate::request::{Resolved, base64, form_decode, form_encode};
use crate::tls::Tls;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    #[default]
    ClientCredentials,
    Password,
    AuthorizationCode,
}

impl Grant {
    pub const ALL: [(Grant, &'static str); 3] = [(Grant::ClientCredentials, "Client credentials"), (Grant::Password, "Password"), (Grant::AuthorizationCode, "Authorization code (PKCE)")];

    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|(g, _)| *g == self).map_or("", |(_, l)| l)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OAuth2 {
    pub grant: Grant,
    pub token_url: String,
    /// Where the browser is sent, for the authorization-code grant
    pub auth_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub scope: String,
    pub username: String,
    pub password: String,
    /// The port the browser comes back to; 8765 if 0
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub access: String,
    pub refresh: Option<String>,
    expires: Option<Instant>,
}

impl Token {
    fn fresh(&self) -> bool {
        self.expires.is_none_or(|e| Instant::now() + Duration::from_secs(30) < e)
    }
}

static CACHE: Mutex<Option<HashMap<String, Token>>> = Mutex::new(None);

impl OAuth2 {
    /// The fields with their variables filled in; a variable that has no value stays as written
    pub fn filled(&self, vars: &crate::variables::Variables) -> OAuth2 {
        let f = |t: &str| vars.fill(t).0;
        OAuth2 {
            grant: self.grant,
            token_url: f(&self.token_url),
            auth_url: f(&self.auth_url),
            client_id: f(&self.client_id),
            client_secret: f(&self.client_secret),
            scope: f(&self.scope),
            username: f(&self.username),
            password: f(&self.password),
            port: self.port,
        }
    }

    fn key(&self) -> String {
        format!("{:?}|{}|{}|{}|{}", self.grant, self.token_url, self.client_id, self.scope, self.username)
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", if self.port == 0 { 8765 } else { self.port })
    }

    /// A token kept from before, if it is still good
    pub fn cached(&self) -> Option<Token> {
        CACHE.lock().ok()?.as_ref()?.get(&self.key()).filter(|t| t.fresh()).cloned()
    }

    fn keep(&self, token: &Token) {
        if let Ok(mut cache) = CACHE.lock() {
            cache.get_or_insert_with(HashMap::new).insert(self.key(), token.clone());
        }
    }

    /// Forgets the token, so that the next one is asked for
    pub fn forget(&self) {
        if let Ok(mut cache) = CACHE.lock() {
            if let Some(c) = cache.as_mut() {
                c.remove(&self.key());
            }
        }
    }
}

fn base64url(data: &[u8]) -> String {
    base64(data).replace('+', "-").replace('/', "_").trim_end_matches('=').to_string()
}

fn random_text() -> String {
    base64url(&crate::ws::random_bytes::<32>())
}

/// Asks the token endpoint, with the parameters of a grant
fn ask(cfg: &OAuth2, tls: &Tls, mut params: Vec<(&str, String)>) -> Result<Token, String> {
    if cfg.token_url.trim().is_empty() {
        return Err("There is no token URL".into());
    }
    let mut headers = vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()), ("Accept".to_string(), "application/json".to_string())];
    // a client with a secret says so in the Authorization header, as the standard prefers
    if cfg.client_secret.is_empty() {
        params.push(("client_id", cfg.client_id.clone()));
    } else {
        headers.push(("Authorization".into(), format!("Basic {}", base64(format!("{}:{}", form_encode(&cfg.client_id), form_encode(&cfg.client_secret)).as_bytes()))));
    }
    if !cfg.scope.trim().is_empty() {
        params.push(("scope", cfg.scope.trim().to_string()));
    }
    let body = params.iter().map(|(k, v)| format!("{k}={}", form_encode(v))).collect::<Vec<_>>().join("&");
    let resolved = Resolved { method: "POST".into(), url: cfg.token_url.trim().to_string(), headers, body: body.into_bytes() };
    let e = client::send(&resolved, tls, false);
    if let Some(error) = &e.error {
        return Err(format!("The token server could not be reached: {error}"));
    }
    let text = String::from_utf8_lossy(&crate::content::decode(&e.response_headers, &e.response_body).0).into_owned();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let status = e.status.unwrap_or(0);
    if !(200..300).contains(&status) {
        let why = json["error_description"].as_str().or(json["error"].as_str()).map(String::from).unwrap_or_else(|| text.chars().take(200).collect());
        return Err(format!("The token server answered {status}: {why}"));
    }
    let access = json["access_token"].as_str().ok_or("The answer has no access_token")?.to_string();
    let expires = json["expires_in"].as_u64().or_else(|| json["expires_in"].as_str().and_then(|s| s.parse().ok())).map(|s| Instant::now() + Duration::from_secs(s));
    Ok(Token { access, refresh: json["refresh_token"].as_str().map(String::from), expires })
}

fn refresh(cfg: &OAuth2, tls: &Tls, refresh_token: &str) -> Result<Token, String> {
    let mut t = ask(cfg, tls, vec![("grant_type", "refresh_token".into()), ("refresh_token", refresh_token.into())])?;
    // a server that does not send a new refresh token means the old one still serves
    t.refresh.get_or_insert_with(|| refresh_token.to_string());
    Ok(t)
}

/// A token for the request: the one kept, a refreshed one, or a new one. The authorization-code
/// grant needs the browser, so it is only done by `authorize`.
pub fn token(cfg: &OAuth2, tls: &Tls) -> Result<Token, String> {
    if let Some(t) = cfg.cached() {
        return Ok(t);
    }
    let old = CACHE.lock().ok().and_then(|c| c.as_ref().and_then(|c| c.get(&cfg.key()).cloned()));
    if let Some(r) = old.and_then(|t| t.refresh) {
        if let Ok(t) = refresh(cfg, tls, &r) {
            cfg.keep(&t);
            return Ok(t);
        }
    }
    let t = match cfg.grant {
        Grant::ClientCredentials => ask(cfg, tls, vec![("grant_type", "client_credentials".into())])?,
        Grant::Password => ask(cfg, tls, vec![("grant_type", "password".into()), ("username", cfg.username.clone()), ("password", cfg.password.clone())])?,
        Grant::AuthorizationCode => return Err("This login needs the browser: use Get token in the Auth tab, or aetherpost token".into()),
    };
    cfg.keep(&t);
    Ok(t)
}

/// The address the browser is sent to, and what is needed to finish: the verifier and the state
fn authorize_url(cfg: &OAuth2) -> (String, String, String) {
    let verifier = random_text();
    let state = random_text();
    let challenge = base64url(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
    let mut query = vec![("response_type", "code".to_string()), ("client_id", cfg.client_id.clone()), ("redirect_uri", cfg.redirect_uri()), ("state", state.clone()), ("code_challenge", challenge), ("code_challenge_method", "S256".to_string())];
    if !cfg.scope.trim().is_empty() {
        query.push(("scope", cfg.scope.trim().to_string()));
    }
    let q = query.iter().map(|(k, v)| format!("{k}={}", form_encode(v))).collect::<Vec<_>>().join("&");
    (format!("{}{}{q}", cfg.auth_url.trim(), if cfg.auth_url.contains('?') { "&" } else { "?" }), verifier, state)
}

/// Waits for the browser to come back with a code
fn wait_for_code(cfg: &OAuth2, state: &str, wait: Duration) -> Result<String, String> {
    let port = if cfg.port == 0 { 8765 } else { cfg.port };
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("Cannot listen on port {port} for the browser: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + wait;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut out = stream.try_clone().map_err(|e| e.to_string())?;
                let mut reader = io::BufReader::new(stream);
                let Ok(Some((first, _))) = read_head(&mut reader) else { continue };
                let target = first.split_whitespace().nth(1).unwrap_or("");
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                // a browser also asks for /favicon.ico: only the callback counts
                if path != "/callback" {
                    let _ = out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                }
                let get = |name: &str| query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| form_decode(v));
                let page = |text: &str| format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}", text.len());
                if let Some(error) = get("error") {
                    let _ = out.write_all(page("<p>Sign-in was refused. You can close this tab.</p>").as_bytes());
                    return Err(format!("The server refused: {}", get("error_description").unwrap_or(error)));
                }
                if get("state").as_deref() != Some(state) {
                    let _ = out.write_all(page("<p>This does not belong to the sign-in that was started.</p>").as_bytes());
                    return Err("The answer's state is not the one that was sent: it was left out".into());
                }
                let Some(code) = get("code") else {
                    let _ = out.write_all(page("<p>There is no code in this.</p>").as_bytes());
                    return Err("The answer has no code".into());
                };
                let _ = out.write_all(page("<p>Signed in. You can close this tab and go back to Aetherpost.</p>").as_bytes());
                return Ok(code);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() > deadline {
                    return Err("Nobody came back from the browser in time".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The authorization-code grant with PKCE: `open` is given the address to send the browser to
/// (it should open it, or show it), and the call waits for the browser to come back.
pub fn authorize(cfg: &OAuth2, tls: &Tls, open: &dyn Fn(&str), wait: Duration) -> Result<Token, String> {
    if cfg.auth_url.trim().is_empty() {
        return Err("There is no authorization URL".into());
    }
    let (url, verifier, state) = authorize_url(cfg);
    // the port is taken before the browser is sent, so that it cannot arrive too early
    let (tx, rx) = std::sync::mpsc::channel();
    let listening = cfg.clone();
    let st = state.clone();
    std::thread::spawn(move || {
        let _ = tx.send(wait_for_code(&listening, &st, wait));
    });
    std::thread::sleep(Duration::from_millis(150));
    open(&url);
    let code = rx.recv().map_err(|e| e.to_string())??;
    let t = ask(cfg, tls, vec![("grant_type", "authorization_code".into()), ("code", code), ("redirect_uri", cfg.redirect_uri()), ("code_verifier", verifier)])?;
    cfg.keep(&t);
    Ok(t)
}

/// Sends the browser to the address, if the desktop has a way to: the address is always printed
/// by the caller as well
pub fn open_browser(url: &str) {
    let _ = std::process::Command::new("xdg-open").arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}


#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A token endpoint that remembers what it was asked
    pub(crate) struct Server {
        pub(crate) url: String,
        asked: Arc<Mutex<Vec<(String, String)>>>,
        pub(crate) hits: Arc<AtomicUsize>,
    }

    pub(crate) fn token_server(expires_in: u64) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let (asked, hits) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
        let (a, h) = (asked.clone(), hits.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = io::BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                let Ok(Some((_, headers))) = read_head(&mut reader) else { continue };
                let body = crate::proxy::read_body(&mut reader, &headers, false).unwrap_or_default();
                let n = h.fetch_add(1, Ordering::SeqCst);
                let auth = crate::exchange::header(&headers, "authorization").unwrap_or("").to_string();
                a.lock().unwrap().push((auth, String::from_utf8_lossy(&body).into_owned()));
                let reply = if String::from_utf8_lossy(&body).contains("client_id=bad") {
                    (400, r#"{"error":"invalid_client","error_description":"unknown client"}"#.to_string())
                } else {
                    (200, format!(r#"{{"access_token":"tok{n}","token_type":"Bearer","expires_in":{expires_in},"refresh_token":"ref"}}"#))
                };
                let _ = write!(out, "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.0, reply.1.len(), reply.1);
            }
        });
        Server { url, asked, hits }
    }

    fn cfg(url: &str, id: &str) -> OAuth2 {
        OAuth2 { token_url: url.into(), client_id: id.into(), client_secret: "s3".into(), scope: "read write".into(), ..Default::default() }
    }

    #[test]
    fn client_credentials_use_basic_auth_and_the_token_is_kept() {
        let server = token_server(3600);
        let tls = Tls::new(None, Default::default());
        let c = cfg(&server.url, "kept");
        let first = token(&c, &tls).unwrap();
        assert_eq!(first.access, "tok0");
        let (auth, body) = server.asked.lock().unwrap()[0].clone();
        assert_eq!(auth, format!("Basic {}", base64(b"kept:s3")));
        assert!(body.contains("grant_type=client_credentials") && body.contains("scope=read+write"), "{body}");
        // the second time nothing is asked
        assert_eq!(token(&c, &tls).unwrap().access, "tok0");
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        c.forget();
        assert_eq!(token(&c, &tls).unwrap().access, "tok1");
    }

    #[test]
    fn an_expired_token_is_refreshed_and_the_password_grant_sends_the_user() {
        let server = token_server(1);
        let tls = Tls::new(None, Default::default());
        let c = OAuth2 { grant: Grant::Password, username: "me".into(), password: "p w".into(), client_secret: String::new(), ..cfg(&server.url, "pw") };
        assert_eq!(token(&c, &tls).unwrap().access, "tok0");
        let (auth, body) = server.asked.lock().unwrap()[0].clone();
        assert_eq!(auth, "");
        assert!(body.contains("grant_type=password") && body.contains("username=me") && body.contains("password=p+w") && body.contains("client_id=pw"), "{body}");
        // it runs out in a second, and a new one comes by the refresh token
        assert_eq!(token(&c, &tls).unwrap().access, "tok1");
        assert!(server.asked.lock().unwrap()[1].1.contains("grant_type=refresh_token&refresh_token=ref"), "{:?}", server.asked.lock().unwrap()[1]);
    }

    #[test]
    fn a_refused_client_is_explained() {
        let server = token_server(60);
        let err = token(&OAuth2 { client_secret: String::new(), ..cfg(&server.url, "bad") }, &Tls::new(None, Default::default())).unwrap_err();
        assert_eq!(err, "The token server answered 400: unknown client");
        assert!(token(&OAuth2::default(), &Tls::new(None, Default::default())).unwrap_err().contains("no token URL"));
        let code = OAuth2 { grant: Grant::AuthorizationCode, ..cfg(&server.url, "needs-browser") };
        assert!(token(&code, &Tls::new(None, Default::default())).unwrap_err().contains("browser"));
    }

    #[test]
    fn the_authorization_code_grant_with_pkce() {
        let server = token_server(3600);
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let c = OAuth2 { grant: Grant::AuthorizationCode, auth_url: "https://login.test/authorize".into(), port, ..cfg(&server.url, "app") };
        // the "browser": reads the address it is sent to, and comes back with a code and the state
        let seen = Arc::new(Mutex::new(String::new()));
        let s = seen.clone();
        let t = authorize(&c, &Tls::new(None, Default::default()), &move |url| {
            *s.lock().unwrap() = url.to_string();
            let query = url.split_once('?').unwrap().1.to_string();
            let state = query.split('&').find_map(|p| p.strip_prefix("state=")).unwrap().to_string();
            std::thread::spawn(move || {
                // first a favicon request, which must be ignored
                let mut f = TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(f, "GET /favicon.ico HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
                let mut sink = String::new();
                let _ = f.read_to_string(&mut sink);
                let mut b = TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(b, "GET /callback?code=abc%20123&state={state} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
                let mut page = String::new();
                let _ = b.read_to_string(&mut page);
                assert!(page.contains("Signed in"), "{page}");
            });
        }, Duration::from_secs(10))
        .unwrap();
        assert_eq!(t.access, "tok0");
        let url = seen.lock().unwrap().clone();
        assert!(url.starts_with("https://login.test/authorize?response_type=code&client_id=app&redirect_uri=http%3A%2F%2F127.0.0.1%3A"), "{url}");
        assert!(url.contains("code_challenge_method=S256") && url.contains("scope=read+write"), "{url}");
        // the server was given the code and a verifier that matches the challenge that was sent
        let body = server.asked.lock().unwrap()[0].1.clone();
        let field = |text: &str, name: &str| text.split('&').find_map(|p| p.strip_prefix(&format!("{name}="))).map(String::from).unwrap_or_default();
        assert_eq!(field(&body, "grant_type"), "authorization_code");
        assert_eq!(form_decode(&field(&body, "code")), "abc 123");
        let verifier = field(&body, "code_verifier");
        assert_eq!(field(&url, "code_challenge"), base64url(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref()));
        // and the token is kept for the requests that use it
        assert_eq!(c.cached().unwrap().access, "tok0");
    }

    #[test]
    fn a_wrong_state_is_not_accepted() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let c = OAuth2 { port, ..Default::default() };
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let mut b = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(b, "GET /callback?code=x&state=other HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
            let mut page = String::new();
            let _ = b.read_to_string(&mut page);
        });
        let err = wait_for_code(&c, "mine", Duration::from_secs(5)).unwrap_err();
        assert!(err.contains("state"), "{err}");
        t.join().unwrap();
    }
}

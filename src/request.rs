//! A request as the user writes it: with variables, switched-off headers and a kind of login.

use serde::{Deserialize, Serialize};

use crate::exchange::{Exchange, Headers, header};
use crate::variables::Variables;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Auth {
    #[default]
    None,
    Basic { user: String, password: String },
    Bearer { token: String },
    /// A token is asked for when the request is sent: see `oauth`
    #[serde(rename = "oauth2")]
    OAuth2(crate::oauth::OAuth2),
}

impl Auth {
    pub fn is_none(&self) -> bool {
        matches!(self, Auth::None)
    }
}

/// What the body is made of
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyMode {
    /// The text in `body` (which a form is too: see `is_form`)
    #[default]
    Raw,
    /// The `multipart` parts
    Multipart,
    /// The `graphql` query, sent as JSON
    GraphQl,
}

/// One field of a multipart body: text, or a file read when the request is sent
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub name: String,
    /// The text, when there is no file
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// A file to send in place of the text
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_type: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GraphQl {
    pub query: String,
    /// JSON, or empty
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub variables: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub operation: String,
}

/// How a list of names that stopped a request is put in words
pub fn describe_missing(names: &[String]) -> String {
    names.iter().map(|n| if n.starts_with("file:") || n.starts_with("JSON:") { n.clone() } else { format!("{{{{{n}}}}}") }).collect::<Vec<_>>().join(", ")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub name: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<Header>,
    pub body: String,
    #[serde(skip_serializing_if = "is_raw")]
    pub body_mode: BodyMode,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub multipart: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graphql: Option<GraphQl>,
    #[serde(skip_serializing_if = "Auth::is_none")]
    pub auth: Auth,
    /// JavaScript run before the request is sent
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pre_script: String,
    /// JavaScript run on the response: the tests
    #[serde(skip_serializing_if = "String::is_empty")]
    pub test_script: String,
}

fn is_raw(mode: &BodyMode) -> bool {
    *mode == BodyMode::Raw
}

impl Default for Request {
    fn default() -> Self {
        Request { name: String::new(), method: "GET".into(), url: String::new(), headers: Vec::new(), body: String::new(), body_mode: BodyMode::Raw, multipart: Vec::new(), graphql: None, auth: Auth::None, pre_script: String::new(), test_script: String::new() }
    }
}

/// A request with every variable filled in, ready to send
#[derive(Clone, Debug)]
pub struct Resolved {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub body: Vec<u8>,
}

/// The query of a URL as name and value pairs, as written (nothing is decoded, so that writing
/// them back changes nothing). A fragment is left out.
pub fn query_params(url: &str) -> Vec<(String, String)> {
    let Some((_, rest)) = url.split_once('?') else { return Vec::new() };
    let query = rest.split('#').next().unwrap_or("");
    query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').map_or((p.to_string(), String::new()), |(n, v)| (n.to_string(), v.to_string()))).collect()
}

/// The URL with its query replaced by the pairs; a fragment stays at the end
pub fn with_query(url: &str, params: &[(String, String)]) -> String {
    let (before_fragment, fragment) = url.split_once('#').map_or((url, None), |(a, b)| (a, Some(b)));
    let base = before_fragment.split('?').next().unwrap_or("");
    let query: Vec<String> = params.iter().filter(|(n, _)| !n.is_empty()).map(|(n, v)| if v.is_empty() { n.clone() } else { format!("{n}={v}") }).collect();
    let mut out = base.to_string();
    if !query.is_empty() {
        out.push('?');
        out.push_str(&query.join("&"));
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// A content type from the end of a file name
pub fn guess_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "json" => "application/json",
        "txt" | "log" | "md" => "text/plain",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        "xml" => "application/xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// The reverse of `base64`; None if it is not valid
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut bits, mut n) = (0u32, 0);
    for c in text.bytes().filter(|c| *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    Some(out)
}

/// Text made safe for a form: everything but letters, digits and `-._~` becomes `%XX`, a space
/// becomes `+`. The braces of a `{{variable}}` stay, so that it is still filled in later.
pub fn form_encode(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(start) = rest.find("{{") {
            if let Some(end) = rest[start..].find("}}") {
                out.push_str(&form_encode_plain(&rest[..start]));
                out.push_str(&rest[start..start + end + 2]);
                rest = &rest[start + end + 2..];
                continue;
            }
        }
        out.push_str(&form_encode_plain(rest));
        break;
    }
    out
}

fn form_encode_plain(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The reverse of `form_encode`; what is not valid `%XX` is left as it is
pub fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() => {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap_or(b'%'));
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether the request's body is a form, by its Content-Type
pub fn is_form(headers: &[Header]) -> bool {
    headers.iter().any(|h| h.enabled && h.name.eq_ignore_ascii_case("content-type") && h.value.to_ascii_lowercase().contains("x-www-form-urlencoded"))
}

pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

impl Request {
    /// A request to edit from what was seen: without the headers that belong to one connection
    pub fn from_exchange(e: &Exchange) -> Request {
        let headers = e
            .request_headers
            .iter()
            .filter(|(n, _)| {
                !matches!(
                    n.to_ascii_lowercase().as_str(),
                    "host" | "content-length" | "connection" | "proxy-connection" | "proxy-authorization" | "keep-alive" | "transfer-encoding"
                )
            })
            .map(|(n, v)| Header { name: n.clone(), value: v.clone(), enabled: true })
            .collect();
        let path = e.path.split('?').next().unwrap_or("");
        Request {
            name: format!("{} {}{}", e.method, e.host, if path == "/" { "" } else { path }),
            method: e.method.clone(),
            url: e.url(),
            headers,
            body: String::from_utf8_lossy(&crate::content::decode(&e.request_headers, &e.request_body).0).into_owned(),
            ..Default::default()
        }
    }

    /// Fills in the variables. The names that are not known are returned, and nothing is sent then.
    pub fn resolve(&self, vars: &Variables) -> Result<Resolved, Vec<String>> {
        let mut missing: Vec<String> = Vec::new();
        let mut fill = |text: &str| {
            let (out, unknown) = vars.fill(text);
            for name in unknown {
                if !missing.contains(&name) {
                    missing.push(name);
                }
            }
            out
        };
        let url = fill(self.url.trim());
        let mut headers: Headers = self.headers.iter().filter(|h| h.enabled && !h.name.trim().is_empty()).map(|h| (fill(h.name.trim()), fill(&h.value))).collect();
        let mut problems: Vec<String> = Vec::new();
        let mut body = fill(&self.body).into_bytes();
        let mut kind: Option<String> = None;
        match self.body_mode {
            BodyMode::Raw => {}
            BodyMode::Multipart => {
                let boundary = format!("----AetherpostBoundary{}", crate::ws::random_bytes::<8>().iter().map(|b| format!("{b:02x}")).collect::<String>());
                body.clear();
                for part in self.multipart.iter().filter(|p| p.enabled && !p.name.trim().is_empty()) {
                    let name = fill(part.name.trim()).replace(['"', '\r', '\n'], "");
                    body.extend(format!("--{boundary}\r\n").bytes());
                    if part.file.trim().is_empty() {
                        body.extend(format!("Content-Disposition: form-data; name=\"{name}\"\r\n").bytes());
                        if !part.content_type.trim().is_empty() {
                            body.extend(format!("Content-Type: {}\r\n", fill(part.content_type.trim())).bytes());
                        }
                        body.extend(b"\r\n");
                        body.extend(fill(&part.value).bytes());
                    } else {
                        let path = fill(part.file.trim());
                        let path = match path.strip_prefix("~/") {
                            Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
                            None => path,
                        };
                        let content = match std::fs::read(&path) {
                            Ok(c) => c,
                            Err(e) => {
                                problems.push(format!("file: {path} ({e})"));
                                continue;
                            }
                        };
                        let file_name = std::path::Path::new(&path).file_name().map(|f| f.to_string_lossy().replace(['"', '\r', '\n'], "")).unwrap_or_default();
                        body.extend(format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\n").bytes());
                        let content_type = if part.content_type.trim().is_empty() { guess_type(&file_name).to_string() } else { fill(part.content_type.trim()) };
                        body.extend(format!("Content-Type: {content_type}\r\n\r\n").bytes());
                        body.extend(content);
                    }
                    body.extend(b"\r\n");
                }
                body.extend(format!("--{boundary}--\r\n").bytes());
                kind = Some(format!("multipart/form-data; boundary={boundary}"));
            }
            BodyMode::GraphQl => {
                let g = self.graphql.clone().unwrap_or_default();
                let mut object = serde_json::Map::new();
                object.insert("query".into(), serde_json::Value::String(fill(&g.query)));
                let variables = fill(&g.variables);
                if !variables.trim().is_empty() {
                    match serde_json::from_str::<serde_json::Value>(&variables) {
                        Ok(v) => {
                            object.insert("variables".into(), v);
                        }
                        Err(e) => problems.push(format!("JSON: the variables are not JSON ({e})")),
                    }
                }
                if !g.operation.trim().is_empty() {
                    object.insert("operationName".into(), serde_json::Value::String(fill(g.operation.trim())));
                }
                body = serde_json::Value::Object(object).to_string().into_bytes();
                kind = Some("application/json".into());
            }
        }
        match &self.auth {
            Auth::None => {}
            Auth::Basic { user, password } => {
                let credentials = format!("{}:{}", fill(user), fill(password));
                headers.push(("Authorization".into(), format!("Basic {}", base64(credentials.as_bytes()))));
            }
            Auth::Bearer { token } => headers.push(("Authorization".into(), format!("Bearer {}", fill(token)))),
            // the token is put in by whoever sends, which can ask the network for it
            Auth::OAuth2(_) => {}
        }
        missing.extend(problems);
        if !missing.is_empty() {
            return Err(missing);
        }
        match kind {
            // the boundary is ours, so a content type written by hand cannot stay
            Some(kind) if kind.starts_with("multipart") => {
                headers.retain(|(n, _)| !n.eq_ignore_ascii_case("content-type"));
                headers.push(("Content-Type".into(), kind));
            }
            Some(kind) if header(&headers, "content-type").is_none() => headers.push(("Content-Type".into(), kind)),
            Some(_) => {}
            None if !body.is_empty() && header(&headers, "content-type").is_none() => {
                let text = String::from_utf8_lossy(&body);
                let kind = if text.trim_start().starts_with(['{', '[']) { "application/json" } else { "text/plain" };
                headers.push(("Content-Type".into(), kind.into()));
            }
            None => {}
        }
        Ok(Resolved { method: self.method.trim().to_ascii_uppercase(), url, headers, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_examples() {
        assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b""), "");
    }

    #[test]
    fn resolves_variables_auth_and_disabled_headers() {
        let mut vars = Variables::default();
        vars.set("base", "https://x.test");
        vars.set("token", "t0k");
        let request = Request {
            url: " {{base}}/a ".into(),
            method: "post".into(),
            headers: vec![
                Header { name: "X-A".into(), value: "{{token}}".into(), enabled: true },
                Header { name: "X-Off".into(), value: "no".into(), enabled: false },
            ],
            body: "{\"k\":1}".into(),
            auth: Auth::Bearer { token: "{{token}}".into() },
            ..Default::default()
        };
        let r = request.resolve(&vars).unwrap();
        assert_eq!((r.method.as_str(), r.url.as_str()), ("POST", "https://x.test/a"));
        assert_eq!(header(&r.headers, "x-a"), Some("t0k"));
        assert_eq!(header(&r.headers, "x-off"), None);
        assert_eq!(header(&r.headers, "authorization"), Some("Bearer t0k"));
        assert_eq!(header(&r.headers, "content-type"), Some("application/json"));
        let unknown = Request { url: "{{nope}}/{{base}}".into(), ..Default::default() };
        assert_eq!(unknown.resolve(&vars).unwrap_err(), vec!["nope"]);
    }

    #[test]
    fn the_query_is_read_and_written_back_unchanged() {
        let url = "https://a.test/p?x=1&flag&y=a%20b=c#top";
        let params = query_params(url);
        assert_eq!(params, vec![("x".into(), "1".into()), ("flag".into(), String::new()), ("y".into(), "a%20b=c".into())]);
        assert_eq!(with_query(url, &params), url);
        assert_eq!(with_query("https://a.test/p", &[("k".into(), "v".into())]), "https://a.test/p?k=v");
        assert_eq!(with_query("https://a.test/p?old=1", &[]), "https://a.test/p");
        assert!(query_params("https://a.test/p").is_empty());
        // a variable in the query stays as it is
        assert_eq!(query_params("{{base}}/x?id={{id}}"), vec![("id".to_string(), "{{id}}".to_string())]);
    }

    #[test]
    fn an_oauth_login_is_kept_in_the_file_and_read_back() {
        let r = Request {
            name: "A".into(),
            auth: Auth::OAuth2(crate::oauth::OAuth2 { grant: crate::oauth::Grant::AuthorizationCode, token_url: "https://t.test/token".into(), client_id: "{{id}}".into(), port: 9000, ..Default::default() }),
            ..Default::default()
        };
        let text = toml::to_string_pretty(&r).unwrap();
        assert!(text.contains("kind = \"oauth2\"") && text.contains("grant = \"authorization_code\""), "{text}");
        assert_eq!(toml::from_str::<Request>(&text).unwrap(), r);
        // the token is not asked for here: resolving adds no header of its own
        assert!(r.resolve(&Variables::default()).unwrap().headers.iter().all(|(n, _)| n != "Authorization"));
    }

    #[test]
    fn a_multipart_body_has_text_and_files_and_its_own_boundary() {
        let dir = std::env::temp_dir().join(format!("aetherpost-multipart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.txt"), b"hello\nfile").unwrap();
        let mut vars = Variables::default();
        vars.set("who", "ann");
        let r = Request {
            method: "POST".into(),
            url: "http://x.test/up".into(),
            // a hand-written type would have the wrong boundary
            headers: vec![Header { name: "Content-Type".into(), value: "multipart/form-data".into(), enabled: true }],
            body_mode: BodyMode::Multipart,
            multipart: vec![
                Part { name: "user".into(), value: "{{who}}".into(), enabled: true, ..Default::default() },
                Part { name: "doc".into(), file: dir.join("note.txt").display().to_string(), enabled: true, ..Default::default() },
                Part { name: "off".into(), value: "no".into(), enabled: false, ..Default::default() },
            ],
            ..Request::default()
        };
        let sent = r.resolve(&vars).unwrap();
        let kind = header(&sent.headers, "content-type").unwrap().to_string();
        let boundary = kind.strip_prefix("multipart/form-data; boundary=").unwrap();
        assert_eq!(sent.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("content-type")).count(), 1);
        let body = String::from_utf8(sent.body).unwrap();
        let expected = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"user\"\r\n\r\nann\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\nfile\r\n--{boundary}--\r\n");
        assert_eq!(body, expected);
        // a file that is not there stops the request, and says which
        let mut gone = r.clone();
        gone.multipart[1].file = "/nonexistent/x.bin".into();
        let err = gone.resolve(&vars).unwrap_err();
        assert!(err[0].starts_with("file: /nonexistent/x.bin"), "{err:?}");
        assert!(describe_missing(&err).starts_with("file: /nonexistent"));
        // and it is kept in the file the request is saved as
        let toml = toml::to_string(&r).unwrap();
        assert_eq!(toml::from_str::<Request>(&toml).unwrap(), r);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_graphql_query_is_sent_as_json_with_its_variables() {
        let mut vars = Variables::default();
        vars.set("id", "7");
        let r = Request {
            method: "POST".into(),
            url: "http://x.test/graphql".into(),
            body_mode: BodyMode::GraphQl,
            graphql: Some(GraphQl { query: "query($id: ID!) { user(id: $id) { name } }".into(), variables: "{\"id\": \"{{id}}\"}".into(), operation: "Q".into() }),
            ..Request::default()
        };
        let sent = r.resolve(&vars).unwrap();
        assert_eq!(header(&sent.headers, "content-type"), Some("application/json"));
        let v: serde_json::Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!((v["query"].as_str().unwrap(), v["variables"]["id"].as_str(), v["operationName"].as_str()), ("query($id: ID!) { user(id: $id) { name } }", Some("7"), Some("Q")));
        let mut bad = r.clone();
        bad.graphql.as_mut().unwrap().variables = "{oops".into();
        assert!(bad.resolve(&vars).unwrap_err()[0].starts_with("JSON:"));
        // no variables, none sent
        let mut plain = r.clone();
        plain.graphql.as_mut().unwrap().variables.clear();
        assert!(serde_json::from_slice::<serde_json::Value>(&plain.resolve(&vars).unwrap().body).unwrap().get("variables").is_none());
        assert_eq!(toml::from_str::<Request>(&toml::to_string(&r).unwrap()).unwrap(), r);
    }

    #[test]
    fn base64_decodes_what_it_encodes() {
        for data in [&b""[..], b"a", b"ab", b"abc", b"abcd", &[0, 255, 128, 7, 9, 200, 1]] {
            assert_eq!(base64_decode(&base64(data)).unwrap(), data);
        }
        assert!(base64_decode("a$b").is_none());
    }

    #[test]
    fn forms_are_encoded_and_decoded() {
        assert_eq!(form_encode("a b&c=d/é"), "a+b%26c%3Dd%2F%C3%A9");
        assert_eq!(form_decode("a+b%26c%3Dd%2F%C3%A9"), "a b&c=d/é");
        // a variable keeps its braces, and what is around it is encoded
        assert_eq!(form_encode("x {{token}} y"), "x+{{token}}+y");
        assert_eq!(form_decode("100%"), "100%");
        assert_eq!(form_decode("%zz%4"), "%zz%4");
        let h = |v: &str| vec![Header { name: "content-type".into(), value: v.into(), enabled: true }];
        assert!(is_form(&h("application/x-www-form-urlencoded; charset=utf-8")));
        assert!(!is_form(&h("application/json")));
    }

    #[test]
    fn from_exchange_drops_connection_headers() {
        let e = Exchange {
            method: "POST".into(),
            scheme: "https".into(),
            host: "api.test".into(),
            port: 443,
            path: "/v1/items?a=1".into(),
            request_headers: vec![("Host".into(), "api.test".into()), ("Content-Length".into(), "2".into()), ("Accept".into(), "*/*".into())],
            request_body: b"{}".to_vec(),
            ..Default::default()
        };
        let r = Request::from_exchange(&e);
        assert_eq!(r.url, "https://api.test/v1/items?a=1");
        assert_eq!(r.headers.len(), 1);
        assert_eq!((r.name.as_str(), r.body.as_str()), ("POST api.test/v1/items", "{}"));
    }
}

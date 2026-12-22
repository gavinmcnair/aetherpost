//! Bringing requests in from elsewhere: a curl command, a HAR file, a Postman collection or
//! environment. What comes in is plain `Request`s, in folders, ready for the workspace.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::request::{Auth, Header, Request};
use crate::workspace::Environment;

/// A folder of requests, as read from a collection
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folder {
    pub name: String,
    pub requests: Vec<Request>,
    pub folders: Vec<Folder>,
    /// The collection's own variables
    pub variables: BTreeMap<String, String>,
}

impl Folder {
    pub fn count(&self) -> usize {
        self.requests.len() + self.folders.iter().map(Folder::count).sum::<usize>()
    }
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

// ---------------------------------------------------------------- curl

/// Splits a command line the way a shell does: quotes, backslashes and line continuations
pub fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(n) => {
                    cur.push(n);
                    started = true;
                }
            },
            '\'' => {
                started = true;
                for n in chars.by_ref() {
                    if n == '\'' {
                        break;
                    }
                    cur.push(n);
                }
            }
            '"' => {
                started = true;
                while let Some(n) = chars.next() {
                    match n {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(e @ ('"' | '\\' | '$' | '`')) => cur.push(e),
                            Some('\n') => {}
                            Some(e) => {
                                cur.push('\\');
                                cur.push(e);
                            }
                            None => {}
                        },
                        _ => cur.push(n),
                    }
                }
            }
            c if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            _ => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(cur);
    }
    words
}

/// A request from a `curl` command line, as copied from a browser or documentation
pub fn curl(command: &str) -> Result<Request, String> {
    let words = shell_words(command);
    let mut it = words.into_iter().peekable();
    match it.next() {
        Some(w) if w == "curl" => {}
        _ => return Err("This does not start with curl".into()),
    }
    let mut r = Request::default();
    let mut method = None;
    let mut data: Vec<String> = Vec::new();
    let mut head = false;
    let mut json = false;
    let mut parts: Vec<crate::request::Part> = Vec::new();
    while let Some(w) = it.next() {
        let value = |it: &mut std::iter::Peekable<_>| -> Result<String, String> {
            Iterator::next(it).ok_or_else(|| format!("{w} needs a value"))
        };
        match w.as_str() {
            "-X" | "--request" => method = Some(value(&mut it)?),
            "-H" | "--header" => {
                let h = value(&mut it)?;
                if let Some((n, v)) = h.split_once(':') {
                    r.headers.push(Header { name: n.trim().into(), value: v.trim().into(), enabled: true });
                }
            }
"-F" | "--form" | "--form-string" => {
                let f = value(&mut it)?;
                let (name, rest) = f.split_once('=').unwrap_or((&f, ""));
                let part = match rest.strip_prefix('@').filter(|_| w != "--form-string") {
                    Some(file) => crate::request::Part { name: name.into(), file: file.split(';').next().unwrap_or("").into(), enabled: true, ..Default::default() },
                    None => crate::request::Part { name: name.into(), value: rest.into(), enabled: true, ..Default::default() },
                };
                parts.push(part);
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-ascii" | "--data-urlencode" => data.push(value(&mut it)?),
            "--json" => {
                data.push(value(&mut it)?);
                json = true;
            }
            "-u" | "--user" => {
                let u = value(&mut it)?;
                let (user, password) = u.split_once(':').unwrap_or((&u, ""));
                r.auth = Auth::Basic { user: user.into(), password: password.into() };
            }
            "-A" | "--user-agent" => r.headers.push(Header { name: "User-Agent".into(), value: value(&mut it)?, enabled: true }),
            "-e" | "--referer" => r.headers.push(Header { name: "Referer".into(), value: value(&mut it)?, enabled: true }),
            "-b" | "--cookie" => r.headers.push(Header { name: "Cookie".into(), value: value(&mut it)?, enabled: true }),
            "-I" | "--head" => head = true,
            "--url" => r.url = value(&mut it)?,
            // options that take a value and do not matter here
            "-o" | "--output" | "-m" | "--max-time" | "--connect-timeout" | "-w" | "--write-out" | "--proxy" | "-x" | "--cacert" | "--cert" | "--key" | "--retry" => {
                value(&mut it)?;
            }
            s if s.starts_with('-') => {} // flags such as -s, -L, -k, -i, --compressed
            _ => r.url = w,
        }
    }
    if r.url.is_empty() {
        return Err("There is no address in the command".into());
    }
    if !r.url.contains("://") {
        r.url = format!("http://{}", r.url);
    }
    r.body = data.join("&");
    if !parts.is_empty() {
        r.body_mode = crate::request::BodyMode::Multipart;
        r.multipart = parts;
        r.body.clear();
    }
    if json {
        for (n, v) in [("Content-Type", "application/json"), ("Accept", "application/json")] {
            if !r.headers.iter().any(|h| h.name.eq_ignore_ascii_case(n)) {
                r.headers.push(Header { name: n.into(), value: v.into(), enabled: true });
            }
        }
    } else if !r.body.is_empty() && !r.headers.iter().any(|h| h.name.eq_ignore_ascii_case("content-type")) {
        r.headers.push(Header { name: "Content-Type".into(), value: "application/x-www-form-urlencoded".into(), enabled: true });
    }
    r.method = method.unwrap_or_else(|| if head { "HEAD" } else if r.body.is_empty() && r.multipart.is_empty() { "GET" } else { "POST" }.into()).to_ascii_uppercase();
    let path = r.url.split("://").nth(1).unwrap_or("").split(['?', '#']).next().unwrap_or("");
    r.name = format!("{} {}", r.method, path.trim_end_matches('/'));
    Ok(r)
}

// ---------------------------------------------------------------- HAR

/// The requests of a HAR file, as saved from a browser's network tab
pub fn har(source: &str) -> Result<Folder, String> {
    let v: Value = serde_json::from_str(source).map_err(|e| format!("This is not JSON: {e}"))?;
    let entries = v.pointer("/log/entries").and_then(Value::as_array).ok_or("This is not a HAR file: log.entries is missing")?;
    let mut folder = Folder { name: "HAR import".into(), ..Default::default() };
    for e in entries {
        let q = &e["request"];
        let mut r = Request { method: text(q, "method"), url: text(q, "url"), body: q.pointer("/postData/text").and_then(Value::as_str).unwrap_or("").into(), ..Default::default() };
        for h in q["headers"].as_array().into_iter().flatten() {
            let name = text(h, "name");
            // HTTP/2 pseudo-headers and per-connection ones do not belong in a request
            if name.starts_with(':') || matches!(name.to_ascii_lowercase().as_str(), "host" | "content-length" | "connection") {
                continue;
            }
            r.headers.push(Header { name, value: text(h, "value"), enabled: true });
        }
        let path = r.url.split("://").nth(1).unwrap_or(&r.url).split(['?', '#']).next().unwrap_or("").to_string();
        r.name = format!("{} {}", r.method, path.trim_end_matches('/'));
        folder.requests.push(r);
    }
    Ok(folder)
}

// ---------------------------------------------------------------- Postman

fn exec(event: &Value) -> String {
    match event.pointer("/script/exec") {
        Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

fn scripts(item: &Value) -> (String, String) {
    let (mut pre, mut test) = (String::new(), String::new());
    for e in item["event"].as_array().into_iter().flatten() {
        match e["listen"].as_str() {
            Some("prerequest") => pre = exec(e),
            Some("test") => test = exec(e),
            _ => {}
        }
    }
    (pre, test)
}

/// A value out of Postman's `[{key, value}]` lists
fn keyed(list: &Value, key: &str) -> Option<String> {
    list.as_array()?.iter().find(|e| e["key"] == key).and_then(|e| match &e["value"] {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    })
}

fn postman_auth(auth: &Value) -> Option<Auth> {
    match auth["type"].as_str()? {
        "bearer" => Some(Auth::Bearer { token: keyed(&auth["bearer"], "token").unwrap_or_default() }),
        "basic" => Some(Auth::Basic { user: keyed(&auth["basic"], "username").unwrap_or_default(), password: keyed(&auth["basic"], "password").unwrap_or_default() }),
        "oauth2" => {
            let get = |k: &str| keyed(&auth["oauth2"], k).unwrap_or_default();
            let grant = match get("grant_type").as_str() {
                "password_credentials" | "password" => crate::oauth::Grant::Password,
                "authorization_code" | "authorization_code_with_pkce" => crate::oauth::Grant::AuthorizationCode,
                _ => crate::oauth::Grant::ClientCredentials,
            };
            Some(Auth::OAuth2(crate::oauth::OAuth2 {
                grant,
                token_url: get("accessTokenUrl"),
                auth_url: get("authUrl"),
                client_id: get("clientId"),
                client_secret: get("clientSecret"),
                scope: get("scope"),
                username: get("username"),
                password: get("password"),
                port: 0,
            }))
        }
        "noauth" => Some(Auth::None),
        _ => None,
    }
}

fn postman_request(item: &Value, inherited: &Auth, pre: &str, test: &str) -> Request {
    let q = &item["request"];
    let mut r = Request { name: text(item, "name"), ..Default::default() };
    // an old collection has the request as a plain address
    if let Some(url) = q.as_str() {
        r.url = url.into();
        return r;
    }
    r.method = q["method"].as_str().unwrap_or("GET").to_string();
    r.url = match &q["url"] {
        Value::String(s) => s.clone(),
        u => text(u, "raw"),
    };
    for h in q["header"].as_array().into_iter().flatten() {
        r.headers.push(Header { name: text(h, "key"), value: text(h, "value"), enabled: h["disabled"] != true });
    }
    let body = &q["body"];
    match body["mode"].as_str() {
        Some("raw") => r.body = text(body, "raw"),
        Some("urlencoded") => {
            r.body = body["urlencoded"].as_array().into_iter().flatten().filter(|p| p["disabled"] != true).map(|p| format!("{}={}", crate::request::form_encode(&text(p, "key")), crate::request::form_encode(&text(p, "value")))).collect::<Vec<_>>().join("&");
            if !r.headers.iter().any(|h| h.name.eq_ignore_ascii_case("content-type")) {
                r.headers.push(Header { name: "Content-Type".into(), value: "application/x-www-form-urlencoded".into(), enabled: true });
            }
        }
        Some("formdata") => {
            r.body_mode = crate::request::BodyMode::Multipart;
            for p in body["formdata"].as_array().into_iter().flatten() {
                let file = if p["type"] == "file" { p["src"].as_str().map(String::from).or_else(|| p["src"].as_array().and_then(|a| a.first()?.as_str().map(String::from))).unwrap_or_default() } else { String::new() };
                r.multipart.push(crate::request::Part { name: text(p, "key"), value: if file.is_empty() { text(p, "value") } else { String::new() }, file, content_type: text(p, "contentType"), enabled: p["disabled"] != true });
            }
            // the boundary is made when it is sent
            r.headers.retain(|h| !h.name.eq_ignore_ascii_case("content-type"));
        }
        Some("graphql") => {
            r.body_mode = crate::request::BodyMode::GraphQl;
            let g = &body["graphql"];
            let variables = match &g["variables"] {
                Value::String(v) => v.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            r.graphql = Some(crate::request::GraphQl { query: text(g, "query"), variables, operation: String::new() });
        }
        _ => {}
    }
    r.auth = postman_auth(&q["auth"]).or_else(|| postman_auth(&item["auth"])).unwrap_or_else(|| inherited.clone());
    let (own_pre, own_test) = scripts(item);
    r.pre_script = [pre, own_pre.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n");
    r.test_script = [test, own_test.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n");
    r
}

fn postman_items(items: &Value, inherited: &Auth, pre: &str, test: &str, into: &mut Folder) {
    for item in items.as_array().into_iter().flatten() {
        if let Some(children) = item.get("item") {
            let auth = postman_auth(&item["auth"]).unwrap_or_else(|| inherited.clone());
            let (p, t) = scripts(item);
            let pre = [pre, p.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n");
            let test = [test, t.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n");
            let mut sub = Folder { name: text(item, "name"), ..Default::default() };
            postman_items(children, &auth, &pre, &test, &mut sub);
            into.folders.push(sub);
        } else {
            into.requests.push(postman_request(item, inherited, pre, test));
        }
    }
}

/// A Postman collection, version 2.0 or 2.1. Scripts and logins of the folders above a request
/// are folded into it.
pub fn postman(source: &str) -> Result<Folder, String> {
    let v: Value = serde_json::from_str(source).map_err(|e| format!("This is not JSON: {e}"))?;
    if v.get("item").is_none() {
        return Err("This is not a Postman collection: it has no items".into());
    }
    let mut root = Folder { name: v.pointer("/info/name").and_then(Value::as_str).unwrap_or("Postman import").to_string(), ..Default::default() };
    for var in v["variable"].as_array().into_iter().flatten() {
        if let Some(key) = var["key"].as_str() {
            root.variables.insert(key.into(), text(var, "value"));
        }
    }
    let (pre, test) = scripts(&v);
    let auth = postman_auth(&v["auth"]).unwrap_or_default();
    postman_items(&v["item"], &auth, &pre, &test, &mut root);
    Ok(root)
}

// ---------------------------------------------------------------- OpenAPI

/// A value that fits a schema, as an example for a body: the `example` or `default` if the schema
/// has one, else something of the right type. Depth is limited so that a schema that refers to
/// itself ends.
pub(crate) fn sample(root: &Value, schema: &Value, depth: usize) -> Value {
    if depth > 6 {
        return Value::Null;
    }
    if let Some(r) = schema["$ref"].as_str().and_then(|r| r.strip_prefix('#')) {
        return root.pointer(r).map_or(Value::Null, |target| sample(root, target, depth + 1));
    }
    for key in ["example", "default"] {
        if let Some(v) = schema.get(key) {
            return v.clone();
        }
    }
    if let Some(first) = schema["enum"].as_array().and_then(|e| e.first()) {
        return first.clone();
    }
    if let Some(part) = schema["allOf"].as_array() {
        let mut merged = serde_json::Map::new();
        for s in part {
            if let Value::Object(o) = sample(root, s, depth + 1) {
                merged.extend(o);
            }
        }
        return Value::Object(merged);
    }
    if let Some(first) = ["oneOf", "anyOf"].iter().find_map(|k| schema[*k].as_array().and_then(|a| a.first())) {
        return sample(root, first, depth + 1);
    }
    match schema["type"].as_str() {
        Some("object") | None if schema.get("properties").is_some() => {
            let mut o = serde_json::Map::new();
            for (k, v) in schema["properties"].as_object().into_iter().flatten() {
                o.insert(k.clone(), sample(root, v, depth + 1));
            }
            Value::Object(o)
        }
        Some("object") => Value::Object(Default::default()),
        Some("array") => Value::Array(vec![sample(root, &schema["items"], depth + 1)]),
        Some("integer") => 0.into(),
        Some("number") => 0.0.into(),
        Some("boolean") => false.into(),
        Some("string") => match schema["format"].as_str() {
            Some("date-time") => "2024-01-01T00:00:00Z".into(),
            Some("date") => "2024-01-01".into(),
            Some("uuid") => "00000000-0000-0000-0000-000000000000".into(),
            Some("email") => "user@example.com".into(),
            _ => "string".into(),
        },
        _ => Value::Null,
    }
}

/// The parameter list of an operation, with the ones of the path above it; `$ref`s followed
fn parameters(root: &Value, path_item: &Value, op: &Value) -> Vec<Value> {
    let mut list: Vec<Value> = Vec::new();
    for source in [&path_item["parameters"], &op["parameters"]] {
        for p in source.as_array().into_iter().flatten() {
            let p = p["$ref"].as_str().and_then(|r| r.strip_prefix('#')).and_then(|r| root.pointer(r)).unwrap_or(p).clone();
            // an operation's own parameter replaces one of the same name and place
            list.retain(|q| !(q["name"] == p["name"] && q["in"] == p["in"]));
            list.push(p);
        }
    }
    list
}

/// An OpenAPI 3 description in JSON. Operations are grouped in a folder for each tag, the first
/// server is the variable `baseUrl`, a path parameter `{id}` is `{{id}}`, and a JSON body is an
/// example made from its schema. (YAML is not read: convert it to JSON first.)
/// JSON, or else YAML read into the same shape (a key that is a number, like a status code,
/// becomes its text)
pub fn json_or_yaml(source: &str) -> Result<Value, String> {
    if let Ok(v) = serde_json::from_str(source) {
        return Ok(v);
    }
    fn convert(v: serde_yaml_ng::Value) -> Value {
        use serde_yaml_ng::Value as Y;
        match v {
            Y::Null => Value::Null,
            Y::Bool(b) => Value::Bool(b),
            Y::Number(n) => n.as_i64().map(Value::from).or_else(|| n.as_u64().map(Value::from)).or_else(|| n.as_f64().and_then(serde_json::Number::from_f64).map(Value::Number)).unwrap_or(Value::Null),
            Y::String(s) => Value::String(s),
            Y::Sequence(items) => Value::Array(items.into_iter().map(convert).collect()),
            Y::Mapping(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| {
                        let key = match k {
                            Y::String(s) => s,
                            Y::Number(n) => n.to_string(),
                            Y::Bool(b) => b.to_string(),
                            other => format!("{other:?}"),
                        };
                        (key, convert(v))
                    })
                    .collect(),
            ),
            Y::Tagged(t) => convert(t.value),
        }
    }
    serde_yaml_ng::from_str::<serde_yaml_ng::Value>(source).map(convert).map_err(|e| format!("This is neither JSON nor YAML ({e})"))
}

pub fn openapi(source: &str) -> Result<Folder, String> {
    let v: Value = json_or_yaml(source)?;
    if v.get("openapi").is_none() {
        return Err(if v.get("swagger").is_some() { "This is Swagger 2; only OpenAPI 3 is read".into() } else { "This is not an OpenAPI description".into() });
    }
    let mut root = Folder { name: v.pointer("/info/title").and_then(Value::as_str).unwrap_or("API").to_string(), ..Default::default() };
    let server = v.pointer("/servers/0/url").and_then(Value::as_str).unwrap_or("http://localhost").trim_end_matches('/');
    root.variables.insert("baseUrl".into(), server.to_string());
    for (path, item) in v["paths"].as_object().into_iter().flatten() {
        for method in ["get", "put", "post", "delete", "options", "head", "patch"] {
            let Some(op) = item.get(method) else { continue };
            let mut r = Request { method: method.to_ascii_uppercase(), ..Default::default() };
            let templated = path.replace('{', "{{").replace('}', "}}");
            let mut query = Vec::new();
            for p in parameters(&v, item, op) {
                let name = text(&p, "name");
                let value = p["example"].as_str().map(String::from).or_else(|| p.pointer("/schema/example").map(|e| e.to_string().trim_matches('"').to_string())).unwrap_or_else(|| format!("{{{{{name}}}}}"));
                match p["in"].as_str() {
                    Some("query") if p["required"] == true => query.push(format!("{name}={value}")),
                    Some("header") => r.headers.push(Header { name, value, enabled: p["required"] == true }),
                    _ => {}
                }
            }
            r.url = format!("{{{{baseUrl}}}}{templated}{}", if query.is_empty() { String::new() } else { format!("?{}", query.join("&")) });
            let body = op["requestBody"]["$ref"].as_str().and_then(|r| r.strip_prefix('#')).and_then(|r| v.pointer(r)).unwrap_or(&op["requestBody"]);
            if let Some(json) = body.pointer("/content/application~1json") {
                let example = json.get("example").cloned().unwrap_or_else(|| sample(&v, &json["schema"], 0));
                r.body = serde_json::to_string_pretty(&example).unwrap_or_default();
                r.headers.push(Header { name: "Content-Type".into(), value: "application/json".into(), enabled: true });
            }
            r.name = op["summary"].as_str().or(op["operationId"].as_str()).map_or_else(|| format!("{} {path}", r.method), String::from);
            let tag = op["tags"][0].as_str().map(String::from);
            match tag {
                Some(tag) => {
                    let at = match root.folders.iter().position(|f| f.name == tag) {
                        Some(i) => i,
                        None => {
                            root.folders.push(Folder { name: tag, ..Default::default() });
                            root.folders.len() - 1
                        }
                    };
                    root.folders[at].requests.push(r);
                }
                None => root.requests.push(r),
            }
        }
    }
    Ok(root)
}

/// A Postman environment file. Values marked secret are kept out of the workspace files.
pub fn environment(source: &str) -> Result<(String, Environment), String> {
    let v: Value = serde_json::from_str(source).map_err(|e| format!("This is not JSON: {e}"))?;
    let values = v["values"].as_array().ok_or("This is not a Postman environment: values is missing")?;
    let mut env = Environment::default();
    for e in values.iter().filter(|e| e["enabled"] != false) {
        let Some(key) = e["key"].as_str() else { continue };
        env.variables.insert(key.into(), text(e, "value"));
        if e["type"] == "secret" {
            env.secrets.push(key.into());
        }
    }
    Ok((v["name"].as_str().unwrap_or("Imported").to_string(), env))
}

/// What a file is, by its content: `curl`, `har`, `postman`, or `environment`
pub fn sniff(source: &str) -> Option<&'static str> {
    let t = source.trim_start();
    if t.starts_with("curl") {
        return Some("curl");
    }
    let v: Value = serde_json::from_str(t).ok().or_else(|| {
        // YAML is only taken for a description of an API: any text is YAML
        let v = json_or_yaml(t).ok()?;
        v.get("openapi").is_some().then_some(v)
    })?;
    if v.get("openapi").is_some() {
        Some("openapi")
    } else if v.pointer("/log/entries").is_some() {
        Some("har")
    } else if v.get("item").is_some() {
        Some("postman")
    } else if v.get("values").is_some() {
        Some("environment")
    } else {
        None
    }
}

/// Reads what was given (a path to a file, or the text itself), works out what it is and puts it
/// in the workspace. The answer says what was done.
pub fn apply(ws: &crate::workspace::Workspace, given: &str) -> Result<String, String> {
    let given = given.trim();
    let source = match std::fs::read_to_string(given) {
        Ok(text) if !given.contains('\n') => text,
        _ => given.to_string(),
    };
    let io = |e: std::io::Error| format!("Nothing could be written to {}: {e}", ws.root.display());
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    match sniff(&source).ok_or("This is not a Postman collection or environment, a HAR file or a curl command")? {
        "curl" => {
            let folder = Folder { name: "Imported".into(), requests: vec![curl(&source)?], ..Default::default() };
            ws.import(&ws.root, &folder).map_err(io).map(|p| format!("Added a request to {}", p.display()))
        }
        "environment" => {
            let (name, env) = environment(&source)?;
            ws.save_environment(&name, &env).map_err(io)?;
            let secrets = if env.secrets.is_empty() { String::new() } else { format!(", {} kept as secrets", env.secrets.len()) };
            Ok(format!("Environment {name} with {}{secrets}", plural(env.variables.len(), "variable")))
        }
        kind => {
            let folder = match kind {
                "har" => har(&source)?,
                "openapi" => openapi(&source)?,
                _ => postman(&source)?,
            };
            let path = ws.import(&ws.root, &folder).map_err(io)?;
            let mut message = format!("{} in {}", plural(folder.count(), "request"), path.display());
            if !folder.variables.is_empty() {
                let env = Environment { variables: folder.variables.clone(), secrets: Vec::new() };
                ws.save_environment(&folder.name, &env).map_err(io)?;
                message.push_str(&format!("; its {} are in the environment {}", plural(env.variables.len(), "variable"), folder.name));
            }
            Ok(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_from_a_browser() {
        let r = curl("curl 'https://api.test/v1/items?a=1' \\\n  -X PUT -H 'Content-Type: application/json' -H \"X-A: b c\" --data-raw '{\"k\":\"it'\\''s\"}' -u me:pw --compressed -s").unwrap();
        assert_eq!((r.method.as_str(), r.url.as_str()), ("PUT", "https://api.test/v1/items?a=1"));
        assert_eq!(r.body, "{\"k\":\"it's\"}");
        assert_eq!(r.headers.len(), 2);
        assert_eq!(r.headers[1].value, "b c");
        assert_eq!(r.auth, Auth::Basic { user: "me".into(), password: "pw".into() });
        assert_eq!(r.name, "PUT api.test/v1/items");
    }

    #[test]
    fn curl_guesses_the_method() {
        assert_eq!(curl("curl example.com").unwrap().method, "GET");
        assert_eq!(curl("curl example.com").unwrap().url, "http://example.com");
        assert_eq!(curl("curl -d a=1 https://x.test").unwrap().method, "POST");
        assert_eq!(curl("curl -I https://x.test").unwrap().method, "HEAD");
        let j = curl("curl --json '{}' https://x.test").unwrap();
        assert_eq!(j.headers[0].value, "application/json");
        assert!(curl("wget x").is_err());
        assert!(curl("curl -s").is_err());
    }

    #[test]
    fn har_skips_connection_headers() {
        let f = har(r#"{"log":{"entries":[{"request":{"method":"POST","url":"https://a.test/x?y=1","headers":[{"name":":authority","value":"a.test"},{"name":"Accept","value":"*/*"},{"name":"Content-Length","value":"2"}],"postData":{"text":"{}"}}}]}}"#).unwrap();
        assert_eq!(f.requests.len(), 1);
        let r = &f.requests[0];
        assert_eq!((r.method.as_str(), r.body.as_str(), r.headers.len()), ("POST", "{}", 1));
        assert!(har("{}").is_err());
    }

    const COLLECTION: &str = r#"{
      "info": {"name": "Shop"},
      "variable": [{"key": "base", "value": "https://shop.test"}],
      "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{token}}"}]},
      "event": [{"listen": "prerequest", "script": {"exec": ["pm.variables.set('a', 1);"]}}],
      "item": [
        {"name": "Items", "item": [
          {"name": "List", "event": [{"listen": "test", "script": {"exec": ["pm.test('ok', () => {});"]}}],
           "request": {"method": "GET", "header": [{"key": "X-A", "value": "1", "disabled": true}], "url": {"raw": "{{base}}/items"}}},
          {"name": "Login", "request": {"method": "POST", "auth": {"type": "noauth"}, "url": "{{base}}/login",
            "body": {"mode": "urlencoded", "urlencoded": [{"key": "u", "value": "me"}, {"key": "p", "value": "x", "disabled": true}]}}}
        ]},
        {"name": "Ping", "request": {"method": "GET", "url": "{{base}}/ping"}}
      ]}"#;

    #[test]
    fn postman_collection_keeps_folders_scripts_and_auth() {
        let f = postman(COLLECTION).unwrap();
        assert_eq!((f.name.as_str(), f.count()), ("Shop", 3));
        assert_eq!(f.variables["base"], "https://shop.test");
        let items = &f.folders[0];
        let list = &items.requests[0];
        assert_eq!(list.url, "{{base}}/items");
        assert!(!list.headers[0].enabled);
        assert_eq!(list.auth, Auth::Bearer { token: "{{token}}".into() });
        assert_eq!(list.pre_script, "pm.variables.set('a', 1);");
        assert!(list.test_script.contains("pm.test"));
        let login = &items.requests[1];
        assert_eq!((login.body.as_str(), login.auth.clone()), ("u=me", Auth::None));
        assert_eq!(f.requests[0].name, "Ping");
        assert!(postman("{}").is_err());
    }

    #[test]
    fn multipart_and_graphql_are_imported() {
        let f = postman(r#"{"info":{"name":"B"},"item":[
          {"name":"Up","request":{"method":"POST","url":"https://a.test/up","header":[{"key":"Content-Type","value":"multipart/form-data"}],
            "body":{"mode":"formdata","formdata":[{"key":"a","value":"1","type":"text"},{"key":"f","type":"file","src":"/tmp/x.png"},{"key":"z","value":"no","disabled":true}]}}},
          {"name":"Q","request":{"method":"POST","url":"https://a.test/g","body":{"mode":"graphql","graphql":{"query":"{ a }","variables":"{\"x\":1}"}}}}]}"#)
        .unwrap();
        let up = &f.requests[0];
        assert_eq!(up.body_mode, crate::request::BodyMode::Multipart);
        assert_eq!((up.multipart[0].value.as_str(), up.multipart[1].file.as_str(), up.multipart[2].enabled), ("1", "/tmp/x.png", false));
        assert!(up.headers.is_empty());
        let g = f.requests[1].graphql.as_ref().unwrap();
        assert_eq!((f.requests[1].body_mode, g.query.as_str(), g.variables.as_str()), (crate::request::BodyMode::GraphQl, "{ a }", "{\"x\":1}"));
        let c = curl("curl https://a.test/up -F a=1 -F 'doc=@/tmp/n.txt;type=text/plain' --form-string 'lit=@x'").unwrap();
        assert_eq!((c.method.as_str(), c.multipart.len(), c.multipart[1].file.as_str(), c.multipart[2].value.as_str()), ("POST", 3, "/tmp/n.txt", "@x"));
        assert!(c.headers.is_empty() && c.body.is_empty());
    }

    #[test]
    fn postman_oauth2_is_kept() {
        let f = postman(r#"{"info":{"name":"O"},"item":[{"name":"A","request":{"method":"GET","url":"https://a.test",
            "auth":{"type":"oauth2","oauth2":[{"key":"grant_type","value":"password_credentials"},{"key":"accessTokenUrl","value":"https://a.test/token"},
            {"key":"clientId","value":"{{id}}"},{"key":"username","value":"me"},{"key":"scope","value":"read"}]}}}]}"#)
        .unwrap();
        let Auth::OAuth2(o) = &f.requests[0].auth else { panic!("{:?}", f.requests[0].auth) };
        assert_eq!((o.grant, o.token_url.as_str(), o.client_id.as_str(), o.username.as_str(), o.scope.as_str()), (crate::oauth::Grant::Password, "https://a.test/token", "{{id}}", "me", "read"));
    }

    #[test]
    fn postman_environment_marks_secrets() {
        let (name, env) = environment(r#"{"name":"Prod","values":[{"key":"a","value":"1","enabled":true},{"key":"k","value":"s","type":"secret"},{"key":"off","value":"x","enabled":false}]}"#).unwrap();
        assert_eq!(name, "Prod");
        assert_eq!(env.variables.len(), 2);
        assert_eq!(env.secrets, vec!["k"]);
    }

    #[test]
    fn apply_puts_what_it_is_given_in_the_workspace() {
        let dir = std::env::temp_dir().join(format!("aetherpost-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = crate::workspace::Workspace::open(dir.clone(), dir.join("secrets.toml"));
        assert!(apply(&ws, "curl -X POST https://a.test/x -d k=1").unwrap().starts_with("Added a request"));
        assert!(apply(&ws, COLLECTION).unwrap().contains("3 requests"));
        assert_eq!(ws.environments(), vec!["Shop"]);
        let file = dir.join("c.json");
        std::fs::write(&file, COLLECTION).unwrap();
        assert!(apply(&ws, &file.to_string_lossy()).unwrap().contains("3 requests"));
        assert!(apply(&ws, "hello").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const API: &str = r##"{
      "openapi": "3.0.3", "info": {"title": "Pets"},
      "servers": [{"url": "https://pets.test/v1/"}],
      "components": {"schemas": {"Pet": {"type": "object", "required": ["name"], "properties": {
          "name": {"type": "string"}, "age": {"type": "integer"}, "tags": {"type": "array", "items": {"type": "string"}},
          "owner": {"$ref": "#/components/schemas/Owner"}}},
        "Owner": {"type": "object", "properties": {"email": {"type": "string", "format": "email"}, "pet": {"$ref": "#/components/schemas/Pet"}}}}},
      "paths": {
        "/pets": {
          "get": {"summary": "List pets", "tags": ["pets"], "parameters": [{"name": "limit", "in": "query", "required": true, "schema": {"type": "integer", "example": 10}}, {"name": "offset", "in": "query"}]},
          "post": {"operationId": "addPet", "tags": ["pets"], "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Pet"}}}}}
        },
        "/pets/{id}": {"parameters": [{"name": "id", "in": "path", "required": true}],
          "delete": {"summary": "Remove a pet", "tags": ["pets"], "parameters": [{"name": "X-Reason", "in": "header", "required": false}]}},
        "/health": {"get": {}}
      }}"##;

    #[test]
    fn openapi_makes_requests_with_examples() {
        let f = openapi(API).unwrap();
        assert_eq!((f.name.as_str(), f.count()), ("Pets", 4));
        assert_eq!(f.variables["baseUrl"], "https://pets.test/v1");
        assert_eq!(f.requests[0].name, "GET /health");
        let pets = &f.folders[0];
        assert_eq!(pets.name, "pets");
        assert_eq!(pets.requests[0].url, "{{baseUrl}}/pets?limit=10");
        let add = &pets.requests[1];
        assert_eq!((add.name.as_str(), add.method.as_str()), ("addPet", "POST"));
        let body: Value = serde_json::from_str(&add.body).unwrap();
        assert_eq!(body["name"], "string");
        assert_eq!(body["tags"][0], "string");
        assert_eq!(body["owner"]["email"], "user@example.com");
        // a schema that refers to itself ends
        assert!(body["owner"]["pet"].is_object());
        let remove = &pets.requests[2];
        assert_eq!(remove.url, "{{baseUrl}}/pets/{{id}}");
        assert_eq!((remove.headers[0].name.as_str(), remove.headers[0].enabled), ("X-Reason", false));
        assert_eq!(sniff(API), Some("openapi"));
        assert!(openapi(r#"{"swagger":"2.0"}"#).unwrap_err().contains("Swagger 2"));
        assert!(openapi("hello: world").unwrap_err().contains("not an OpenAPI"));
    }

    #[test]
    fn a_yaml_description_is_read_like_a_json_one() {
        let yaml = "openapi: 3.0.0\ninfo:\n  title: Pets\nservers:\n  - url: https://pets.test\npaths:\n  /pets/{id}:\n    get:\n      responses:\n        200:\n          description: ok\n";
        assert_eq!(sniff(yaml), Some("openapi"));
        let f = openapi(yaml).unwrap();
        assert_eq!((f.name.as_str(), f.requests[0].url.as_str(), f.requests[0].method.as_str()), ("Pets", "{{baseUrl}}/pets/{{id}}", "GET"));
        assert_eq!(f.variables["baseUrl"], "https://pets.test");
        let routes = crate::mock::from_openapi(yaml).unwrap();
        assert_eq!((routes.len(), routes[0].status), (1, 200));
        assert_eq!(sniff("just: some\nother: yaml"), None);
        assert!(json_or_yaml("a: [").is_err());
    }

    #[test]
    fn sniffs_what_a_file_is() {
        assert_eq!(sniff("curl x.test"), Some("curl"));
        assert_eq!(sniff(COLLECTION), Some("postman"));
        assert_eq!(sniff(r#"{"log":{"entries":[]}}"#), Some("har"));
        assert_eq!(sniff(r#"{"values":[]}"#), Some("environment"));
        assert_eq!(sniff("hello"), None);
    }
}

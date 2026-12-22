//! A request written as code for other tools: curl, Python, JavaScript, Go, HTTPie.

use crate::request::Resolved;

pub const LANGUAGES: [(&str, &str); 5] = [("curl", "curl"), ("python", "Python (requests)"), ("javascript", "JavaScript (fetch)"), ("go", "Go (net/http)"), ("httpie", "HTTPie")];

fn shell(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A string literal with the escapes that Python, JavaScript and Go share
fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The fields of a multipart body: name, file name if it is a file, and the text (empty for a file)
fn multipart_fields(r: &Resolved) -> Option<Vec<(String, Option<String>, String)>> {
    let kind = crate::exchange::header(&r.headers, "content-type")?;
    let boundary = kind.strip_prefix("multipart/form-data; boundary=")?;
    let body = String::from_utf8_lossy(&r.body).into_owned();
    let mut fields = Vec::new();
    for part in body.split(&format!("--{boundary}")).skip(1) {
        let Some((head, content)) = part.split_once("\r\n\r\n") else { continue };
        let disposition = head.lines().find(|l| l.to_ascii_lowercase().starts_with("content-disposition"))?;
        let get = |key: &str| disposition.split(&format!("{key}=\"")).nth(1).and_then(|v| v.split('"').next()).map(String::from);
        let name = get("name")?;
        let file = get("filename");
        let text = if file.is_some() { String::new() } else { content.strip_suffix("\r\n").unwrap_or(content).to_string() };
        fields.push((name, file, text));
    }
    Some(fields)
}

pub fn generate(language: &str, r: &Resolved) -> Option<String> {
    // a multipart body is written as the fields it has: the program makes the boundary
    if let Some(fields) = multipart_fields(r) {
        let headers: Vec<_> = r.headers.iter().filter(|(n, _)| !n.eq_ignore_ascii_case("content-type")).cloned().collect();
        let mut out = String::new();
        match language {
            "curl" => {
                let mut parts = vec!["curl".to_string(), format!("-X {}", r.method)];
                parts.extend(headers.iter().map(|(n, v)| format!("-H {}", shell(&format!("{n}: {v}")))));
                for (name, file, text) in &fields {
                    parts.push(format!("-F {}", shell(&match file {
                        Some(f) => format!("{name}=@{f}"),
                        None if text.starts_with('@') || text.starts_with('<') => return Some(format!("# --form-string is needed for {name}\n")),
                        None => format!("{name}={text}"),
                    })));
                }
                parts.push(shell(&r.url));
                out = parts.join(" \\\n  ");
            }
            "python" => {
                out.push_str("import requests\n\n");
                out.push_str(&format!("response = requests.request(\n    {},\n    {},\n", quoted(&r.method), quoted(&r.url)));
                if !headers.is_empty() {
                    out.push_str("    headers={\n");
                    for (n, v) in &headers {
                        out.push_str(&format!("        {}: {},\n", quoted(n), quoted(v)));
                    }
                    out.push_str("    },\n");
                }
                let text: Vec<_> = fields.iter().filter(|f| f.1.is_none()).collect();
                if !text.is_empty() {
                    out.push_str("    data={\n");
                    for (name, _, value) in text {
                        out.push_str(&format!("        {}: {},\n", quoted(name), quoted(value)));
                    }
                    out.push_str("    },\n");
                }
                let files: Vec<_> = fields.iter().filter(|f| f.1.is_some()).collect();
                if !files.is_empty() {
                    out.push_str("    files={\n");
                    for (name, file, _) in files {
                        let f = file.as_deref().unwrap_or("");
                        out.push_str(&format!("        {}: open({}, \"rb\"),  # the path the file was sent from\n", quoted(name), quoted(f)));
                    }
                    out.push_str("    },\n");
                }
                out.push_str(")\nprint(response.status_code)\nprint(response.text)\n");
            }
            "javascript" => {
                out.push_str("const form = new FormData();\n");
                for (name, file, text) in &fields {
                    match file {
                        Some(f) => out.push_str(&format!("form.append({}, new Blob([/* the contents of {} */]), {});\n", quoted(name), f.replace("*/", ""), quoted(f))),
                        None => out.push_str(&format!("form.append({}, {});\n", quoted(name), quoted(text))),
                    }
                }
                out.push_str(&format!("const response = await fetch({}, {{\n  method: {},\n", quoted(&r.url), quoted(&r.method)));
                if !headers.is_empty() {
                    out.push_str("  headers: {\n");
                    for (n, v) in &headers {
                        out.push_str(&format!("    {}: {},\n", quoted(n), quoted(v)));
                    }
                    out.push_str("  },\n");
                }
                out.push_str("  body: form,\n});\nconsole.log(response.status, await response.text());\n");
            }
            "httpie" => {
                out.push_str(&format!("http --form {} {}", r.method, shell(&r.url)));
                for (n, v) in &headers {
                    out.push_str(&format!(" \\\n  {}", shell(&format!("{n}:{v}"))));
                }
                for (name, file, text) in &fields {
                    out.push_str(&format!(" \\\n  {}", shell(&match file {
                        Some(f) => format!("{name}@{f}"),
                        None => format!("{name}={text}"),
                    })));
                }
            }
            // the others carry the bytes as they are
            _ => return generate_plain(language, r),
        }
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return Some(out);
    }
    generate_plain(language, r)
}

fn generate_plain(language: &str, r: &Resolved) -> Option<String> {
    let body = String::from_utf8_lossy(&r.body).into_owned();
    let mut out = String::new();
    match language {
        "curl" => {
            let mut parts = vec!["curl".to_string()];
            if r.method != "GET" {
                parts.push(format!("-X {}", r.method));
            }
            parts.extend(r.headers.iter().map(|(n, v)| format!("-H {}", shell(&format!("{n}: {v}")))));
            if !body.is_empty() {
                parts.push(format!("--data-binary {}", shell(&body)));
            }
            parts.push(shell(&r.url));
            out = parts.join(if parts.len() <= 2 { " " } else { " \\\n  " });
        }
        "httpie" => {
            out.push_str(&format!("http {} {}", r.method, shell(&r.url)));
            for (n, v) in &r.headers {
                out.push_str(&format!(" \\\n  {}", shell(&format!("{n}:{v}"))));
            }
            if !body.is_empty() {
                out = format!("printf %s {} | {out}", shell(&body));
            }
        }
        "python" => {
            out.push_str("import requests\n\n");
            out.push_str(&format!("response = requests.request(\n    {},\n    {},\n", quoted(&r.method), quoted(&r.url)));
            if !r.headers.is_empty() {
                out.push_str("    headers={\n");
                for (n, v) in &r.headers {
                    out.push_str(&format!("        {}: {},\n", quoted(n), quoted(v)));
                }
                out.push_str("    },\n");
            }
            if !body.is_empty() {
                out.push_str(&format!("    data={},\n", quoted(&body)));
            }
            out.push_str(")\nprint(response.status_code)\nprint(response.text)\n");
        }
        "javascript" => {
            out.push_str(&format!("const response = await fetch({}, {{\n  method: {},\n", quoted(&r.url), quoted(&r.method)));
            if !r.headers.is_empty() {
                out.push_str("  headers: {\n");
                for (n, v) in &r.headers {
                    out.push_str(&format!("    {}: {},\n", quoted(n), quoted(v)));
                }
                out.push_str("  },\n");
            }
            if !body.is_empty() {
                out.push_str(&format!("  body: {},\n", quoted(&body)));
            }
            out.push_str("});\nconsole.log(response.status, await response.text());\n");
        }
        "go" => {
            out.push_str("package main\n\nimport (\n\t\"fmt\"\n\t\"io\"\n\t\"net/http\"\n\t\"strings\"\n)\n\nfunc main() {\n");
            out.push_str(&format!("\tbody := strings.NewReader({})\n", quoted(&body)));
            out.push_str(&format!("\treq, err := http.NewRequest({}, {}, body)\n\tif err != nil {{\n\t\tpanic(err)\n\t}}\n", quoted(&r.method), quoted(&r.url)));
            for (n, v) in &r.headers {
                out.push_str(&format!("\treq.Header.Add({}, {})\n", quoted(n), quoted(v)));
            }
            out.push_str("\tres, err := http.DefaultClient.Do(req)\n\tif err != nil {\n\t\tpanic(err)\n\t}\n\tdefer res.Body.Close()\n\tdata, _ := io.ReadAll(res.Body)\n\tfmt.Println(res.StatusCode, string(data))\n}\n");
        }
        _ => return None,
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post() -> Resolved {
        Resolved { method: "POST".into(), url: "https://a.test/x?y=1".into(), headers: vec![("Content-Type".into(), "application/json".into()), ("X-Q".into(), "say \"hi\"".into())], body: b"{\"k\":\"it's\"}".to_vec() }
    }

    #[test]
    fn every_language_carries_the_whole_request() {
        for (lang, _) in LANGUAGES {
            let code = generate(lang, &post()).unwrap();
            assert!(code.contains("a.test/x?y=1"), "{lang}: {code}");
            assert!(code.contains("application/json"), "{lang}");
            assert!(code.contains("POST"), "{lang}");
        }
        assert!(generate("cobol", &post()).is_none());
    }

    #[test]
    fn quoting_is_right_for_each_family() {
        let curl = generate("curl", &post()).unwrap();
        assert!(curl.contains("--data-binary '{\"k\":\"it'\\''s\"}'"), "{curl}");
        let py = generate("python", &post()).unwrap();
        assert!(py.contains(r#""X-Q": "say \"hi\"","#), "{py}");
        assert!(py.contains(r#"data="{\"k\":\"it's\"}""#), "{py}");
    }

    #[test]
    fn a_multipart_body_becomes_fields_not_bytes() {
        let boundary = "----B";
        let body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\none\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"f\"; filename=\"n.txt\"\r\nContent-Type: text/plain\r\n\r\nSECRET-BYTES\r\n--{boundary}--\r\n");
        let r = Resolved { method: "POST".into(), url: "https://a.test/up".into(), headers: vec![("Content-Type".into(), format!("multipart/form-data; boundary={boundary}"))], body: body.into_bytes() };
        let curl = generate("curl", &r).unwrap();
        assert!(curl.contains("-F 'a=one'") && curl.contains("-F 'f=@n.txt'") && !curl.contains("boundary") && !curl.contains("SECRET"), "{curl}");
        let py = generate("python", &r).unwrap();
        assert!(py.contains("\"a\": \"one\"") && py.contains("files={") && !py.contains("boundary"), "{py}");
        assert!(generate("javascript", &r).unwrap().contains("form.append(\"a\", \"one\")"));
        assert!(generate("httpie", &r).unwrap().contains("'f@n.txt'"));
        assert!(generate("go", &r).is_some());
    }

    #[test]
    fn a_get_has_no_body_or_method_flag() {
        let get = Resolved { method: "GET".into(), url: "https://a.test".into(), headers: vec![], body: vec![] };
        assert_eq!(generate("curl", &get).unwrap(), "curl 'https://a.test'\n");
        assert!(!generate("javascript", &get).unwrap().contains("body:"));
    }
}

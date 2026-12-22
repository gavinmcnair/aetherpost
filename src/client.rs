//! Sending a request and recording what came back, as an exchange like any the proxy sees.

use std::time::{Duration, Instant, SystemTime};

use crate::exchange::{Exchange, Headers, header};
use crate::proxy;
use crate::request::Resolved;
use crate::tls::Tls;

const MAX_REDIRECTS: usize = 10;

/// Where a Location header leads, from the URL that gave it
pub fn join(base: &str, location: &str) -> String {
    if location.contains("://") {
        return location.to_string();
    }
    let scheme_end = base.find("://").map_or(0, |i| i + 3);
    let origin_end = base[scheme_end..].find(['/', '?']).map_or(base.len(), |i| i + scheme_end);
    let (origin, path) = base.split_at(origin_end);
    if let Some(rest) = location.strip_prefix("//") {
        return format!("{}//{rest}", &base[..scheme_end - if scheme_end > 0 { 2 } else { 0 }].trim_end_matches('/'));
    }
    if location.starts_with('/') {
        return format!("{origin}{location}");
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let dir = path.rsplit_once('/').map_or("/", |(d, _)| if d.is_empty() { "/" } else { &path[..d.len() + 1] });
    format!("{origin}{dir}{location}")
}

fn with_defaults(headers: &Headers) -> Headers {
    let mut out = headers.clone();
    for (name, value) in [("User-Agent", "Aetherpost/0.1"), ("Accept", "*/*"), ("Accept-Encoding", "gzip, deflate, br")] {
        if header(&out, name).is_none() {
            out.push((name.into(), value.into()));
        }
    }
    out
}

/// Sends the request. What happens, good or bad, is in the exchange that comes back.
pub fn send(request: &Resolved, tls: &Tls, follow_redirects: bool) -> Exchange {
    let began = Instant::now();
    let headers = with_defaults(&request.headers);
    let mut exchange = Exchange {
        started: Some(SystemTime::now()),
        method: request.method.clone(),
        request_headers: headers.clone(),
        request_body: request.body.clone(),
        version: "HTTP/1.1".into(),
        sent: true,
        ..Default::default()
    };
    // the URL of the first request, taken apart as the proxy does
    let first = proxy::fetch_parts(&request.url, &headers);
    match first {
        Some((scheme, host, port, path)) => (exchange.scheme, exchange.host, exchange.port, exchange.path) = (scheme, host, port, path),
        None => {
            exchange.error = Some("That is not a URL with a host. Start it with http:// or https://".into());
            return exchange;
        }
    }
    let (mut method, mut url, mut body, mut hops) = (request.method.clone(), request.url.clone(), request.body.clone(), 0);
    let mut headers = headers;
    loop {
        match proxy::fetch(&method, &url, &headers, &body, tls) {
            Ok(answer) => {
                let location = header(&answer.headers, "location").map(|l| join(&url, l));
                let redirect = matches!(answer.status, 301 | 302 | 303 | 307 | 308);
                if let (true, true, Some(next)) = (follow_redirects, redirect, location) {
                    if hops >= MAX_REDIRECTS {
                        exchange.error = Some(format!("More than {MAX_REDIRECTS} redirects"));
                        break;
                    }
                    hops += 1;
                    // 303, and 301/302 after a POST, are asked again as a GET without a body
                    if answer.status == 303 || (matches!(answer.status, 301 | 302) && method == "POST") {
                        method = "GET".into();
                        body.clear();
                        headers.retain(|(n, _)| !matches!(n.to_ascii_lowercase().as_str(), "content-type" | "content-length"));
                    }
                    // another host must not get the credentials meant for this one
                    if proxy::fetch_parts(&next, &headers).map(|p| p.1) != proxy::fetch_parts(&url, &headers).map(|p| p.1) {
                        headers.retain(|(n, _)| !n.eq_ignore_ascii_case("authorization"));
                    }
                    headers.retain(|(n, _)| !n.eq_ignore_ascii_case("host"));
                    url = next;
                    continue;
                }
                exchange.status = Some(answer.status);
                exchange.reason = answer.reason;
                exchange.bytes_down = answer.body.len() as u64;
                exchange.response_headers = answer.headers;
                exchange.response_body = answer.body;
                if hops > 0 {
                    exchange.note = Some(format!("Followed {hops} redirect{} to {url}", if hops == 1 { "" } else { "s" }));
                }
            }
            Err(e) => exchange.error = Some(e.to_string()),
        }
        break;
    }
    exchange.duration = Some(began.elapsed().max(Duration::from_micros(1)));
    exchange
}

/// Sends the same request again and again: `count` times, `concurrency` at once, with a pause
/// of `delay` between the requests of one sender. Each answer is added to the store; `done` is
/// called after each one.
pub fn repeat(
    request: Resolved,
    tls: std::sync::Arc<Tls>,
    store: crate::exchange::Store,
    count: usize,
    concurrency: usize,
    delay: Duration,
    done: impl Fn() + Send + Sync + 'static,
) {
    let senders = concurrency.clamp(1, count.max(1));
    let done = std::sync::Arc::new(done);
    for sender in 0..senders {
        // the requests are shared out evenly
        let mine = count / senders + usize::from(sender < count % senders);
        let (request, tls, store, done) = (request.clone(), tls.clone(), store.clone(), done.clone());
        std::thread::spawn(move || {
            for n in 0..mine {
                if n > 0 {
                    std::thread::sleep(delay);
                }
                store.add(send(&request, &tls, false));
                done();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tls::{Policy, Tls};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn joins_locations() {
        assert_eq!(join("http://a.com/x/y?q=1", "/z"), "http://a.com/z");
        assert_eq!(join("http://a.com/x/y?q=1", "z"), "http://a.com/x/z");
        assert_eq!(join("http://a.com", "z"), "http://a.com/z");
        assert_eq!(join("http://a.com/x", "https://b.com/p"), "https://b.com/p");
        assert_eq!(join("https://a.com/x", "//b.com/p"), "https://b.com/p");
    }

    /// Answers each request with the next of these, and reports what it was sent
    fn server(answers: Vec<&'static str>) -> (u16, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut seen = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                    let end = line.trim().is_empty();
                    seen.push_str(&line);
                    if end {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                seen.push_str(&String::from_utf8_lossy(&body));
                let _ = tx.send(seen);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        (port, rx)
    }

    fn resolved(method: &str, url: String, body: &str) -> Resolved {
        Resolved { method: method.into(), url, headers: vec![("Authorization".into(), "Bearer s3cret".into())], body: body.as_bytes().to_vec() }
    }

    #[test]
    fn sends_and_records() {
        let (port, seen) = server(vec!["HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"]);
        let tls = Tls::new(None, Policy::default());
        let e = send(&resolved("POST", format!("http://127.0.0.1:{port}/items"), "hello"), &tls, true);
        assert!(e.sent && e.error.is_none(), "{:?}", e.error);
        assert_eq!((e.status, e.response_body.as_slice()), (Some(201), &b"{}"[..]));
        assert_eq!((e.host.as_str(), e.path.as_str()), ("127.0.0.1", "/items"));
        let request = seen.recv().unwrap();
        assert!(request.starts_with("POST /items HTTP/1.1\r\n"), "{request}");
        assert!(request.contains(&format!("Host: 127.0.0.1:{port}\r\n")), "{request}");
        assert!(request.contains("User-Agent: Aetherpost/0.1"), "{request}");
        assert!(request.ends_with("hello"), "{request}");
    }

    #[test]
    fn follows_redirects_as_browsers_do() {
        let (port, seen) = server(vec![
            "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone",
        ]);
        let tls = Tls::new(None, Policy::default());
        let e = send(&resolved("POST", format!("http://127.0.0.1:{port}/start"), "data"), &tls, true);
        assert_eq!((e.status, e.response_body.as_slice()), (Some(200), &b"done"[..]));
        assert!(e.note.as_deref().unwrap().starts_with("Followed 1 redirect to"), "{:?}", e.note);
        // what the user sent is what is recorded
        assert_eq!((e.method.as_str(), e.path.as_str()), ("POST", "/start"));
        seen.recv().unwrap();
        let second = seen.recv().unwrap();
        assert!(second.starts_with("GET /next HTTP/1.1"), "{second}");
        assert!(second.contains("Bearer s3cret"), "the same host keeps its credentials: {second}");
        assert!(!second.contains("data"), "{second}");
    }

    #[test]
    fn redirects_can_be_left_alone() {
        let (port, _seen) = server(vec!["HTTP/1.1 301 Moved\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n"]);
        let tls = Tls::new(None, Policy::default());
        let e = send(&resolved("GET", format!("http://127.0.0.1:{port}/"), ""), &tls, false);
        assert_eq!(e.status, Some(301));
    }

    #[test]
    fn repeats_with_several_senders() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                            break;
                        }
                    }
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n.");
                });
            }
        });
        let store = crate::exchange::Store::default();
        let tls = Tls::new(None, Policy::default());
        repeat(resolved("GET", format!("http://127.0.0.1:{port}/"), ""), tls, store.clone(), 7, 3, Duration::from_millis(1), || {});
        for _ in 0..200 {
            if store.len() == 7 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(store.len(), 7);
        assert!(store.with(|items| items.iter().all(|e| e.sent && e.status == Some(200))));
    }

    #[test]
    fn says_what_went_wrong() {
        let tls = Tls::new(None, Policy::default());
        assert!(send(&resolved("GET", "not a url".into(), ""), &tls, true).error.unwrap().contains("URL"));
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let e = send(&resolved("GET", format!("http://127.0.0.1:{free}/"), ""), &tls, true);
        assert!(e.error.is_some() && e.status.is_none());
    }
}

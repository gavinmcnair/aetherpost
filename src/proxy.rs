//! The forward proxy. Plain HTTP is read, recorded and passed on. HTTPS (CONNECT) is passed
//! through as a tunnel, or, for the hosts the SSL proxying rules allow, opened: the program is
//! shown a certificate made here, and its requests are read, recorded and sent on to the real
//! server over a new TLS connection.
//!
//! One thread for each client connection. Bodies are read whole (and chunked bodies are
//! decoded), which is right for debugging; streaming comes with the later protocols.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, ServerConnection, StreamOwned};

use crate::exchange::{Exchange, Headers, Store, header};
use crate::rules::{self, Decision, Engine, Message, Pause, Side};
use crate::tls::{Policy, Tls};

const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 256 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Proxy {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Proxy {
    /// A proxy that passes HTTPS through unopened
    pub fn start(addr: &str, store: Store) -> io::Result<Proxy> {
        Proxy::start_with(addr, store, Tls::new(None, Policy::default()))
    }

    pub fn start_with(addr: &str, store: Store, tls: Arc<Tls>) -> io::Result<Proxy> {
        Proxy::start_full(addr, store, tls, Arc::new(Engine::new(Vec::new())))
    }

    /// With rules and breakpoints
    pub fn start_full(addr: &str, store: Store, tls: Arc<Tls>, engine: Arc<Engine>) -> io::Result<Proxy> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::Builder::new().name("proxy".into()).spawn(move || {
            for client in listener.incoming() {
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(client) = client else { continue };
                let (store, tls, engine) = (store.clone(), tls.clone(), engine.clone());
                let _ = thread::Builder::new().name("proxy-client".into()).spawn(move || {
                    let _ = serve(client, &store, &tls, &engine);
                });
            }
        })?;
        Ok(Proxy { addr, stop, thread: Some(thread) })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // wakes the accepting thread, which then sees the flag
        let wake = SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), self.addr.port());
        let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(500));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The first line and the headers of a message
pub(crate) fn read_head(reader: &mut impl BufRead) -> io::Result<Option<(String, Headers)>> {
    let mut first = String::new();
    let mut total = 0;
    // blank lines before a request are allowed and skipped
    loop {
        first.clear();
        let n = reader.read_line(&mut first)?;
        if n == 0 {
            return Ok(None);
        }
        total += n;
        if !first.trim().is_empty() {
            break;
        }
    }
    let mut headers = Headers::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        total += n;
        if n == 0 || total > MAX_HEAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the header is too long or cut off"));
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    Ok(Some((first.trim_end().to_string(), headers)))
}

fn is_chunked(headers: &Headers) -> bool {
    header(headers, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
}

/// The body that follows a head. `to_end` reads until the connection closes when no length is given.
pub(crate) fn read_body(reader: &mut impl BufRead, headers: &Headers, to_end: bool) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    if is_chunked(headers) {
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let size = line.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            if size == 0 {
                // trailers, up to the blank line
                loop {
                    let mut trailer = String::new();
                    if reader.read_line(&mut trailer)? == 0 || trailer.trim().is_empty() {
                        break;
                    }
                }
                return Ok(body);
            }
            if body.len() + size > MAX_BODY {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "the body is too large"));
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
        }
    }
    if let Some(length) = header(headers, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        if length > MAX_BODY {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the body is too large"));
        }
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    } else if to_end {
        // a server that ends the TLS connection without saying so has still sent what it sent
        match reader.take(MAX_BODY as u64).read_to_end(&mut body) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
            other => {
                other?;
            }
        }
    }
    Ok(body)
}

/// Where a request is going, from its target and Host header
fn destination(target: &str, headers: &Headers) -> Option<(String, String, u16, String)> {
    let (scheme, rest) = match target.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest.to_string()),
        None => ("http".to_string(), format!("{}{}", header(headers, "host")?, target)),
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], rest[i..].to_string()),
        Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
        None => (rest.as_str(), "/".to_string()),
    };
    let default = if scheme == "https" { 443 } else { 80 };
    let (host, port) = split_host_port(authority, default)?;
    Some((scheme, host, port, path))
}

fn split_host_port(authority: &str, default: u16) -> Option<(String, u16)> {
    let authority = authority.rsplit('@').next()?;
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = after.strip_prefix(':').map(str::parse).transpose().ok()?.unwrap_or(default);
        return Some((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host.to_string(), port.parse().ok()?)),
        None => Some((authority.to_string(), default)),
    }
}

fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{host} was not found"));
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The connection to a server, with or without TLS
pub(crate) enum Upstream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Upstream {
    pub(crate) fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Upstream::Plain(s) => s.set_read_timeout(timeout),
            Upstream::Tls(s) => s.sock.set_read_timeout(timeout),
        }
    }
}

impl Read for Upstream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Upstream::Plain(s) => s.read(buf),
            Upstream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Upstream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Upstream::Plain(s) => s.write(buf),
            Upstream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Upstream::Plain(s) => s.flush(),
            Upstream::Tls(s) => s.flush(),
        }
    }
}

pub(crate) fn open_upstream(host: &str, port: u16, secure: bool, tls: &Tls, via: Option<&str>) -> io::Result<Upstream> {
    // "via" is where to connect instead of what the name says; the name is still what is asked for
    let mut tcp = match via {
        Some(address) => {
            let (h, p) = split_host_port(address, port).unwrap_or((address.to_string(), port));
            connect(&h, p)?
        }
        None => connect(host, port)?,
    };
    tcp.set_read_timeout(Some(IDLE_TIMEOUT))?;
    if !secure {
        return Ok(Upstream::Plain(tcp));
    }
    let name = ServerName::try_from(host.to_string()).map_err(io::Error::other)?;
    let mut conn = ClientConnection::new(tls.client_config()?, name).map_err(io::Error::other)?;
    // the handshake is done here, so that a certificate that is not trusted is told as such
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp)?;
    }
    Ok(Upstream::Tls(Box::new(StreamOwned::new(conn, tcp))))
}

fn plain_error(client: &mut impl Write, status: u16, reason: &str, text: &str) {
    let body = format!("Aetherpost: {text}\n");
    let _ = write!(
        client,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// Where the requests of a decrypted connection go: what the program asked to connect to
struct Target {
    host: String,
    port: u16,
}

enum Next {
    Done,
    Connect { target: String, version: String, headers: Headers },
    Upgraded(BufReader<Upstream>, u64),
}

fn serve(client: TcpStream, store: &Store, tls: &Arc<Tls>, engine: &Engine) -> io::Result<()> {
    client.set_read_timeout(Some(IDLE_TIMEOUT))?;
    let mut reader = BufReader::new(client);
    match request_loop(&mut reader, None, store, tls, engine)? {
        Next::Done => Ok(()),
        Next::Connect { target, version, headers } => connect_request(reader, &target, &version, headers, store, tls, engine),
        Next::Upgraded(upstream, id) => {
            pipe_upgraded(reader, upstream, store, id);
            Ok(())
        }
    }
}

/// Reads requests one after the other, and answers each from its server
fn request_loop<S: Read + Write>(reader: &mut BufReader<S>, fixed: Option<&Target>, store: &Store, tls: &Tls, engine: &Engine) -> io::Result<Next> {
    while let Some((line, headers)) = read_head(reader)? {
        let mut parts = line.split_whitespace();
        let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
            plain_error(reader.get_mut(), 400, "Bad Request", "that is not an HTTP request");
            return Ok(Next::Done);
        };
        if method.eq_ignore_ascii_case("CONNECT") {
            if fixed.is_some() {
                plain_error(reader.get_mut(), 400, "Bad Request", "CONNECT inside a tunnel is not supported");
                return Ok(Next::Done);
            }
            return Ok(Next::Connect { target: target.to_string(), version: version.to_string(), headers });
        }
        let keep_alive = version == "HTTP/1.1"
            && !header(&headers, "connection").is_some_and(|v| v.to_ascii_lowercase().contains("close"))
            && !header(&headers, "proxy-connection").is_some_and(|v| v.to_ascii_lowercase().contains("close"));
        let body = read_body(reader, &headers, false)?;
        let (scheme, host, port, path) = match fixed {
            Some(t) => {
                // inside the tunnel the target is only the path (or, from a proxy-aware client, a full URL)
                let path = destination(target, &headers).map_or_else(|| target.to_string(), |d| d.3);
                ("https".to_string(), t.host.clone(), t.port, path)
            }
            None => match destination(target, &headers) {
                Some(d) => d,
                None => {
                    plain_error(reader.get_mut(), 400, "Bad Request", "the request does not say where it is going");
                    return Ok(Next::Done);
                }
            },
        };
        let upgrading = header(&headers, "upgrade").is_some();
        let id = store.capture(Exchange {
            started: Some(SystemTime::now()),
            method: method.to_string(),
            scheme: scheme.clone(),
            host: host.clone(),
            port,
            path: path.clone(),
            version: version.to_string(),
            request_headers: headers.clone(),
            request_body: body.clone(),
            open: true,
            ..Default::default()
        });
        let began = Instant::now();
        let (mut method, mut scheme, mut host, mut port, mut path) = (method.to_string(), scheme, host, port, path);
        let (mut headers, mut body) = (headers, body);
        let matched = engine.matching(&method, &host, &path);
        let mut applied: Vec<String> = Vec::new();
        let outcome = match rules::local_answer(&matched, &path) {
            // answered here, nothing is sent on
            Some(local) => local
                .map(|l| {
                    applied.push(l.rule);
                    Response { status: l.status, reason: rules::reason(l.status).into(), headers: l.headers, body: l.body, upstream: None }
                })
                .map_err(io::Error::other),
            None => {
                if let Some((s, h, p, new_path, name)) = rules::remap(&matched, &scheme, &host, port, &path) {
                    (scheme, host, port, path) = (s, h, p, new_path);
                    applied.push(name);
                }
                let via = rules::resolve(&matched);
                applied.extend(rules::edit(&matched, Side::Request, &mut Message { headers: &mut headers, body: &mut body, status: None }));
                if let Some((_, latency)) = rules::throttle(&matched) {
                    thread::sleep(Duration::from_millis(u64::from(latency)));
                }
                let mut stopped = false;
                if let Some(rule) = rules::breakpoint(&matched, Side::Request) {
                    let pause = Pause { id, side: Side::Request, rule, host: host.clone(), method: method.clone(), path: path.clone(), status: 0, headers: headers.clone(), body: body.clone() };
                    match engine.pause(pause) {
                        Decision::Continue(edited) => {
                            (method, path, headers, body) = (edited.method, edited.path, edited.headers, edited.body);
                            applied.push("breakpoint".into());
                        }
                        Decision::Abort => stopped = true,
                    }
                }
                // what is sent on is what is recorded
                store.update(id, |e| {
                    e.method = method.clone();
                    e.scheme = scheme.clone();
                    e.host = host.clone();
                    e.port = port;
                    e.path = path.clone();
                    e.request_headers = headers.clone();
                    e.request_body = body.clone();
                });
                let mut outcome = if stopped {
                    Err(io::Error::other("Stopped at a breakpoint"))
                } else {
                    forward(&method, &host, port, &path, &headers, &body, scheme == "https", tls, via.as_deref())
                };
                let mut abort_response = false;
                if let Some(response) = outcome.as_mut().ok().filter(|r| r.status != 101) {
                    let before = response.status;
                    applied.extend(rules::edit(
                        &matched,
                        Side::Response,
                        &mut Message { headers: &mut response.headers, body: &mut response.body, status: Some(&mut response.status) },
                    ));
                    if response.status != before {
                        response.reason = rules::reason(response.status).into();
                    }
                    if let Some(rule) = rules::breakpoint(&matched, Side::Response) {
                        // the body is shown as it reads, so it is decoded for the edit
                        let (plain, _) = crate::content::decode(&response.headers, &response.body);
                        let plain = plain.into_owned();
                        if plain.len() != response.body.len() || header(&response.headers, "content-encoding").is_some() {
                            response.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("content-encoding"));
                            response.body = plain;
                        }
                        let pause = Pause {
                            id,
                            side: Side::Response,
                            rule,
                            host: host.clone(),
                            method: method.clone(),
                            path: path.clone(),
                            status: response.status,
                            headers: response.headers.clone(),
                            body: response.body.clone(),
                        };
                        match engine.pause(pause) {
                            Decision::Continue(edited) => {
                                response.status = edited.status;
                                response.reason = rules::reason(edited.status).into();
                                (response.headers, response.body) = (edited.headers, edited.body);
                                applied.push("breakpoint".into());
                            }
                            Decision::Abort => abort_response = true,
                        }
                    }
                    if let (false, Some((kbps, _))) = (abort_response, rules::throttle(&matched)) {
                        thread::sleep(rules::transfer_time(response.body.len(), kbps));
                    }
                }
                if abort_response {
                    outcome = Err(io::Error::other("Stopped at a breakpoint"));
                }
                outcome
            }
        };
        if !applied.is_empty() {
            store.update(id, |e| e.note = Some(format!("Rules: {}", applied.join(", "))));
        }
        let keep_alive = keep_alive && !upgrading;
        match outcome {
            Ok(mut response) => {
                let upgraded = response.status == 101;
                let mut out = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason).into_bytes();
                for (name, value) in &response.headers {
                    let lower = name.to_ascii_lowercase();
                    if matches!(lower.as_str(), "transfer-encoding" | "content-length" | "keep-alive" | "proxy-connection")
                        || (lower == "connection" && !upgraded)
                    {
                        continue;
                    }
                    out.extend(format!("{name}: {value}\r\n").bytes());
                }
                if !upgraded {
                    out.extend(format!("Content-Length: {}\r\n", response.body.len()).bytes());
                    out.extend(if keep_alive { "Connection: keep-alive\r\n" } else { "Connection: close\r\n" }.bytes());
                }
                out.extend(b"\r\n");
                out.extend(&response.body);
                let sent = reader.get_mut().write_all(&out).and_then(|()| reader.get_mut().flush());
                store.update(id, |e| {
                    e.status = Some(response.status);
                    e.reason = response.reason.clone();
                    e.response_headers = response.headers.clone();
                    e.bytes_down = response.body.len() as u64;
                    e.response_body = std::mem::take(&mut response.body);
                    e.duration = Some(began.elapsed());
                    e.open = false;
                });
                sent?;
                if let Some(upstream) = response.upstream.filter(|_| upgraded) {
                    // WebSocket and the like: from here on it is bytes both ways
                    return Ok(Next::Upgraded(upstream, id));
                }
            }
            Err(e) => {
                let text = e.to_string();
                let (status, reason) = (502, "Bad Gateway");
                plain_error(reader.get_mut(), status, reason, &format!("{host}: {text}"));
                store.update(id, |e| {
                    e.error = Some(text);
                    e.duration = Some(began.elapsed());
                    e.open = false;
                });
                return Ok(Next::Done);
            }
        }
        if !keep_alive {
            break;
        }
    }
    Ok(Next::Done)
}

struct Response {
    status: u16,
    reason: String,
    headers: Headers,
    body: Vec<u8>,
    /// Kept for an upgraded connection
    upstream: Option<BufReader<Upstream>>,
}

/// Sends the request to its server and reads the whole answer
#[allow(clippy::too_many_arguments)]
fn forward(method: &str, host: &str, port: u16, path: &str, headers: &Headers, body: &[u8], secure: bool, tls: &Tls, via: Option<&str>) -> io::Result<Response> {
    let mut upstream = open_upstream(host, port, secure, tls, via)?;
    let upgrading = header(headers, "upgrade").is_some();
    let mut out = format!("{method} {path} HTTP/1.1\r\n");
    let mut has_host = false;
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "proxy-connection" | "proxy-authorization" | "keep-alive" | "transfer-encoding" | "content-length" | "expect" => continue,
            "connection" if !upgrading => continue,
            "host" => has_host = true,
            _ => {}
        }
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_host {
        let name = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
        match port == if secure { 443 } else { 80 } {
            true => out.push_str(&format!("Host: {name}\r\n")),
            false => out.push_str(&format!("Host: {name}:{port}\r\n")),
        }
    }
    if !body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    if !upgrading {
        out.push_str("Connection: close\r\n");
    }
    out.push_str("\r\n");
    let mut request = out.into_bytes();
    request.extend_from_slice(body);
    upstream.write_all(&request)?;
    upstream.flush()?;

    let mut reader = BufReader::new(upstream);
    loop {
        let (line, headers) = read_head(&mut reader)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection"))?;
        let mut parts = line.splitn(3, ' ');
        let _version = parts.next();
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the server did not answer in HTTP"))?;
        let reason = parts.next().unwrap_or("").to_string();
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        if status == 101 {
            return Ok(Response { status, reason, headers, body: Vec::new(), upstream: Some(reader) });
        }
        let without_body = method == "HEAD" || status == 204 || status == 304;
        let body = if without_body { Vec::new() } else { read_body(&mut reader, &headers, true)? };
        return Ok(Response { status, reason, headers, body, upstream: None });
    }
}

/// What a server answered
pub struct Answer {
    pub status: u16,
    pub reason: String,
    pub headers: Headers,
    pub body: Vec<u8>,
}

/// The scheme, host, port and path of an absolute URL
pub fn fetch_parts(url: &str, headers: &Headers) -> Option<(String, String, u16, String)> {
    if !url.contains("://") {
        return None;
    }
    destination(url, headers)
}

/// Makes one request to an absolute URL, without a proxy, for the client half of the app
pub fn fetch(method: &str, url: &str, headers: &Headers, body: &[u8], tls: &Tls) -> io::Result<Answer> {
    let (scheme, host, port, path) = destination(url, headers).ok_or_else(|| io::Error::other("that is not a URL with a host"))?;
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(io::Error::other(format!("{scheme}:// is not supported")));
    }
    if header(headers, "upgrade").is_some() {
        return Err(io::Error::other("upgrading the connection (WebSocket) is not supported yet"));
    }
    let r = forward(method, &host, port, &path, headers, body, scheme == "https", tls, None)?;
    Ok(Answer { status: r.status, reason: r.reason, headers: r.headers, body: r.body })
}

/// CONNECT: opened when the rules say so, otherwise bytes both ways, counted
fn connect_request(
    mut reader: BufReader<TcpStream>,
    target: &str,
    version: &str,
    headers: Headers,
    store: &Store,
    tls: &Arc<Tls>,
    engine: &Engine,
) -> io::Result<()> {
    let Some((host, port)) = split_host_port(target, 443) else {
        plain_error(reader.get_mut(), 400, "Bad Request", "that is not a host and port");
        return Ok(());
    };
    let exchange = |error: Option<String>| Exchange {
        started: Some(SystemTime::now()),
        method: "CONNECT".into(),
        scheme: "https".into(),
        host: host.clone(),
        port,
        version: version.to_string(),
        request_headers: headers.clone(),
        tunnel: true,
        open: error.is_none(),
        error,
        ..Default::default()
    };
    if tls.applies(&host) {
        return intercept(reader, &host, port, store, tls, engine, exchange);
    }
    // rules about a tunnel: the host can be blocked, or found at another address
    let matched = engine.matching("CONNECT", &host, "");
    if let Some(Ok(local)) = rules::local_answer(&matched, "").filter(|a| a.as_ref().is_ok_and(|l| l.status >= 400)) {
        plain_error(reader.get_mut(), local.status, rules::reason(local.status), &format!("{host} is blocked ({})", local.rule));
        let mut blocked = exchange(Some(format!("Blocked by rule {}", local.rule)));
        blocked.status = Some(local.status);
        store.capture(blocked);
        return Ok(());
    }
    let id = store.capture(exchange(None));
    let began = Instant::now();
    let via = rules::resolve(&matched);
    let mut upstream = match via.as_deref().map_or_else(|| connect(&host, port), |a| {
        let (h, p) = split_host_port(a, port).unwrap_or((a.to_string(), port));
        connect(&h, p)
    }) {
        Ok(upstream) => upstream,
        Err(e) => {
            plain_error(reader.get_mut(), 502, "Bad Gateway", &format!("could not reach {host}: {e}"));
            store.update(id, |x| {
                x.error = Some(e.to_string());
                x.duration = Some(began.elapsed());
                x.open = false;
            });
            return Ok(());
        }
    };
    reader.get_mut().write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    store.update(id, |e| {
        e.status = Some(200);
        e.reason = "Connection Established".into();
    });
    // what the client sent right behind the request
    let early = reader.buffer().to_vec();
    upstream.write_all(&early)?;
    let (up, down) = pipe(reader.into_inner(), upstream);
    store.update(id, |e| {
        e.bytes_up = up + early.len() as u64;
        e.bytes_down = down;
        e.duration = Some(began.elapsed());
        e.open = false;
    });
    Ok(())
}

/// Shows the program a certificate for the host, then serves what it asks inside the tunnel
fn intercept(
    mut reader: BufReader<TcpStream>,
    host: &str,
    port: u16,
    store: &Store,
    tls: &Arc<Tls>,
    engine: &Engine,
    exchange: impl Fn(Option<String>) -> Exchange,
) -> io::Result<()> {
    let config = match tls.server_config(host) {
        Ok(config) => config,
        Err(e) => {
            plain_error(reader.get_mut(), 502, "Bad Gateway", &format!("no certificate could be made for {host}: {e}"));
            store.capture(exchange(Some(format!("No certificate could be made: {e}"))));
            return Ok(());
        }
    };
    reader.get_mut().write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    let mut tcp = reader.into_inner();
    let mut conn = ServerConnection::new(config).map_err(io::Error::other)?;
    while conn.is_handshaking() {
        if let Err(e) = conn.complete_io(&mut tcp) {
            tls.refuse(host);
            // not a failure of the request: a program that pins its own certificates (Chrome does for
            // its own services) always does this. It is shown as a quiet tunnel with the reason.
            let mut refused = exchange(None);
            refused.tunnel = true;
            refused.open = false;
            refused.note = Some(format!(
                "The program did not accept the Aetherpost certificate ({e}). Either it has not been told to trust the Aetherpost root certificate, or it checks for its own (pinned). {host} passes through unopened for the next ten minutes."
            ));
            store.capture(refused);
            return Ok(());
        }
    }
    let mut reader = BufReader::new(StreamOwned::new(conn, tcp));
    let target = Target { host: host.to_string(), port };
    if let Next::Upgraded(upstream, id) = request_loop(&mut reader, Some(&target), store, tls, engine)? {
        // a WebSocket inside the opened connection: bytes both ways, until one side ends
        pipe_polling(reader, upstream, store, id);
        return Ok(());
    }
    // a polite goodbye, so that the program does not report a cut-off connection
    let stream = reader.get_mut();
    stream.conn.send_close_notify();
    let _ = stream.flush();
    Ok(())
}

/// Copies both ways until one side ends; returns the bytes up and down
fn pipe(client: TcpStream, upstream: TcpStream) -> (u64, u64) {
    let _ = client.set_read_timeout(None);
    let _ = upstream.set_read_timeout(None);
    let (Ok(mut from_client), Ok(mut to_client)) = (client.try_clone(), client.try_clone()) else { return (0, 0) };
    let (Ok(mut up_read), Ok(mut up_write)) = (upstream.try_clone(), upstream.try_clone()) else { return (0, 0) };
    let uploader = thread::spawn(move || {
        let n = io::copy(&mut from_client, &mut up_write).unwrap_or(0);
        let _ = up_write.shutdown(Shutdown::Write);
        n
    });
    let down = io::copy(&mut up_read, &mut to_client).unwrap_or(0);
    let _ = to_client.shutdown(Shutdown::Write);
    let up = uploader.join().unwrap_or(0);
    (up, down)
}

/// Bytes both ways between two streams that cannot be split between threads (a TLS stream), by
/// looking at each in turn with a short wait. What each had already read is passed on first.
fn pipe_polling(client: BufReader<StreamOwned<ServerConnection, TcpStream>>, server: BufReader<Upstream>, store: &Store, id: u64) {
    const WAIT: std::time::Duration = std::time::Duration::from_millis(20);
    let (early_up, early_down) = (client.buffer().to_vec(), server.buffer().to_vec());
    let (mut client, mut server) = (client.into_inner(), server.into_inner());
    let _ = client.sock.set_read_timeout(Some(WAIT));
    let _ = server.set_read_timeout(Some(WAIT));
    let (mut up_tap, mut down_tap) = (crate::ws::Tap::default(), crate::ws::Tap::default());
    record_frames(store, id, true, up_tap.feed(&early_up));
    record_frames(store, id, false, down_tap.feed(&early_down));
    if client.write_all(&early_down).and_then(|()| client.flush()).is_err() || server.write_all(&early_up).and_then(|()| server.flush()).is_err() {
        return;
    }
    let mut buf = [0u8; 16 * 1024];
    let idle = |e: &io::Error| matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut);
    loop {
        match client.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                record_frames(store, id, true, up_tap.feed(&buf[..n]));
                if server.write_all(&buf[..n]).and_then(|()| server.flush()).is_err() {
                    break;
                }
            }
            Err(e) if idle(&e) => {}
            Err(_) => break,
        }
        match server.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                record_frames(store, id, false, down_tap.feed(&buf[..n]));
                if client.write_all(&buf[..n]).and_then(|()| client.flush()).is_err() {
                    break;
                }
            }
            Err(e) if idle(&e) => {}
            Err(_) => break,
        }
    }
    client.conn.send_close_notify();
    let _ = client.flush();
}

/// Adds frames that were seen to the exchange
fn record_frames(store: &Store, id: u64, up: bool, frames: Vec<crate::ws::Frame>) {
    if frames.is_empty() {
        return;
    }
    store.update(id, |e| {
        for f in frames {
            if e.frames.len() >= crate::exchange::MAX_FRAMES {
                break;
            }
            let len = f.payload.len();
            let data = f.payload.into_iter().take(crate::exchange::FRAME_KEPT).collect();
            e.frames.push(crate::exchange::WsFrame { up, opcode: f.opcode, data, len });
        }
        e.bytes_up = e.frames.iter().filter(|f| f.up).map(|f| f.len as u64).sum();
        e.bytes_down = e.frames.iter().filter(|f| !f.up).map(|f| f.len as u64).sum();
    });
}

/// After a 101: bytes both ways, with what was already read passed on first, and the frames noted
fn pipe_upgraded(client: BufReader<TcpStream>, upstream: BufReader<Upstream>, store: &Store, id: u64) {
    let (early_up, early_down) = (client.buffer().to_vec(), upstream.buffer().to_vec());
    let (Upstream::Plain(upstream), mut client) = (upstream.into_inner(), client.into_inner()) else { return };
    let mut server = match upstream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    if client.write_all(&early_down).is_err() || server.write_all(&early_up).is_err() {
        return;
    }
    let (mut up_tap, mut down_tap) = (crate::ws::Tap::default(), crate::ws::Tap::default());
    record_frames(store, id, true, up_tap.feed(&early_up));
    record_frames(store, id, false, down_tap.feed(&early_down));
    let _ = client.set_read_timeout(None);
    let _ = upstream.set_read_timeout(None);
    let (Ok(mut from_client), Ok(mut to_client)) = (client.try_clone(), client.try_clone()) else { return };
    let (Ok(mut up_read), Ok(mut up_write)) = (upstream.try_clone(), upstream.try_clone()) else { return };
    let uploader = {
        let store = store.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            while let Ok(n) = from_client.read(&mut buf) {
                if n == 0 || up_write.write_all(&buf[..n]).is_err() {
                    break;
                }
                record_frames(&store, id, true, up_tap.feed(&buf[..n]));
            }
            let _ = up_write.shutdown(Shutdown::Write);
        })
    };
    let mut buf = [0u8; 16 * 1024];
    while let Ok(n) = up_read.read(&mut buf) {
        if n == 0 || to_client.write_all(&buf[..n]).is_err() {
            break;
        }
        record_frames(store, id, false, down_tap.feed(&buf[..n]));
    }
    let _ = to_client.shutdown(Shutdown::Write);
    let _ = uploader.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Action, Rule};
    use crate::tls::Ca;
    use std::io::Cursor;

    #[test]
    fn decodes_chunks() {
        let mut data = Cursor::new(b"4\r\nWiki\r\n5;x=1\r\npedia\r\n0\r\nTrailer: a\r\n\r\n".to_vec());
        let headers = vec![("Transfer-Encoding".to_string(), "chunked".to_string())];
        assert_eq!(read_body(&mut data, &headers, false).unwrap(), b"Wikipedia");
    }

    #[test]
    fn finds_the_destination() {
        let none = Headers::new();
        assert_eq!(destination("http://a.com:8080/x?y=1", &none), Some(("http".into(), "a.com".into(), 8080, "/x?y=1".into())));
        assert_eq!(destination("http://a.com", &none), Some(("http".into(), "a.com".into(), 80, "/".into())));
        assert_eq!(destination("http://a.com?q=1", &none), Some(("http".into(), "a.com".into(), 80, "/?q=1".into())));
        let host = vec![("Host".to_string(), "b.com:81".to_string())];
        assert_eq!(destination("/p", &host), Some(("http".into(), "b.com".into(), 81, "/p".into())));
        assert_eq!(split_host_port("[::1]:9", 80), Some(("::1".into(), 9)));
        assert_eq!(destination("/p", &none), None);
    }

    /// A server that answers one request, and the proxy in front of it
    fn origin(answer: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let Ok(Some((_, headers))) = read_head(&mut reader) else { continue };
                let _ = read_body(&mut reader, &headers, false);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        port
    }

    #[test]
    fn passes_a_request_and_records_it() {
        let port = origin("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4\r\n\":1}\r\n0\r\n\r\n");
        let store = Store::default();
        let proxy = Proxy::start("127.0.0.1:0", store.clone()).unwrap();
        let mut client = TcpStream::connect(proxy.addr()).unwrap();
        write!(client, "POST http://127.0.0.1:{port}/items?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi").unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert!(answer.contains("Content-Length: 7"), "{answer}");
        assert!(answer.ends_with("{\"a\":1}"), "{answer}");

        let seen = store.get(1).unwrap();
        assert_eq!((seen.method.as_str(), seen.path.as_str(), seen.status), ("POST", "/items?x=1", Some(200)));
        assert_eq!(seen.request_body, b"hi");
        assert_eq!(seen.response_body, b"{\"a\":1}");
        assert_eq!(seen.kind(), Some("json"));
        assert!(!seen.open);
    }

    #[test]
    fn tunnels_connect_and_counts() {
        let port = origin("pong");
        let store = Store::default();
        let proxy = Proxy::start("127.0.0.1:0", store.clone()).unwrap();
        let mut client = TcpStream::connect(proxy.addr()).unwrap();
        write!(client, "CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let (line, _) = read_head(&mut reader).unwrap().unwrap();
        assert!(line.contains("200"), "{line}");
        write!(client, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "pong");
        // the proxy writes the totals when both sides have ended
        for _ in 0..50 {
            if store.get(1).is_some_and(|e| !e.open) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let seen = store.get(1).unwrap();
        assert!(seen.tunnel && !seen.open);
        assert_eq!((seen.bytes_up, seen.bytes_down), (27, 4));
    }

    #[test]
    fn unreachable_servers_give_502_and_an_error() {
        let store = Store::default();
        let proxy = Proxy::start("127.0.0.1:0", store.clone()).unwrap();
        // a port with nothing listening
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut client = TcpStream::connect(proxy.addr()).unwrap();
        write!(client, "GET http://127.0.0.1:{free}/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
        assert!(store.get(1).unwrap().error.is_some());
    }

    /// An HTTPS server for "localhost" with a certificate from `ca`, answering one request
    fn secure_origin(ca: &Ca, answer: &'static str) -> u16 {
        let config = ca.server_config("localhost").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for tcp in listener.incoming() {
                let Ok(tcp) = tcp else { break };
                let mut stream = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), tcp);
                let mut reader = BufReader::new(&mut stream);
                let Ok(Some((_, headers))) = read_head(&mut reader) else { continue };
                let _ = read_body(&mut reader, &headers, false);
                // closed without close_notify, as many servers do
                let _ = stream.write_all(answer.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    fn trusting(root: rustls::pki_types::CertificateDer<'static>) -> Arc<rustls::ClientConfig> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(root).unwrap();
        Arc::new(
            rustls::ClientConfig::builder_with_provider(crate::tls::provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    #[test]
    fn opens_https_for_the_hosts_the_rules_allow() {
        let (origin_ca, _) = Ca::create().unwrap();
        let port = secure_origin(&origin_ca, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nsecure");
        let (proxy_ca, _) = Ca::create().unwrap();
        let proxy_root = proxy_ca.der().clone();
        let tls = Tls::with_ca(proxy_ca, Policy { enabled: true, ..Default::default() }, vec![origin_ca.der().clone()]);
        let store = Store::default();
        let proxy = Proxy::start_with("127.0.0.1:0", store.clone(), tls).unwrap();

        let mut tcp = TcpStream::connect(proxy.addr()).unwrap();
        write!(tcp, "CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").unwrap();
        let mut head = BufReader::new(tcp.try_clone().unwrap());
        let (line, _) = read_head(&mut head).unwrap().unwrap();
        assert!(line.contains("200"), "{line}");

        // the program trusts the proxy's authority, and nothing else
        let conn = ClientConnection::new(trusting(proxy_root), ServerName::try_from("localhost").unwrap()).unwrap();
        let mut secure = StreamOwned::new(conn, tcp);
        write!(secure, "GET /hello?a=1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut answer = String::new();
        let _ = secure.read_to_string(&mut answer);
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert!(answer.ends_with("secure"), "{answer}");

        let seen = store.get(1).unwrap();
        assert_eq!((seen.scheme.as_str(), seen.host.as_str(), seen.path.as_str()), ("https", "localhost", "/hello?a=1"));
        assert_eq!((seen.status, seen.response_body.as_slice()), (Some(200), &b"secure"[..]));
        assert!(!seen.tunnel && seen.error.is_none());
    }

    #[test]
    fn a_websocket_inside_opened_https_is_passed_on_both_ways() {
        let (origin_ca, _) = Ca::create().unwrap();
        // an origin that agrees to upgrade, then echoes what it is sent in capitals
        let config = origin_ca.server_config("localhost").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for tcp in listener.incoming() {
                let Ok(tcp) = tcp else { break };
                let mut stream = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), tcp);
                let mut reader = BufReader::new(&mut stream);
                let Ok(Some(_)) = read_head(&mut reader) else { continue };
                drop(reader);
                let _ = stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n");
                let _ = stream.flush();
                let mut buf = [0u8; 64];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let _ = stream.write_all(&buf[..n].to_ascii_uppercase());
                    let _ = stream.flush();
                }
            }
        });
        let (proxy_ca, _) = Ca::create().unwrap();
        let proxy_root = proxy_ca.der().clone();
        let tls = Tls::with_ca(proxy_ca, Policy { enabled: true, ..Default::default() }, vec![origin_ca.der().clone()]);
        let store = Store::default();
        let proxy = Proxy::start_with("127.0.0.1:0", store.clone(), tls).unwrap();
        let mut tcp = TcpStream::connect(proxy.addr()).unwrap();
        write!(tcp, "CONNECT localhost:{port} HTTP/1.1\r\n\r\n").unwrap();
        let mut head = BufReader::new(tcp.try_clone().unwrap());
        read_head(&mut head).unwrap();
        let conn = ClientConnection::new(trusting(proxy_root), ServerName::try_from("localhost").unwrap()).unwrap();
        let mut secure = StreamOwned::new(conn, tcp);
        secure.sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(secure, "GET /socket HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").unwrap();
        let mut reader = BufReader::new(secure);
        let (line, _) = read_head(&mut reader).unwrap().unwrap();
        assert!(line.contains("101"), "{line}");
        // what is sent after the 101 comes back changed, and more than once
        for word in ["hello", "again"] {
            reader.get_mut().write_all(word.as_bytes()).unwrap();
            let mut got = vec![0u8; word.len()];
            reader.read_exact(&mut got).unwrap();
            assert_eq!(got, word.to_ascii_uppercase().as_bytes());
        }
        let seen = store.get(1).unwrap();
        assert_eq!((seen.scheme.as_str(), seen.status, seen.path.as_str()), ("https", Some(101), "/socket"));
        assert!(seen.error.is_none(), "{:?}", seen.error);
        // the messages are noted: here they are not frames, so the reading stops at once
        assert!(seen.frames.is_empty());
    }

    #[test]
    fn the_frames_of_a_websocket_are_noted_both_ways() {
        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = origin.local_addr().unwrap().port();
        thread::spawn(move || {
            let (mut s, _) = origin.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            read_head(&mut r).unwrap();
            s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").unwrap();
            // the server says hello, in two writes cut in the middle of a frame
            let frame = crate::ws::encode_frame(1, b"hello from server", None);
            s.write_all(&frame[..5]).unwrap();
            thread::sleep(Duration::from_millis(50));
            s.write_all(&frame[5..]).unwrap();
            let mut sink = Vec::new();
            let _ = r.read_to_end(&mut sink);
        });
        let store = Store::default();
        let proxy = Proxy::start_with("127.0.0.1:0", store.clone(), Tls::new(None, Policy::default())).unwrap();
        let mut c = TcpStream::connect(proxy.addr()).unwrap();
        write!(c, "GET http://127.0.0.1:{port}/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").unwrap();
        let mut r = BufReader::new(c.try_clone().unwrap());
        assert!(read_head(&mut r).unwrap().unwrap().0.contains("101"));
        c.write_all(&crate::ws::encode_frame(1, b"hi from client", Some([1, 2, 3, 4]))).unwrap();
        let mut got = vec![0u8; 2 + "hello from server".len()];
        r.read_exact(&mut got).unwrap();
        for _ in 0..100 {
            if store.get(1).is_some_and(|e| e.frames.len() == 2) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let frames = store.get(1).unwrap().frames;
        assert_eq!(frames.len(), 2, "{frames:?}");
        let up = frames.iter().find(|f| f.up).unwrap();
        let down = frames.iter().find(|f| !f.up).unwrap();
        assert_eq!((up.opcode, up.data.as_slice()), (1, &b"hi from client"[..]));
        assert_eq!((down.opcode, down.data.as_slice(), down.len), (1, &b"hello from server"[..], 17));
        drop(c);
    }

    #[test]
    fn a_program_that_does_not_trust_the_authority_is_told_so() {
        let (origin_ca, _) = Ca::create().unwrap();
        let port = secure_origin(&origin_ca, "HTTP/1.1 200 OK\r\n\r\n");
        let (proxy_ca, _) = Ca::create().unwrap();
        let tls = Tls::with_ca(proxy_ca, Policy { enabled: true, ..Default::default() }, vec![origin_ca.der().clone()]);
        let tls_after = tls.clone();
        let store = Store::default();
        let proxy = Proxy::start_with("127.0.0.1:0", store.clone(), tls).unwrap();
        let mut tcp = TcpStream::connect(proxy.addr()).unwrap();
        write!(tcp, "CONNECT localhost:{port} HTTP/1.1\r\n\r\n").unwrap();
        let mut head = BufReader::new(tcp.try_clone().unwrap());
        read_head(&mut head).unwrap();
        // a client that trusts an unrelated authority
        let (other, _) = Ca::create().unwrap();
        let mut conn = ClientConnection::new(trusting(other.der().clone()), ServerName::try_from("localhost").unwrap()).unwrap();
        assert!(conn.complete_io(&mut tcp).is_err());
        drop(tcp);
        for _ in 0..50 {
            if store.len() > 0 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let seen = store.get(1).unwrap();
        let note = seen.note.clone().unwrap();
        assert!(note.contains("did not accept the Aetherpost certificate") && seen.tunnel && seen.error.is_none(), "{note}");
        // the host now goes through unopened, until the policy is changed
        assert!(!tls_after.applies("localhost"));
        tls_after.set_policy(Policy { enabled: true, ..Default::default() });
        assert!(tls_after.applies("localhost"));
    }

    fn rule(host: &str, action: Action) -> Rule {
        Rule { host: host.into(), action, ..Default::default() }
    }

    /// Sends one plain request through a proxy with these rules and returns the answer and the proxy
    fn through(rules: Vec<Rule>, url: &str, extra: &str) -> (String, Store, Arc<Engine>, Proxy) {
        let store = Store::default();
        let engine = Arc::new(Engine::new(rules));
        let proxy = Proxy::start_full("127.0.0.1:0", store.clone(), Tls::new(None, Policy::default()), engine.clone()).unwrap();
        let mut client = TcpStream::connect(proxy.addr()).unwrap();
        write!(client, "GET {url} HTTP/1.1\r\nHost: x\r\n{extra}Connection: close\r\n\r\n").unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        (answer, store, engine, proxy)
    }

    #[test]
    fn a_block_rule_answers_without_sending() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let rules = vec![Rule { name: "No ads".into(), ..rule("127.0.0.1", Action::Block { status: 403 }) }];
        let (answer, store, ..) = through(rules, &format!("http://127.0.0.1:{free}/ad"), "");
        assert!(answer.starts_with("HTTP/1.1 403 Forbidden"), "{answer}");
        assert!(answer.contains("No ads"), "{answer}");
        let seen = store.get(1).unwrap();
        assert_eq!(seen.status, Some(403));
        assert_eq!(seen.note.as_deref(), Some("Rules: No ads"));
    }

    #[test]
    fn map_local_serves_a_file() {
        let dir = std::env::temp_dir().join(format!("aetherpost-map-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.json"), "{\"from\":\"disk\"}").unwrap();
        let rules = vec![rule("*", Action::MapLocal { file: dir.display().to_string() })];
        let (answer, ..) = through(rules, "http://anything.test/a.json", "");
        assert!(answer.contains("application/json") && answer.ends_with("{\"from\":\"disk\"}"), "{answer}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn map_remote_and_host_address_change_where_it_goes() {
        let port = origin("HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nmapped");
        // the name does not exist; the rule says where it is
        let rules = vec![rule("nowhere.invalid", Action::Resolve { address: format!("127.0.0.1:{port}") })];
        let (answer, store, ..) = through(rules, "http://nowhere.invalid/p", "");
        assert!(answer.ends_with("mapped"), "{answer}");
        assert_eq!(store.get(1).unwrap().host, "nowhere.invalid");

        let port = origin("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let rules = vec![rule("old.invalid", Action::MapRemote { to: format!("http://127.0.0.1:{port}/v2") })];
        let (answer, store, ..) = through(rules, "http://old.invalid/users", "");
        assert!(answer.ends_with("ok"), "{answer}");
        let seen = store.get(1).unwrap();
        assert_eq!((seen.host.as_str(), seen.path.as_str()), ("127.0.0.1", "/v2/users"));
    }

    #[test]
    fn rewrite_rules_change_both_directions() {
        let port = origin("HTTP/1.1 200 OK\r\nServer: theirs\r\nContent-Length: 8\r\n\r\nold text");
        let rules = vec![
            rule("127.0.0.1", Action::SetHeader { on: Side::Request, name: "X-Added".into(), value: "yes".into() }),
            rule("127.0.0.1", Action::SetHeader { on: Side::Response, name: "Server".into(), value: "ours".into() }),
            rule("127.0.0.1", Action::ReplaceBody { on: Side::Response, find: "old".into(), replace: "new".into() }),
            rule("127.0.0.1", Action::SetStatus { status: 202 }),
        ];
        let (answer, store, ..) = through(rules, &format!("http://127.0.0.1:{port}/"), "");
        assert!(answer.starts_with("HTTP/1.1 202 Accepted"), "{answer}");
        assert!(answer.contains("Server: ours") && answer.ends_with("new text"), "{answer}");
        let seen = store.get(1).unwrap();
        assert!(seen.request_headers.iter().any(|(n, v)| n == "X-Added" && v == "yes"));
        assert_eq!(seen.response_body, b"new text");
    }

    #[test]
    fn a_breakpoint_holds_the_request_until_it_is_edited() {
        let port = origin("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let store = Store::default();
        let rules = vec![Rule { name: "stop".into(), ..rule("127.0.0.1", Action::Breakpoint { request: true, response: false }) }];
        let engine = Arc::new(Engine::new(rules));
        let proxy = Proxy::start_full("127.0.0.1:0", store.clone(), Tls::new(None, Policy::default()), engine.clone()).unwrap();
        let mut client = TcpStream::connect(proxy.addr()).unwrap();
        write!(client, "GET http://127.0.0.1:{port}/before HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let mut held = Vec::new();
        for _ in 0..100 {
            held = engine.paused();
            if !held.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].path, "/before");
        assert!(store.get(1).unwrap().open, "it is waiting");
        let mut edited = held[0].clone();
        edited.path = "/after".into();
        engine.decide(edited.id, Side::Request, Decision::Continue(edited));
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.ends_with("ok"), "{answer}");
        assert_eq!(store.get(1).unwrap().path, "/after");
    }

    #[test]
    fn aborting_at_a_breakpoint_gives_an_error() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let rules = vec![rule("127.0.0.1", Action::Breakpoint { request: true, response: false })];
        let store = Store::default();
        let engine = Arc::new(Engine::new(rules));
        let proxy = Proxy::start_full("127.0.0.1:0", store.clone(), Tls::new(None, Policy::default()), engine.clone()).unwrap();
        let mut client = TcpStream::connect(proxy.addr()).unwrap();
        write!(client, "GET http://127.0.0.1:{free}/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        for _ in 0..100 {
            if !engine.paused().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        engine.decide(1, Side::Request, Decision::Abort);
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
        assert!(store.get(1).unwrap().error.unwrap().contains("breakpoint"));
    }

    #[test]
    fn throttling_slows_the_answer() {
        let port = origin("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let rules = vec![rule("127.0.0.1", Action::Throttle { kbps: 1000, latency_ms: 150 })];
        let began = Instant::now();
        let (answer, ..) = through(rules, &format!("http://127.0.0.1:{port}/"), "");
        assert!(answer.ends_with("ok"));
        assert!(began.elapsed() >= Duration::from_millis(150), "{:?}", began.elapsed());
    }

    /// Runs real headless Chrome (when it is installed) through a proxy with a freshly made authority
    fn chrome_loads(url: &str, proxy: &str, spki: Option<&str>) -> Option<String> {
        let chrome = crate::browser::installed().into_iter().find(|b| b.family == crate::browser::Family::Chromium)?;
        let profile = std::env::temp_dir().join(format!("aetherpost-chrome-{}-{}", std::process::id(), spki.is_some()));
        let mut args = crate::browser::chromium_args(&profile, proxy, spki);
        args.extend(["--headless=new".into(), "--disable-gpu".into(), "--dump-dom".into(), url.to_string()]);
        let out = std::process::Command::new("timeout").arg("60").arg(&chrome.exe).args(&args).output().ok()?;
        let _ = std::fs::remove_dir_all(&profile);
        Some(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    #[test]
    fn real_chrome_reads_https_with_no_setup_beyond_the_launch_flag() {
        let (origin_ca, _) = Ca::create().unwrap();
        let port = secure_origin(&origin_ca, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nX-Origin: yes\r\nConnection: close\r\n\r\n<html><title>Hello from origin</title><body>secure body</body></html>");
        let dir = std::env::temp_dir().join(format!("aetherpost-e2e-ca-{}", std::process::id()));
        // the authority is made by the first need for it, as in the app; the server's certificate is not one anyone trusts
        let tls = Tls::new(Some(dir.clone()), crate::tls::Policy { enabled: true, ..Default::default() });
        let hash = tls.ca().unwrap().spki_hash();
        let store = Store::default();
        let proxy = Proxy::start_with("127.0.0.1:0", store.clone(), tls).unwrap();
        let url = format!("https://localhost:{port}/hello?a=1");

        let Some(page) = chrome_loads(&url, &proxy.addr().to_string(), Some(&hash)) else {
            eprintln!("no Chromium browser here: skipped");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        assert!(page.contains("Hello from origin"), "Chrome did not get the page: {page}");
        let seen = store.with(|items| items.iter().find(|e| e.path == "/hello?a=1").cloned()).expect("the request was not recorded");
        assert!(!seen.tunnel, "the request was only tunnelled");
        assert_eq!((seen.scheme.as_str(), seen.host.as_str(), seen.status), ("https", "localhost", Some(200)));
        assert!(seen.request_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")), "{:?}", seen.request_headers);
        assert!(seen.response_headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("x-origin") && v == "yes"), "{:?}", seen.response_headers);
        assert!(String::from_utf8_lossy(&seen.response_body).contains("secure body"));
        let bad: Vec<_> = store.with(|items| items.iter().filter(|e| e.error.is_some()).map(|e| format!("{} {}{} {:?}", e.method, e.host, e.path, e.error)).collect());
        assert!(bad.is_empty(), "{bad:#?}");

        // a browser that was not told to trust it is refused, and the row says so
        let page = chrome_loads(&url, &proxy.addr().to_string(), None).unwrap();
        assert!(page.contains("ERR_CERT_AUTHORITY_INVALID") || !page.contains("Hello from origin"), "{page}");
        assert!(store.with(|items| items.iter().any(|e| e.note.as_deref().is_some_and(|t| t.contains("did not accept the Aetherpost certificate")))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pausing_keeps_the_traffic_flowing_without_listing_it() {
        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = origin.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in origin.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let _ = read_head(&mut reader);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });
        let store = Store::default();
        let proxy = Proxy::start("127.0.0.1:0", store.clone()).unwrap();
        let get = || {
            let mut client = TcpStream::connect(proxy.addr()).unwrap();
            write!(client, "GET http://127.0.0.1:{port}/x HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").unwrap();
            let mut answer = String::new();
            client.read_to_string(&mut answer).unwrap();
            answer
        };
        assert!(get().ends_with("ok"));
        assert_eq!(store.len(), 1);
        store.set_paused(true);
        assert!(get().ends_with("ok"), "the traffic must go on while paused");
        thread::sleep(Duration::from_millis(100));
        assert_eq!(store.len(), 1, "nothing is listed while paused");
        store.set_paused(false);
        assert!(get().ends_with("ok"));
        assert_eq!(store.len(), 2);
    }
}


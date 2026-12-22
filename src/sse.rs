//! Server-sent events: a response that never ends, read as it comes. Each event is given to the
//! caller as soon as its blank line arrives.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::Duration;

use crate::exchange::{Headers, header};
use crate::proxy::{self, read_head};
use crate::tls::Tls;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    /// "message" if the stream did not name one
    pub name: String,
    pub data: String,
    pub id: Option<String>,
    /// How many milliseconds the server asks to wait before a reconnect
    pub retry: Option<u64>,
}

/// Builds events from lines, as the standard describes
#[derive(Default)]
pub struct Parser {
    name: String,
    data: Vec<String>,
    id: Option<String>,
    retry: Option<u64>,
}

impl Parser {
    /// One line, without its line ending. A blank line ends an event and returns it.
    pub fn line(&mut self, line: &str) -> Option<Event> {
        if line.is_empty() {
            if self.data.is_empty() && self.name.is_empty() && self.retry.is_none() {
                *self = Parser { id: self.id.take(), ..Default::default() };
                return None;
            }
            let event = Event { name: if self.name.is_empty() { "message".into() } else { std::mem::take(&mut self.name) }, data: self.data.join("\n"), id: self.id.clone(), retry: self.retry.take() };
            self.data.clear();
            return Some(event);
        }
        // a comment, often a keep-alive
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
        match field {
            "event" => self.name = value.to_string(),
            "data" => self.data.push(value.to_string()),
            "id" => self.id = Some(value.to_string()),
            "retry" => self.retry = value.parse().ok(),
            _ => {}
        }
        None
    }
}

/// Reads a chunked body piece by piece, so that a line is available when it arrives
struct Chunked<R: BufRead> {
    inner: R,
    left: usize,
    done: bool,
    /// The size line as far as it has come, kept if a read times out half way
    size: String,
    /// The line ending after a chunk, not yet read
    owes_end: bool,
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.owes_end {
            let mut end = String::new();
            self.inner.read_line(&mut end)?;
            self.owes_end = false;
        }
        if self.left == 0 {
            if self.inner.read_line(&mut self.size)? == 0 {
                return Ok(0);
            }
            if !self.size.ends_with('\n') {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "a chunk size that is not all there yet"));
            }
            let hex = self.size.trim().split(';').next().unwrap_or("").to_string();
            self.size.clear();
            self.left = usize::from_str_radix(&hex, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a chunk size that is not hexadecimal"))?;
            if self.left == 0 {
                self.done = true;
                return Ok(0);
            }
        }
        let want = self.left.min(out.len());
        let n = self.inner.read(&mut out[..want])?;
        self.left -= n;
        self.owes_end = self.left == 0;
        Ok(n)
    }
}

/// Opens the stream and calls `on_event` for each event until it returns false, the server ends
/// the stream, or `idle` passes with nothing arriving (`None`: wait for ever). Returns the
/// status line's code and why it ended.
pub fn listen(url: &str, headers: &Headers, tls: &Tls, idle: Option<Duration>, on_event: impl FnMut(Event) -> bool) -> io::Result<u16> {
    listen_while(url, headers, tls, idle, on_event, || false)
}

/// Like `listen`, but when nothing has arrived for `tick`, `still` is asked whether to go on
/// waiting. That is how a caller can stop a quiet stream.
pub fn listen_while(url: &str, headers: &Headers, tls: &Tls, tick: Option<Duration>, mut on_event: impl FnMut(Event) -> bool, mut still: impl FnMut() -> bool) -> io::Result<u16> {
    let idle = tick;
    let (scheme, host, port, path) = proxy::fetch_parts(url, headers).ok_or_else(|| io::Error::other("that is not a URL with a host"))?;
    let secure = scheme == "https";
    let mut stream = proxy::open_upstream(&host, port, secure, tls, None)?;
    let default_port = if secure { 443 } else { 80 };
    let mut head = format!("GET {path} HTTP/1.1\r\nHost: {host}{}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nAccept-Encoding: identity\r\nConnection: close\r\n", if port == default_port { String::new() } else { format!(":{port}") });
    for (n, v) in headers {
        if !matches!(n.to_ascii_lowercase().as_str(), "host" | "connection" | "accept-encoding" | "content-length") {
            head.push_str(&format!("{n}: {v}\r\n"));
        }
    }
    if header(headers, "user-agent").is_none() {
        head.push_str("User-Agent: Aetherpost/0.1\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.set_read_timeout(idle)?;
    let mut reader = BufReader::new(stream);
    let (status_line, answer) = read_head(&mut reader)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection"))?;
    let status: u16 = status_line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    if status != 200 {
        return Err(io::Error::other(format!("the server answered {status_line}")));
    }
    let kind = header(&answer, "content-type").unwrap_or("");
    if !kind.starts_with("text/event-stream") {
        return Err(io::Error::other(format!("this is not an event stream: its Content-Type is {}", if kind.is_empty() { "missing" } else { kind })));
    }
    let chunked = header(&answer, "transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
    let body: Box<dyn Read> = if chunked { Box::new(Chunked { inner: reader, left: 0, done: false, size: String::new(), owes_end: false }) } else { Box::new(reader) };
    let mut lines = BufReader::new(body);
    let mut parser = Parser::default();
    // a line that has come in part stays here over a quiet moment
    let mut line = String::new();
    loop {
        match lines.read_line(&mut line) {
            Ok(0) => return Ok(status),
            Ok(_) if !line.ends_with('\n') => {}
            Ok(_) => {
                let event = parser.line(line.trim_end_matches(['\n', '\r']));
                line.clear();
                if let Some(event) = event {
                    if !on_event(event) {
                        return Ok(status);
                    }
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                if !still() {
                    return Ok(status);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;

    fn feed(text: &str) -> Vec<Event> {
        let mut p = Parser::default();
        text.split('\n').filter_map(|l| p.line(l)).collect()
    }

    #[test]
    fn events_are_built_the_way_the_standard_says() {
        let events = feed(": keep-alive\nid: 7\nevent: price\ndata: {\"a\":1}\ndata: second line\n\ndata:no space\nretry: 3000\n\n\n\nevent: only-a-name\n\n");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0], Event { name: "price".into(), data: "{\"a\":1}\nsecond line".into(), id: Some("7".into()), retry: None });
        // the id stays for the next event, and "message" is the name when none is given
        assert_eq!((events[1].name.as_str(), events[1].data.as_str(), events[1].id.as_deref(), events[1].retry), ("message", "no space", Some("7"), Some(3000)));
        assert_eq!(events[2].name, "only-a-name");
    }

    pub(crate) fn server(chunked: bool, kind: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut chunk = [0u8; 4096];
            let _ = s.read(&mut chunk);
            let body = ["data: one\n\n", "event: tick\ndata: two\n\n", ": ping\n\n", "data: three\n\n"];
            if chunked {
                write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
                for piece in body {
                    write!(s, "{:x}\r\n{piece}\r\n", piece.len()).unwrap();
                    s.flush().unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                }
                // the stream stays open: the client has to stop on its own
                std::thread::sleep(Duration::from_millis(500));
            } else {
                write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nConnection: close\r\n\r\n{}", body.concat()).unwrap();
            }
        });
        format!("http://{addr}/events")
    }

    #[test]
    fn events_arrive_from_a_chunked_stream_and_listening_can_stop() {
        let url = server(true, "text/event-stream");
        let mut got = Vec::new();
        let status = listen(&url, &Headers::new(), &Tls::new(None, Default::default()), Some(Duration::from_secs(5)), |e| {
            got.push((e.name, e.data));
            got.len() < 2
        })
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(got, vec![("message".to_string(), "one".to_string()), ("tick".to_string(), "two".to_string())]);
    }

    #[test]
    fn a_plain_stream_ends_when_the_server_closes() {
        let url = server(false, "text/event-stream; charset=utf-8");
        let mut got = Vec::new();
        listen(&url, &Headers::new(), &Tls::new(None, Default::default()), None, |e| {
            got.push(e.data);
            true
        })
        .unwrap();
        assert_eq!(got, ["one", "two", "three"]);
    }

    #[test]
    fn a_quiet_stream_can_be_stopped_and_a_slow_line_is_not_lost() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut chunk = [0u8; 4096];
            let _ = s.read(&mut chunk);
            write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
            // an event in three pieces with pauses longer than the client's tick, in the middle of a line
            for piece in ["da", "ta: sl", "ow\n\n"] {
                write!(s, "{:x}\r\n{piece}\r\n", piece.len()).unwrap();
                s.flush().unwrap();
                std::thread::sleep(Duration::from_millis(120));
            }
            std::thread::sleep(Duration::from_secs(3));
        });
        let began = std::time::Instant::now();
        let mut got = Vec::new();
        let mut ticks = 0;
        listen_while(&format!("http://{addr}/"), &Headers::new(), &Tls::new(None, Default::default()), Some(Duration::from_millis(40)), |e| {
            got.push(e.data);
            true
        }, || {
            ticks += 1;
            // go on for a while, then give up on the quiet
            began.elapsed() < Duration::from_millis(900)
        })
        .unwrap();
        assert_eq!(got, ["slow"]);
        assert!(ticks > 3 && began.elapsed() < Duration::from_secs(2), "{ticks} {:?}", began.elapsed());
    }

    #[test]
    fn something_that_is_not_a_stream_is_said_so() {
        let url = server(false, "application/json");
        let err = listen(&url, &Headers::new(), &Tls::new(None, Default::default()), None, |_| true).unwrap_err();
        assert!(err.to_string().contains("not an event stream"), "{err}");
    }
}

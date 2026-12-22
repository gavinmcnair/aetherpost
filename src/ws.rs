//! A WebSocket client (RFC 6455): the handshake, then messages in both directions, over plain
//! TCP or TLS. Reading can time out without losing what was half read, so one thread can both
//! wait for messages and send.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::time::Duration;

use crate::exchange::{Headers, header};
use crate::proxy::{self, Upstream};
use crate::request::base64;
use crate::tls::Tls;

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_MESSAGE: usize = 64 << 20;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<u16>, String),
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// What the server must answer to a key
pub fn accept_key(key: &str) -> String {
    base64(&sha1(format!("{key}{GUID}").as_bytes()))
}

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    for chunk in out.chunks_mut(8) {
        // the hasher of the standard library is seeded from the system's randomness
        let r = RandomState::new().build_hasher().finish().to_le_bytes();
        chunk.copy_from_slice(&r[..chunk.len()]);
    }
    out
}

pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

/// A frame as bytes. A client's frames are masked, a server's are not.
pub fn encode_frame(opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = vec![0x80 | opcode];
    let flag = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(flag | n as u8),
        n if n <= 0xFFFF => {
            out.push(flag | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(flag | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(key) => {
            out.extend_from_slice(&key);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

/// The first whole frame in the bytes, and how many bytes it took; None if it is not all there
pub fn decode_frame(buf: &[u8]) -> io::Result<Option<(Frame, usize)>> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let (fin, opcode, masked) = (buf[0] & 0x80 != 0, buf[0] & 0x0F, buf[1] & 0x80 != 0);
    let (len, mut at) = match buf[1] & 0x7F {
        126 if buf.len() >= 4 => (u16::from_be_bytes([buf[2], buf[3]]) as usize, 4),
        127 if buf.len() >= 10 => (u64::from_be_bytes(buf[2..10].try_into().unwrap_or_default()) as usize, 10),
        126 | 127 => return Ok(None),
        n => (n as usize, 2),
    };
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a message of more than 64 MiB"));
    }
    let key = if masked {
        if buf.len() < at + 4 {
            return Ok(None);
        }
        at += 4;
        Some([buf[at - 4], buf[at - 3], buf[at - 2], buf[at - 1]])
    } else {
        None
    };
    if buf.len() < at + len {
        return Ok(None);
    }
    let payload = buf[at..at + len].iter().enumerate().map(|(i, b)| key.map_or(*b, |k| b ^ k[i % 4])).collect();
    Ok(Some((Frame { fin, opcode, payload }, at + len)))
}

/// Reads the frames out of bytes that pass by, in one direction, without changing them
#[derive(Default)]
pub struct Tap {
    buf: Vec<u8>,
    /// The frames of this direction are masked (the program's are)
    pub broken: bool,
}

impl Tap {
    /// The frames that the bytes complete. Once the bytes stop being frames (an extension, or
    /// not WebSocket at all) nothing more is read.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        if self.broken {
            return out;
        }
        self.buf.extend_from_slice(bytes);
        loop {
            match decode_frame(&self.buf) {
                Ok(Some((frame, used))) => {
                    self.buf.drain(..used);
                    out.push(frame);
                }
                Ok(None) => break,
                Err(_) => {
                    self.broken = true;
                    self.buf.clear();
                    break;
                }
            }
        }
        out
    }
}

pub struct Socket {
    stream: Upstream,
    buf: Vec<u8>,
    /// A message in pieces: the opcode of the first, and what has come
    partial: Option<(u8, Vec<u8>)>,
    /// What the server answered the handshake with
    pub answer: Headers,
}

/// Opens the connection. `url` is ws:// or wss:// (http:// and https:// do as well).
pub fn connect(url: &str, headers: &Headers, tls: &Tls) -> io::Result<Socket> {
    let http = url.replacen("wss://", "https://", 1).replacen("ws://", "http://", 1);
    let (scheme, host, port, path) = proxy::fetch_parts(&http, headers).ok_or_else(|| io::Error::other("that is not a ws:// or wss:// address with a host"))?;
    let secure = scheme == "https";
    let mut stream = proxy::open_upstream(&host, port, secure, tls, None)?;
    let key = base64(&random_bytes::<16>());
    let default_port = if secure { 443 } else { 80 };
    let mut head = format!("GET {path} HTTP/1.1\r\nHost: {host}{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n", if port == default_port { String::new() } else { format!(":{port}") });
    for (n, v) in headers {
        if !matches!(n.to_ascii_lowercase().as_str(), "host" | "upgrade" | "connection" | "sec-websocket-key" | "sec-websocket-version" | "content-length") {
            head.push_str(&format!("{n}: {v}\r\n"));
        }
    }
    if header(headers, "user-agent").is_none() {
        head.push_str("User-Agent: Aetherpost/0.1\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    // the answer is read a byte at a time, so that nothing after it is taken: the server may send
    // a message at once
    let mut raw = Vec::new();
    let mut one = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        if stream.read(&mut one)? == 0 || raw.len() > 16 << 10 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection during the handshake"));
        }
        raw.push(one[0]);
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let mut lines = text.lines();
    let status = lines.next().unwrap_or("");
    let answer: Headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_string(), v.trim().to_string())).collect();
    if status.split_whitespace().nth(1) != Some("101") {
        return Err(io::Error::other(format!("the server did not switch to WebSocket: {status}")));
    }
    if header(&answer, "sec-websocket-accept") != Some(accept_key(&key).as_str()) {
        return Err(io::Error::other("the server's Sec-WebSocket-Accept is not the right one"));
    }
    Ok(Socket { stream, buf: Vec::new(), partial: None, answer })
}

impl Socket {
    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        self.stream.write_all(&encode_frame(opcode, payload, Some(random_bytes::<4>())))?;
        self.stream.flush()
    }

    pub fn send(&mut self, message: &Message) -> io::Result<()> {
        match message {
            Message::Text(t) => self.write_frame(1, t.as_bytes()),
            Message::Binary(b) => self.write_frame(2, b),
            Message::Ping(b) => self.write_frame(9, b),
            Message::Pong(b) => self.write_frame(10, b),
            Message::Close(code, reason) => {
                let mut payload = code.unwrap_or(1000).to_be_bytes().to_vec();
                payload.extend_from_slice(reason.as_bytes());
                self.write_frame(8, &payload)
            }
        }
    }

    /// The next message, waiting up to `wait`. A ping is answered here, and also returned.
    pub fn poll(&mut self, wait: Duration) -> io::Result<Option<Message>> {
        self.stream.set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
        loop {
            if let Some((frame, used)) = decode_frame(&self.buf)? {
                self.buf.drain(..used);
                if let Some(message) = self.accept(frame)? {
                    return Ok(Some(message));
                }
                continue;
            }
            let mut chunk = [0u8; 16 << 10];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the connection was closed")),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }

    fn accept(&mut self, frame: Frame) -> io::Result<Option<Message>> {
        let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
        match frame.opcode {
            // pieces of a message
            0 => {
                let (opcode, mut data) = self.partial.take().ok_or_else(|| bad("a continuation with nothing before it"))?;
                data.extend(frame.payload);
                if data.len() > MAX_MESSAGE {
                    return Err(bad("a message of more than 64 MiB"));
                }
                if frame.fin {
                    Ok(Some(message(opcode, data)?))
                } else {
                    self.partial = Some((opcode, data));
                    Ok(None)
                }
            }
            1 | 2 if frame.fin => Ok(Some(message(frame.opcode, frame.payload)?)),
            1 | 2 => {
                self.partial = Some((frame.opcode, frame.payload));
                Ok(None)
            }
            8 => {
                let code = (frame.payload.len() >= 2).then(|| u16::from_be_bytes([frame.payload[0], frame.payload[1]]));
                let reason = String::from_utf8_lossy(frame.payload.get(2..).unwrap_or(&[])).into_owned();
                // the close is answered, as the protocol asks
                let _ = self.send(&Message::Close(code, String::new()));
                Ok(Some(Message::Close(code, reason)))
            }
            9 => {
                self.send(&Message::Pong(frame.payload.clone()))?;
                Ok(Some(Message::Ping(frame.payload)))
            }
            10 => Ok(Some(Message::Pong(frame.payload))),
            other => Err(bad(&format!("an unknown frame type {other}"))),
        }
    }
}

fn message(opcode: u8, data: Vec<u8>) -> io::Result<Message> {
    if opcode == 1 {
        String::from_utf8(data).map(Message::Text).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a text message that is not UTF-8"))
    } else {
        Ok(Message::Binary(data))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn the_accept_key_is_the_one_of_the_rfc() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!(sha1(b"abc").iter().map(|b| format!("{b:02x}")).collect::<String>(), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let long = vec![b'a'; 1000];
        assert_eq!(sha1(&long).iter().map(|b| format!("{b:02x}")).collect::<String>(), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }

    #[test]
    fn frames_match_the_examples_of_the_rfc() {
        // a masked "Hello" (RFC 6455, 5.7) and an unmasked one
        let masked = [0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58];
        assert_eq!(encode_frame(1, b"Hello", Some([0x37, 0xfa, 0x21, 0x3d])), masked);
        let (frame, used) = decode_frame(&masked).unwrap().unwrap();
        assert_eq!((frame.payload.as_slice(), used, frame.fin), (&b"Hello"[..], 11, true));
        assert_eq!(encode_frame(1, b"Hello", None), [0x81, 0x05, b'H', b'e', b'l', b'l', b'o']);
        // half a frame is not a frame yet
        assert!(decode_frame(&masked[..7]).unwrap().is_none());
        // 16- and 64-bit lengths
        for size in [125, 126, 70_000] {
            let data = vec![7u8; size];
            let bytes = encode_frame(2, &data, Some([1, 2, 3, 4]));
            let (f, n) = decode_frame(&bytes).unwrap().unwrap();
            assert_eq!((f.payload, n), (data, bytes.len()));
        }
    }

    /// A server that does the handshake and then echoes: text back as text, a ping answered
    /// by the client, a message sent in two pieces, and a close
    pub(crate) fn server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut one = [0u8; 1];
            while !raw.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut one).unwrap();
                raw.push(one[0]);
            }
            let text = String::from_utf8_lossy(&raw).to_string();
            let key = text.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap().to_string();
            write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(&key)).unwrap();
            // sent at once, behind the handshake
            s.write_all(&encode_frame(1, b"welcome", None)).unwrap();
            let mut buf = Vec::new();
            loop {
                let mut chunk = [0u8; 4096];
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                while let Some((f, used)) = decode_frame(&buf).unwrap() {
                    buf.drain(..used);
                    match f.opcode {
                        1 if f.payload == b"split" => {
                            // "ab" + "cd" in two frames, the first without the end flag
                            let mut first = encode_frame(1, b"ab", None);
                            first[0] &= 0x7F;
                            s.write_all(&first).unwrap();
                            s.write_all(&encode_frame(0, b"cd", None)).unwrap();
                        }
                        1 => s.write_all(&encode_frame(1, &[b"echo: ".as_slice(), &f.payload].concat(), None)).unwrap(),
                        9 => s.write_all(&encode_frame(9, b"hi", None)).unwrap(),
                        8 => {
                            s.write_all(&encode_frame(8, &[0x03, 0xE8, b'b', b'y', b'e'], None)).unwrap();
                            return;
                        }
                        _ => {}
                    }
                }
            }
        });
        format!("ws://{addr}/chat")
    }

    fn next(socket: &mut Socket) -> Message {
        for _ in 0..50 {
            if let Some(m) = socket.poll(Duration::from_millis(100)).unwrap() {
                return m;
            }
        }
        panic!("no message");
    }

    #[test]
    fn a_conversation_with_a_server() {
        let url = server();
        let tls = Tls::new(None, Default::default());
        let mut s = connect(&url, &vec![("X-Token".into(), "t".into())], &tls).unwrap();
        assert!(header(&s.answer, "upgrade").is_some());
        // a message that came with the handshake is not lost
        assert_eq!(next(&mut s), Message::Text("welcome".into()));
        s.send(&Message::Text("hello".into())).unwrap();
        assert_eq!(next(&mut s), Message::Text("echo: hello".into()));
        s.send(&Message::Text("split".into())).unwrap();
        assert_eq!(next(&mut s), Message::Text("abcd".into()));
        // nothing to read is a quiet timeout, not an error
        assert_eq!(s.poll(Duration::from_millis(20)).unwrap(), None);
        s.send(&Message::Ping(vec![])).unwrap();
        assert_eq!(next(&mut s), Message::Ping(b"hi".to_vec()));
        s.send(&Message::Close(None, String::new())).unwrap();
        assert_eq!(next(&mut s), Message::Close(Some(1000), "bye".into()));
    }

    #[test]
    fn a_server_that_does_not_switch_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut chunk = [0u8; 2048];
            let _ = s.read(&mut chunk);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        });
        let err = connect(&format!("ws://{addr}/"), &Headers::new(), &Tls::new(None, Default::default())).err().unwrap();
        assert!(err.to_string().contains("did not switch"), "{err}");
    }
}

//! The background part: owns the proxy and the list of exchanges, and answers commands on a Unix
//! socket (one JSON object a line, one JSON answer back). The menu bar item, `aetherpost ctl` and
//! anything else that wants to start, stop or look at the capture talks to it.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::Config;
use crate::exchange::Store;
use crate::proxy::Proxy;
use crate::rules::{Action, Engine};
use crate::tls::Tls;

/// Where the daemon listens: in the user's runtime folder, which only they can read
pub fn socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("aetherpost.sock"),
        None => std::env::temp_dir().join(format!("aetherpost-{}.sock", std::env::var("USER").unwrap_or_default())),
    }
}

pub struct Daemon {
    store: Store,
    tls: Arc<Tls>,
    engine: Arc<Engine>,
    config: Mutex<Config>,
    proxy: Mutex<Option<Proxy>>,
    /// False in tests, which must not write the user's settings
    persist: bool,
    quit: AtomicBool,
    /// Every rule, breakpoints too, as they are kept in the file
    all_rules: Mutex<Vec<crate::rules::Rule>>,
    /// The socket being served, so that a `quit` can wake the loop that accepts
    socket: Mutex<Option<PathBuf>>,
    /// Breakpoints cannot be answered with nobody at a window: these were left out
    pub skipped_breakpoints: usize,
}

impl Daemon {
    pub fn new(config: Config, persist: bool, rules: Vec<crate::rules::Rule>) -> Arc<Daemon> {
        Daemon::new_in(config, persist, rules, persist.then(crate::config::ca_dir))
    }

    /// With the folder for the certificate authority given
    pub fn new_in(config: Config, persist: bool, rules: Vec<crate::rules::Rule>, ca_dir: Option<PathBuf>) -> Arc<Daemon> {
        let before = rules.len();
        let all = rules.clone();
        let rules: Vec<_> = rules.into_iter().filter(|r| !matches!(r.action, Action::Breakpoint { .. })).collect();
        let tls = Tls::new(ca_dir, config.https.clone());
        Arc::new(Daemon {
            store: Store::default(),
            tls,
            engine: Arc::new(Engine::new(rules.clone())),
            all_rules: Mutex::new(all.clone()),
            config: Mutex::new(config),
            proxy: Mutex::new(None),
            persist,
            quit: AtomicBool::new(false),
            socket: Mutex::new(None),
            skipped_breakpoints: before - rules.len(),
        })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    fn running_at(&self) -> Option<String> {
        self.proxy.lock().ok()?.as_ref().map(|p| p.addr().to_string())
    }

    fn start(&self, listen: Option<&str>) -> Result<String, String> {
        let mut proxy = self.proxy.lock().map_err(|e| e.to_string())?;
        if let Some(p) = proxy.as_ref() {
            return Ok(p.addr().to_string());
        }
        let addr = listen.map(String::from).unwrap_or_else(|| self.config.lock().map(|c| c.listen.clone()).unwrap_or_default());
        if self.tls.policy().enabled {
            self.tls.ca().map_err(|e| format!("No certificate authority: {e}"))?;
        }
        let started = Proxy::start_full(&addr, self.store.clone(), self.tls.clone(), self.engine.clone()).map_err(|e| format!("Cannot listen on {addr}: {e}"))?;
        let at = started.addr().to_string();
        *proxy = Some(started);
        Ok(at)
    }

    fn stop(&self) {
        if let Ok(mut p) = self.proxy.lock() {
            *p = None;
        }
    }

    /// Answers one command
    pub fn handle(&self, request: &Value) -> Value {
        let cmd = request["cmd"].as_str().unwrap_or("");
        let ok = |extra: Value| {
            let mut v = json!({"ok": true});
            if let (Some(a), Some(b)) = (v.as_object_mut(), extra.as_object()) {
                a.extend(b.clone());
            }
            v
        };
        let err = |e: String| json!({"ok": false, "error": e});
        match cmd {
            "ping" => ok(json!({})),
            "status" => {
                let (count, errors, failed, hosts, last_open) = self.store.with(|items| {
                    let mut hosts: Vec<String> = Vec::new();
                    for e in items.iter().rev().filter(|e| !e.host.is_empty()) {
                        if !hosts.contains(&e.host) {
                            hosts.push(e.host.clone());
                        }
                        if hosts.len() == 5 {
                            break;
                        }
                    }
                    // "errors" are the ones that went wrong in the connection; "failed" also counts 4xx and 5xx
                    (items.len(), items.iter().filter(|e| e.error.is_some()).count(), items.iter().filter(|e| e.failed()).count(), hosts, items.iter().filter(|e| e.open).count())
                });
                ok(json!({
                    "running": self.running_at().is_some(),
                    "listen": self.running_at().unwrap_or_else(|| self.config.lock().map(|c| c.listen.clone()).unwrap_or_default()),
                    "count": count,
                    "errors": errors,
                    "failed": failed,
                    "open": last_open,
                    "https": self.tls.policy().enabled,
                    "paused": self.store.paused(),
                    "hosts": hosts,
                    "rules": self.engine.rules().iter().filter(|r| r.enabled).count(),
                    "skipped_breakpoints": self.skipped_breakpoints,
                }))
            }
            "start" => match self.start(request["listen"].as_str()) {
                Ok(at) => ok(json!({"listen": at})),
                Err(e) => err(e),
            },
            "regenerate" => match self.tls.regenerate() {
                Ok(path) => ok(json!({"path": path.display().to_string()})),
                Err(e) => err(format!("No new certificate: {e}")),
            },
            "pause" => {
                let on = request["on"].as_bool().unwrap_or_else(|| !self.store.paused());
                self.store.set_paused(on);
                ok(json!({"paused": on}))
            }
            "stop" => {
                self.stop();
                ok(json!({}))
            }
            "toggle" => {
                if self.running_at().is_some() {
                    self.stop();
                    ok(json!({}))
                } else {
                    match self.start(None) {
                        Ok(at) => ok(json!({"listen": at})),
                        Err(e) => err(e),
                    }
                }
            }
            "https" => {
                let on = request["on"].as_bool().unwrap_or_else(|| !self.tls.policy().enabled);
                if on {
                    if let Err(e) = self.tls.ca() {
                        return err(format!("No certificate authority: {e}"));
                    }
                }
                let mut policy = self.tls.policy();
                policy.enabled = on;
                self.tls.set_policy(policy.clone());
                if let Ok(mut c) = self.config.lock() {
                    c.https = policy;
                    c.https_chosen = true;
                    if self.persist {
                        let _ = c.save();
                    }
                }
                ok(json!({"https": on}))
            }
            // what a window needs to keep a copy of the list: everything that changed since it last asked
            "changes" => {
                let (version, epoch, reset, list) = self.store.changes_since(request["since"].as_u64().unwrap_or(0), request["epoch"].as_u64().unwrap_or(0));
                ok(json!({"version": version, "epoch": epoch, "reset": reset, "exchanges": list.iter().map(|e| e.to_json()).collect::<Vec<_>>()}))
            }
            "get_rules" => ok(json!({"rules": serde_json::to_value(&*self.all_rules.lock().unwrap()).unwrap_or(Value::Null)})),
            "set_rules" => match serde_json::from_value::<Vec<crate::rules::Rule>>(request["rules"].clone()) {
                Ok(rules) => {
                    if self.persist {
                        if let Err(e) = crate::rules::save(&rules) {
                            return err(format!("Rules could not be saved: {e}"));
                        }
                    }
                    // breakpoints wait for someone at a window, which the daemon has none of
                    let live: Vec<_> = rules.iter().filter(|r| !matches!(r.action, Action::Breakpoint { .. })).cloned().collect();
                    self.engine.set_rules(live);
                    *self.all_rules.lock().unwrap() = rules;
                    ok(json!({}))
                }
                Err(e) => err(format!("Those are not rules: {e}")),
            },
            "get_policy" => ok(json!({"policy": serde_json::to_value(self.tls.policy()).unwrap_or(Value::Null)})),
            "set_policy" => match serde_json::from_value::<crate::tls::Policy>(request["policy"].clone()) {
                Ok(policy) => {
                    if policy.enabled {
                        if let Err(e) = self.tls.ca() {
                            return err(format!("No certificate authority: {e}"));
                        }
                    }
                    self.tls.set_policy(policy.clone());
                    if let Ok(mut c) = self.config.lock() {
                        c.https = policy;
                        c.https_chosen = true;
                    c.https_chosen = true;
                        if self.persist {
                            let _ = c.save();
                        }
                    }
                    ok(json!({}))
                }
                Err(e) => err(format!("That is not a policy: {e}")),
            },
            "clear" => {
                self.store.clear();
                ok(json!({}))
            }
            "curl" => match self.store.with(|items| items.iter().rev().find(|e| !e.tunnel && !e.host.is_empty()).map(|e| e.curl())) {
                Some(curl) => ok(json!({"curl": curl})),
                None => err("Nothing has been captured yet".into()),
            },
            "quit" => {
                self.quit.store(true, Ordering::SeqCst);
                ok(json!({}))
            }
            other => err(format!("Unknown command {other:?}")),
        }
    }

    /// Listens on the socket until a `quit` comes. Fails if another daemon is already there.
    pub fn serve(self: &Arc<Self>, path: &Path) -> io::Result<()> {
        if path.exists() {
            if call(path, &json!({"cmd": "ping"})).is_ok() {
                return Err(io::Error::new(io::ErrorKind::AddrInUse, "Aetherpost is already running in the background"));
            }
            // left behind by a daemon that did not end well
            let _ = std::fs::remove_file(path);
        }
        let listener = UnixListener::bind(path)?;
        if let Ok(mut s) = self.socket.lock() {
            *s = Some(path.to_path_buf());
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let me = self.clone();
            std::thread::spawn(move || {
                let _ = me.talk(stream);
            });
            if self.quit.load(Ordering::SeqCst) {
                break;
            }
        }
        let _ = std::fs::remove_file(path);
        Ok(())
    }

    fn talk(&self, stream: UnixStream) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut out = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line)? > 0 {
            let answer = match serde_json::from_str::<Value>(line.trim()) {
                Ok(request) => self.handle(&request),
                Err(e) => json!({"ok": false, "error": format!("not JSON: {e}")}),
            };
            writeln!(out, "{answer}")?;
            line.clear();
            if self.quit.load(Ordering::SeqCst) {
                // the loop that accepts is woken by a connection, so that it can see the flag
                if let Some(path) = self.socket.lock().ok().and_then(|s| s.clone()) {
                    let _ = UnixStream::connect(path);
                }
                break;
            }
        }
        Ok(())
    }
}

/// Sends a command to the daemon and returns its answer
pub fn call(path: &Path, request: &Value) -> io::Result<Value> {
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut out = stream.try_clone()?;
    writeln!(out, "{request}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(line.trim()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

// ---------------------------------------------------------------- the menu bar

/// The first line is the title, `---`, then the menu. `status` is the daemon's answer to
/// `status`, or None if it is not running. `exe` is what the items run when clicked.
pub fn menubar(status: Option<&Value>, exe: &str, compact: bool) -> String {
    let run = |args: &[&str]| {
        let mut s = format!("shell={exe}");
        for (i, a) in args.iter().enumerate() {
            s.push_str(&format!(" param{}={a}", i + 1));
        }
        s.push_str(" refresh=true");
        s
    };
    let mut out = String::new();
    let Some(s) = status else {
        out.push_str(if compact { "○\n" } else { "○ Aetherpost\n" });
        out.push_str("---\nNot running in the background\n---\n");
        out.push_str(&format!("Start capturing | {}\n", run(&["ctl", "start"])));
        out.push_str(&format!("Open Aetherpost | shell={exe}\n"));
        return out;
    };
    let running = s["running"].as_bool().unwrap_or(false);
    let (count, errors, failed) = (s["count"].as_u64().unwrap_or(0), s["errors"].as_u64().unwrap_or(0), s["failed"].as_u64().unwrap_or(0));
    let dot = if !running { "○" } else if errors > 0 { "●!" } else { "●" };
    out.push_str(&match (compact, count) {
        (true, _) => format!("{dot}\n"),
        (false, 0) => format!("{dot} Aetherpost\n"),
        (false, n) => format!("{dot} {n}\n"),
    });
    out.push_str("---\n");
    if running {
        out.push_str(&format!("Capturing on {}\n", s["listen"].as_str().unwrap_or("")));
        out.push_str(&format!("{count} request{}", if count == 1 { "" } else { "s" }));
        if failed > 0 {
            out.push_str(&format!(", {failed} failed"));
        }
        out.push('\n');
    } else {
        out.push_str("Not capturing\n");
    }
    out.push_str("---\n");
    out.push_str(&format!("{} | {}\n", if running { "Stop capturing" } else { "Start capturing" }, run(&["ctl", "toggle"])));
    let https = s["https"].as_bool().unwrap_or(false);
    out.push_str(&format!("{} | {}\n", if https { "Stop opening HTTPS" } else { "Open HTTPS" }, run(&["ctl", "https", if https { "off" } else { "on" }])));
    if count > 0 {
        out.push_str(&format!("Copy last request as curl | {}\n", run(&["ctl", "copy-curl"])));
        out.push_str(&format!("Clear the list | {}\n", run(&["ctl", "clear"])));
    }
    if let Some(hosts) = s["hosts"].as_array().filter(|h| !h.is_empty()) {
        out.push_str("---\nRecent hosts\n");
        for h in hosts.iter().filter_map(Value::as_str) {
            out.push_str(&format!("  {h}\n"));
        }
    }
    if s["skipped_breakpoints"].as_u64().unwrap_or(0) > 0 {
        out.push_str("---\nBreakpoints are only for the window\n");
    }
    out.push_str(&format!("---\nOpen Aetherpost | shell={exe}\n"));
    out.push_str(&format!("Quit the background part | {}\n", run(&["ctl", "quit"])));
    out
}

/// Where the shell looks for menu bar items
pub fn plugins_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/aether/config/plugins")
}

const MARKER: &str = "# aetherpost-menubar";

pub fn plugin_file(dir: &Path) -> PathBuf {
    dir.join("aetherpost.5s.sh")
}

/// Puts the menu bar item where the shell looks for them. Refuses to replace a file of someone
/// else's.
pub fn install_plugin(dir: &Path, exe: &str) -> io::Result<PathBuf> {
    let path = plugin_file(dir);
    if let Ok(existing) = std::fs::read_to_string(&path) {
        if !existing.contains(MARKER) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is there already and was not made by Aetherpost", path.display())));
        }
    }
    std::fs::create_dir_all(dir)?;
    let quoted = format!("'{}'", exe.replace('\'', "'\\''"));
    std::fs::write(&path, format!("#!/bin/sh\n{MARKER} -- made by `aetherpost menubar install`, removed by `aetherpost menubar remove`\n# Shows the capture in the menu bar. The items run aetherpost, which talks to its background part.\nexec {quoted} status --menubar\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

pub fn remove_plugin(dir: &Path) -> io::Result<bool> {
    let path = plugin_file(dir);
    match std::fs::read_to_string(&path) {
        Ok(text) if text.contains(MARKER) => std::fs::remove_file(&path).map(|_| true),
        Ok(_) => Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} was not made by Aetherpost, so it is left", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aetherpost-daemon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn web_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut s = s;
                    let mut b = [0u8; 2048];
                    let _ = s.read(&mut b);
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
                });
            }
        });
        addr.to_string()
    }

    #[test]
    fn the_daemon_starts_captures_reports_and_quits() {
        let dir = temp("run");
        let sock = dir.join("d.sock");
        let config = Config { listen: "127.0.0.1:0".into(), ..Default::default() };
        let daemon = Daemon::new_in(config, false, vec![], Some(dir.join("ca")));
        let d = daemon.clone();
        let path = sock.clone();
        let server = std::thread::spawn(move || d.serve(&path));
        for _ in 0..50 {
            if call(&sock, &json!({"cmd": "ping"})).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // the socket is for its owner alone
        assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
        // a second daemon is refused
        let second = Daemon::new(Config::default(), false, vec![]).serve(&sock).unwrap_err();
        assert_eq!(second.kind(), io::ErrorKind::AddrInUse);

        assert_eq!(call(&sock, &json!({"cmd": "status"})).unwrap()["running"], false);
        assert_eq!(call(&sock, &json!({"cmd": "curl"})).unwrap()["ok"], false);
        let started = call(&sock, &json!({"cmd": "start"})).unwrap();
        assert_eq!(started["ok"], true);
        let proxy = started["listen"].as_str().unwrap().to_string();
        assert!(call(&sock, &json!({"cmd": "status"})).unwrap()["running"].as_bool().unwrap());

        // a request through the proxy shows in the status, and its curl can be had
        let web = web_server();
        let mut c = std::net::TcpStream::connect(&proxy).unwrap();
        write!(c, "GET http://{web}/hello HTTP/1.1\r\nHost: {web}\r\nConnection: close\r\n\r\n").unwrap();
        let mut sink = String::new();
        c.read_to_string(&mut sink).unwrap();
        assert!(sink.ends_with("ok"), "{sink}");
        let s = call(&sock, &json!({"cmd": "status"})).unwrap();
        assert_eq!((s["count"].as_u64(), s["hosts"][0].as_str()), (Some(1), Some("127.0.0.1")));
        assert!(call(&sock, &json!({"cmd": "curl"})).unwrap()["curl"].as_str().unwrap().contains(&format!("http://{web}/hello")));

        // rules: kept as given, breakpoints too, and used by the proxy but for those
        let block = crate::rules::Rule { name: "nope".into(), host: "127.0.0.1".into(), action: Action::Block { status: 403 }, enabled: true, ..Default::default() };
        let hold = crate::rules::Rule { name: "hold".into(), action: Action::Breakpoint { request: true, response: false }, enabled: true, ..Default::default() };
        let set = call(&sock, &json!({"cmd": "set_rules", "rules": [block.clone(), hold.clone()]})).unwrap();
        assert_eq!(set["ok"], true, "{set}");
        let got: Vec<crate::rules::Rule> = serde_json::from_value(call(&sock, &json!({"cmd": "get_rules"})).unwrap()["rules"].clone()).unwrap();
        assert_eq!(got, vec![block.clone(), hold]);
        assert_eq!(call(&sock, &json!({"cmd": "status"})).unwrap()["rules"], 1);
        assert_eq!(call(&sock, &json!({"cmd": "set_rules", "rules": "junk"})).unwrap()["ok"], false);
        call(&sock, &json!({"cmd": "set_rules", "rules": []})).unwrap();
        // the hosts to open
        let p = call(&sock, &json!({"cmd": "set_policy", "policy": {"enabled": true, "include": ["*.a.test"], "exclude": ["x.a.test"]}})).unwrap();
        assert_eq!(p["ok"], true, "{p}");
        let p = call(&sock, &json!({"cmd": "get_policy"})).unwrap();
        assert_eq!((p["policy"]["include"][0].as_str(), p["policy"]["exclude"][0].as_str()), (Some("*.a.test"), Some("x.a.test")));
        call(&sock, &json!({"cmd": "set_policy", "policy": {"enabled": false}})).unwrap();
        // switches
        assert_eq!(call(&sock, &json!({"cmd": "https", "on": true})).unwrap()["https"], true);
        assert!(call(&sock, &json!({"cmd": "status"})).unwrap()["https"].as_bool().unwrap());
        // a window's copy of the list: all of it at first, then only what changed
        let first = call(&sock, &json!({"cmd": "changes", "since": 0, "epoch": 0})).unwrap();
        assert_eq!((first["reset"].as_bool(), first["exchanges"].as_array().map(Vec::len)), (Some(false), Some(1)));
        let (version, epoch) = (first["version"].as_u64().unwrap(), first["epoch"].as_u64().unwrap());
        let quiet = call(&sock, &json!({"cmd": "changes", "since": version, "epoch": epoch})).unwrap();
        assert_eq!(quiet["exchanges"].as_array().map(Vec::len), Some(0));
        call(&sock, &json!({"cmd": "clear"})).unwrap();
        let after = call(&sock, &json!({"cmd": "changes", "since": version, "epoch": epoch})).unwrap();
        assert_eq!(after["reset"], true);
        assert_eq!(call(&sock, &json!({"cmd": "status"})).unwrap()["count"], 0);
        call(&sock, &json!({"cmd": "toggle"})).unwrap();
        assert!(!call(&sock, &json!({"cmd": "status"})).unwrap()["running"].as_bool().unwrap());
        assert_eq!(call(&sock, &json!({"cmd": "nonsense"})).unwrap()["ok"], false);

        call(&sock, &json!({"cmd": "quit"})).unwrap();
        server.join().unwrap().unwrap();
        assert!(!sock.exists(), "the socket is removed when it ends");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn breakpoints_are_left_out_of_the_daemon() {
        let rules = vec![
            crate::rules::Rule { name: "hold".into(), action: Action::Breakpoint { request: true, response: false }, ..Default::default() },
            crate::rules::Rule { name: "block".into(), action: Action::Block { status: 403 }, ..Default::default() },
        ];
        let d = Daemon::new(Config::default(), false, rules);
        assert_eq!(d.skipped_breakpoints, 1);
        let s = d.handle(&json!({"cmd": "status"}));
        assert_eq!((s["rules"].as_u64(), s["skipped_breakpoints"].as_u64()), (Some(1), Some(1)));
    }

    #[test]
    fn the_menu_shows_the_state_and_what_a_click_does() {
        let off = menubar(None, "/usr/bin/aetherpost", false);
        assert!(off.starts_with("○ Aetherpost\n---\n"), "{off}");
        assert!(off.contains("Start capturing | shell=/usr/bin/aetherpost param1=ctl param2=start refresh=true"));
        let status = json!({"running": true, "listen": "127.0.0.1:8080", "count": 128, "errors": 2, "failed": 5, "https": false, "hosts": ["a.test", "b.test"]});
        let on = menubar(Some(&status), "aetherpost", false);
        assert!(on.starts_with("●! 128\n---\n"), "{on}");
        for expected in ["Capturing on 127.0.0.1:8080", "128 requests, 5 failed", "Stop capturing | shell=aetherpost param1=ctl param2=toggle refresh=true", "Open HTTPS | shell=aetherpost param1=ctl param2=https param3=on refresh=true", "Copy last request as curl", "  a.test", "Open Aetherpost | shell=aetherpost\n"] {
            assert!(on.contains(expected), "{expected} is missing from:\n{on}");
        }
        // a 404 is not an alarm: only a broken connection turns the dot
        let only_404 = json!({"running": true, "listen": "x", "count": 3, "errors": 0, "failed": 3});
        assert!(menubar(Some(&only_404), "aetherpost", false).starts_with("● 3\n"));
        // compact: only the dot
        assert!(menubar(Some(&status), "aetherpost", true).starts_with("●!\n---\n"));
        // an empty list offers neither clear nor curl
        let empty = menubar(Some(&json!({"running": false, "count": 0, "errors": 0})), "aetherpost", false);
        assert!(!empty.contains("Clear") && !empty.contains("curl") && empty.contains("Start capturing | "), "{empty}");
    }

    #[test]
    fn the_plugin_is_installed_and_removed_but_never_over_someone_elses() {
        let dir = temp("plugin");
        let path = install_plugin(&dir, "/opt/my tools/aetherpost").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("#!/bin/sh\n") && text.contains("exec '/opt/my tools/aetherpost' status --menubar"), "{text}");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o111, 0o111);
        // again is fine
        install_plugin(&dir, "/opt/aetherpost").unwrap();
        assert!(remove_plugin(&dir).unwrap());
        assert!(!remove_plugin(&dir).unwrap());
        std::fs::write(plugin_file(&dir), "#!/bin/sh\necho mine\n").unwrap();
        assert!(install_plugin(&dir, "x").is_err());
        assert!(remove_plugin(&dir).is_err());
        assert_eq!(std::fs::read_to_string(plugin_file(&dir)).unwrap(), "#!/bin/sh\necho mine\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

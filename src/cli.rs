//! The commands that need no window: run, import, code.

use std::path::PathBuf;
use std::process::ExitCode;

use aetherpost::import;
use aetherpost::request::Request;
use aetherpost::runner;
use aetherpost::script::Scope;
use aetherpost::tls::Tls;
use aetherpost::workspace::Workspace;

/// The options of a command: `--name value` pairs, flags that repeat, and what is left over
#[derive(Default)]
struct Options {
    rest: Vec<String>,
    env: Option<String>,
    workspace: Option<String>,
    iterations: Option<usize>,
    vars: Vec<(String, String)>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--env" => o.env = Some(value()?),
            "--workspace" => o.workspace = Some(value()?),
            "--iterations" => o.iterations = Some(value()?.parse().map_err(|_| "--iterations needs a number".to_string())?),
            "--var" => {
                let v = value()?;
                let (k, v) = v.split_once('=').ok_or("--var needs NAME=VALUE")?;
                o.vars.push((k.into(), v.into()));
            }
            s if s.starts_with("--") => return Err(format!("Unknown option {s}")),
            _ => o.rest.push(a.clone()),
        }
    }
    Ok(o)
}

fn fail(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
}

fn workspace(o: &Options) -> Workspace {
    Workspace::user(o.workspace.as_deref().or(aetherpost::config::Config::load().workspace.as_deref()))
}

/// A path as given, or inside the workspace
fn locate(ws: &Workspace, given: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(given);
    if direct.exists() {
        return std::fs::canonicalize(&direct).ok();
    }
    let inside = ws.root.join(given);
    inside.exists().then(|| std::fs::canonicalize(inside).unwrap_or_default())
}

fn scope_for(ws: &Workspace, o: &Options) -> Result<Scope, String> {
    let mut scope = Scope::default();
    if let Some(name) = o.env.as_ref().or(aetherpost::config::Config::load().environment.as_ref()).filter(|_| o.env.is_some() || ws.root.exists()) {
        match ws.load_environment(name) {
            Ok(env) => scope.environment = env.variables,
            Err(e) if o.env.is_some() => return Err(format!("The environment {name} could not be read: {e}")),
            Err(_) => {}
        }
    }
    for (k, v) in &o.vars {
        scope.environment.insert(k.clone(), v.clone());
    }
    Ok(scope)
}

pub fn run(args: &[String]) -> ExitCode {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    let ws = workspace(&o);
    let Some(target) = o.rest.first() else { return fail("Which request or folder? aetherpost run PATH") };
    let Some(path) = locate(&ws, target) else { return fail(format!("{target} was not found, here or in {}", ws.root.display())) };
    let mut scope = match scope_for(&ws, &o) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    // a folder outside the workspace is read as one
    let reader = if path.starts_with(&ws.root) { ws } else { Workspace::open(path.parent().map(PathBuf::from).unwrap_or_default(), PathBuf::new()) };
    let requests = runner::collect(&reader, &path);
    if requests.is_empty() {
        return fail(format!("There are no requests in {}", path.display()));
    }
    let tls = Tls::new(None, Default::default());
    let mut totals = (0usize, 0usize, 0usize); // requests failed, tests passed, tests failed
    let steps = runner::run(&requests, &mut scope, &tls, o.iterations.unwrap_or(1), |s| {
        let status = s.status.map_or("---".to_string(), |c| c.to_string());
        println!("{:<7} {} {status} {} ms", s.method, s.url, s.duration.as_millis());
        for line in &s.logs {
            println!("    log: {line}");
        }
        if let Some(e) = &s.error {
            println!("    error: {e}");
        }
        for t in &s.tests {
            match &t.error {
                None => println!("    pass  {}", t.name),
                Some(e) => println!("    FAIL  {}: {e}", t.name),
            }
        }
    });
    for s in &steps {
        totals.0 += usize::from(s.failed());
        totals.1 += s.tests.iter().filter(|t| t.passed).count();
        totals.2 += s.tests.iter().filter(|t| !t.passed).count();
    }
    println!("\n{} request{}, {} failed; {} test{} passed, {} failed", steps.len(), if steps.len() == 1 { "" } else { "s" }, totals.0, totals.1, if totals.1 == 1 { "" } else { "s" }, totals.2);
    if totals.0 == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

pub fn import(args: &[String]) -> ExitCode {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    let Some(file) = o.rest.first() else { return fail("Which file? aetherpost import FILE") };
    let source = if file == "-" {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s);
        Ok(s)
    } else {
        std::fs::read_to_string(file)
    };
    let source = match source {
        Ok(s) => s,
        Err(e) => return fail(format!("{file} could not be read: {e}")),
    };
    let ws = workspace(&o);
    let result = import::apply(&ws, &source);
    match result {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

pub fn code(args: &[String]) -> ExitCode {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    let [language, file] = o.rest.as_slice() else { return fail("aetherpost code LANGUAGE REQUEST.toml") };
    let ws = workspace(&o);
    let Some(path) = locate(&ws, file) else { return fail(format!("{file} was not found")) };
    let request: Request = match Workspace::open(PathBuf::new(), PathBuf::new()).load_request(&path) {
        Ok(r) => r,
        Err(e) => return fail(format!("{file} could not be read: {e}")),
    };
    let scope = match scope_for(&ws, &o) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    // variables that are not known stay as they are: the code is still useful
    let mut vars = scope.variables();
    for name in request.resolve(&vars).err().into_iter().flatten() {
        vars.set(&name, &format!("{{{{{name}}}}}"));
    }
    let resolved = match request.resolve(&vars) {
        Ok(r) => r,
        Err(e) => return fail(format!("No value for {}", e.join(", "))),
    };
    match aetherpost::codegen::generate(language, &resolved) {
        Some(code) => {
            print!("{code}");
            ExitCode::SUCCESS
        }
        None => fail(format!("{language} is not a language here. Choose one of: {}", aetherpost::codegen::LANGUAGES.map(|(k, _)| k).join(", "))),
    }
}


/// A mock server from routes (`.toml`) or an OpenAPI description (`.json`, `.yaml`), printing each request
pub fn mock(args: &[String]) -> ExitCode {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    let Some(file) = o.rest.first() else { return fail("aetherpost mock SPEC [ADDR]: SPEC is a routes .toml or an OpenAPI .json or .yaml") };
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => return fail(format!("{file} could not be read: {e}")),
    };
    let routes = if file.ends_with(".toml") { aetherpost::mock::from_toml(&text) } else { aetherpost::mock::from_openapi(&text) };
    let routes = match routes {
        Ok(r) if !r.is_empty() => r,
        Ok(_) => return fail(format!("{file} has no routes")),
        Err(e) => return fail(e),
    };
    let addr = o.rest.get(1).map_or("127.0.0.1:8081", String::as_str);
    let store = aetherpost::exchange::Store::default();
    let mock = match aetherpost::mock::Mock::start(addr, routes.clone(), store.clone()) {
        Ok(m) => m,
        Err(e) => return fail(format!("Cannot listen on {addr}: {e}")),
    };
    eprintln!("Answering {} route{} at http://{}", routes.len(), if routes.len() == 1 { "" } else { "s" }, mock.addr());
    for r in &routes {
        eprintln!("  {:<7} {}  ->  {}", r.method, r.path, r.status);
    }
    let mut seen = 0;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let lines: Vec<String> = store.with(|items| items.iter().skip(seen).map(|e| format!("{:<7} {} {}", e.method, e.path, e.status.map_or("---".into(), |s| s.to_string()))).collect());
        seen += lines.len();
        for l in lines {
            println!("{l}");
        }
    }
}

/// Talks to a WebSocket: each line of standard input is sent as a message, each message that
/// arrives is printed as `< text`
pub fn ws(args: &[String]) -> ExitCode {
    use aetherpost::ws::{Message, connect};
    let mut headers = Vec::new();
    let mut url = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--header" | "-H" => match it.next().and_then(|h| h.split_once(':')) {
                Some((n, v)) => headers.push((n.trim().to_string(), v.trim().to_string())),
                None => return fail("--header needs NAME: VALUE"),
            },
            s if s.starts_with("--") => return fail(format!("Unknown option {s}")),
            _ => url = Some(a.clone()),
        }
    }
    let Some(url) = url else { return fail("aetherpost ws URL [--header \"Name: value\"]...") };
    let tls = Tls::new(None, Default::default());
    let mut socket = match connect(&url, &headers, &tls) {
        Ok(s) => s,
        Err(e) => return fail(format!("Could not connect: {e}")),
    };
    eprintln!("Connected. Each line you type is sent; Ctrl+D closes.");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut line = String::new();
        while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
            if tx.send(line.trim_end_matches(['\r', '\n']).to_string()).is_err() {
                return;
            }
            line.clear();
        }
    });
    let mut closing_since: Option<std::time::Instant> = None;
    loop {
        match rx.try_recv() {
            Ok(text) => {
                if let Err(e) = socket.send(&Message::Text(text)) {
                    return fail(format!("Could not send: {e}"));
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) if closing_since.is_none() => {
                let _ = socket.send(&Message::Close(None, String::new()));
                closing_since = Some(std::time::Instant::now());
            }
            Err(_) => {}
        }
        if closing_since.is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(2)) {
            return ExitCode::SUCCESS;
        }
        match socket.poll(std::time::Duration::from_millis(100)) {
            Ok(Some(Message::Text(t))) => println!("< {t}"),
            Ok(Some(Message::Binary(b))) => println!("< ({} bytes of binary)", b.len()),
            Ok(Some(Message::Close(code, reason))) => {
                eprintln!("Closed by the server{}{}", code.map_or(String::new(), |c| format!(" ({c})")), if reason.is_empty() { String::new() } else { format!(": {reason}") });
                return ExitCode::SUCCESS;
            }
            Ok(_) => {}
            Err(e) => return fail(format!("Connection lost: {e}")),
        }
    }
}

/// Listens to a server-sent event stream and prints each event
pub fn sse(args: &[String]) -> ExitCode {
    let mut headers = Vec::new();
    let mut url = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--header" | "-H" => match it.next().and_then(|h| h.split_once(':')) {
                Some((n, v)) => headers.push((n.trim().to_string(), v.trim().to_string())),
                None => return fail("--header needs NAME: VALUE"),
            },
            s if s.starts_with("--") => return fail(format!("Unknown option {s}")),
            _ => url = Some(a.clone()),
        }
    }
    let Some(url) = url else { return fail("aetherpost sse URL [--header \"Name: value\"]...") };
    let tls = Tls::new(None, Default::default());
    match aetherpost::sse::listen(&url, &headers, &tls, None, |e| {
        println!("[{}]{} {}", e.name, e.id.as_ref().map_or(String::new(), |i| format!(" #{i}")), e.data.replace('\n', "\n    "));
        true
    }) {
        Ok(_) => {
            eprintln!("The server ended the stream.");
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("Stopped: {e}")),
    }
}

/// Gets the token for a request's OAuth 2.0 login and prints it. For the authorization-code
/// grant this opens the browser.
pub fn token(args: &[String]) -> ExitCode {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    let Some(file) = o.rest.first() else { return fail("aetherpost token REQUEST.toml [--env NAME]") };
    let ws = workspace(&o);
    let Some(path) = locate(&ws, file) else { return fail(format!("{file} was not found")) };
    let request: Request = match Workspace::open(PathBuf::new(), PathBuf::new()).load_request(&path) {
        Ok(r) => r,
        Err(e) => return fail(format!("{file} could not be read: {e}")),
    };
    let aetherpost::request::Auth::OAuth2(cfg) = &request.auth else { return fail("This request does not use an OAuth 2.0 login (see its Auth tab)") };
    let scope = match scope_for(&ws, &o) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    let cfg = cfg.filled(&scope.variables());
    let tls = Tls::new(None, Default::default());
    let got = match cfg.grant {
        aetherpost::oauth::Grant::AuthorizationCode => aetherpost::oauth::authorize(
            &cfg,
            &tls,
            &|url| {
                eprintln!("Open this address in a browser if it does not open by itself:\n{url}");
                aetherpost::oauth::open_browser(url);
            },
            std::time::Duration::from_secs(300),
        ),
        _ => aetherpost::oauth::token(&cfg, &tls),
    };
    match got {
        Ok(t) => {
            println!("{}", t.access);
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

fn exe() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "aetherpost".into())
}

/// Starts the background part and waits until it answers
fn start_daemon() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let path = aetherpost::daemon::socket_path();
    std::process::Command::new(exe())
        .arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // a group of its own, so that it stays when the menu bar item that started it ends
        .process_group(0)
        .spawn()
        .map_err(|e| format!("The background part could not be started: {e}"))?;
    for _ in 0..50 {
        if aetherpost::daemon::call(&path, &serde_json::json!({"cmd": "ping"})).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err("The background part did not come up".into())
}

/// Runs the background part in this terminal: `--start` begins capturing at once
pub fn daemon(args: &[String]) -> ExitCode {
    let config = aetherpost::config::Config::load();
    let d = aetherpost::daemon::Daemon::new(config, true, aetherpost::rules::load());
    let path = aetherpost::daemon::socket_path();
    let start_now = args.iter().any(|a| a == "--start");
    if d.skipped_breakpoints > 0 {
        eprintln!("Breakpoints are only for the window: {} left out", d.skipped_breakpoints);
    }
    eprintln!("Waiting for commands at {}", path.display());
    if start_now {
        let answer = d.handle(&serde_json::json!({"cmd": "start"}));
        match answer["listen"].as_str() {
            Some(at) => eprintln!("Capturing on {at}"),
            None => return fail(answer["error"].as_str().unwrap_or("could not start")),
        }
    }
    match d.serve(&path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}

/// Sends the background part a command, starting it first if it is not there and the command
/// wants it running
pub fn ctl(args: &[String]) -> ExitCode {
    use serde_json::json;
    let path = aetherpost::daemon::socket_path();
    let (word, rest) = match args.split_first() {
        Some((w, r)) => (w.as_str(), r),
        None => return fail("aetherpost ctl start|stop|toggle|status|clear|https on|off|curl|copy-curl|quit"),
    };
    let request = match word {
        "start" | "stop" | "toggle" | "clear" | "status" | "quit" | "ping" => json!({"cmd": word}),
        "https" => match rest.first().map(String::as_str) {
            Some("on") => json!({"cmd": "https", "on": true}),
            Some("off") => json!({"cmd": "https", "on": false}),
            None => json!({"cmd": "https"}),
            Some(other) => return fail(format!("https on or off, not {other}")),
        },
        "curl" | "copy-curl" => json!({"cmd": "curl"}),
        other => return fail(format!("Unknown command {other}")),
    };
    let mut answer = aetherpost::daemon::call(&path, &request);
    if answer.is_err() && matches!(word, "start" | "toggle" | "https" | "ping") {
        if let Err(e) = start_daemon() {
            return fail(e);
        }
        answer = aetherpost::daemon::call(&path, &request);
    }
    let answer = match answer {
        Ok(a) => a,
        Err(_) if word == "quit" => return ExitCode::SUCCESS,
        Err(_) => return fail("Aetherpost is not running in the background. Start it with: aetherpost ctl start"),
    };
    if answer["ok"] != true {
        return fail(answer["error"].as_str().unwrap_or("that did not work"));
    }
    match word {
        "curl" => println!("{}", answer["curl"].as_str().unwrap_or("")),
        "copy-curl" => {
            let text = answer["curl"].as_str().unwrap_or("").to_string();
            // the desktop's clipboard, if there is a tool for it; else the text is printed
            let copied = std::process::Command::new("wl-copy").stdin(std::process::Stdio::piped()).spawn().ok().and_then(|mut child| {
                std::io::Write::write_all(child.stdin.as_mut()?, text.as_bytes()).ok()?;
                drop(child.stdin.take());
                child.wait().ok().filter(|s| s.success())
            });
            if copied.is_none() {
                println!("{text}");
            }
        }
        "status" => println!("{}", answer),
        _ => {}
    }
    ExitCode::SUCCESS
}

/// What the menu bar item prints: `aetherpost status --menubar`
pub fn status(args: &[String]) -> ExitCode {
    let path = aetherpost::daemon::socket_path();
    let answer = aetherpost::daemon::call(&path, &serde_json::json!({"cmd": "status"})).ok().filter(|a| a["ok"] == true);
    if args.iter().any(|a| a == "--menubar") {
        let compact = std::env::var("AETHER_COMPACT").is_ok_and(|v| v == "1");
        // a path with a space cannot be a shell= value: the name is looked up instead
        let exe = Some(exe()).filter(|e| !e.contains(' ')).unwrap_or_else(|| "aetherpost".into());
        print!("{}", aetherpost::daemon::menubar(answer.as_ref(), &exe, compact));
        return ExitCode::SUCCESS;
    }
    match answer {
        Some(a) => {
            println!("{} on {}: {} request{}, {} failed{}", if a["running"] == true { "Capturing" } else { "Not capturing" }, a["listen"].as_str().unwrap_or(""), a["count"], if a["count"] == 1 { "" } else { "s" }, a["failed"], if a["https"] == true { ", HTTPS opened" } else { "" });
            ExitCode::SUCCESS
        }
        None => {
            println!("Aetherpost is not running in the background.");
            ExitCode::FAILURE
        }
    }
}

/// Adds or removes the menu bar item
pub fn menubar(args: &[String]) -> ExitCode {
    let dir = aetherpost::daemon::plugins_dir();
    match args.first().map(String::as_str) {
        Some("install") => match aetherpost::daemon::install_plugin(&dir, &exe()) {
            Ok(path) => {
                println!("Added {}", path.display());
                println!("The menu bar picks it up within a few seconds. Remove it with: aetherpost menubar remove");
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        Some("remove") => match aetherpost::daemon::remove_plugin(&dir) {
            Ok(true) => {
                println!("Removed the menu bar item.");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("There was no menu bar item to remove.");
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        _ => fail("aetherpost menubar install|remove"),
    }
}

use std::process::ExitCode;

use aetherpost::exchange::Store;
use aetherpost::proxy::Proxy;

mod cli;

const USAGE: &str = "Aetherpost: an HTTP debugging proxy and API client

  aetherpost [-r] [--browser] [--standalone] [ADDR] [REQUEST.toml] [--send]
                             open the window (it starts listening by itself); -r opens Requests;
                             --browser opens a browser through the proxy; --settings the settings;
                             a request file is opened, and --send sends it; if the background
                             part is running the window shows its capture, unless --standalone
  aetherpost ca              the certificate to trust for opened HTTPS, and how to install it
  aetherpost proxy [ADDR] [--https]
                             run the proxy without a window, listing what passes; --https
                             opens HTTPS (the program must trust the certificate: see ca)
                             (ADDR is host:port, 127.0.0.1:8080 if not given)
  aetherpost run PATH [--env NAME] [--var NAME=VALUE]... [--iterations N] [--workspace DIR]
                             run a request or a folder of requests with their scripts and
                             tests, print the results; the exit status is 1 if any failed
  aetherpost import FILE [--workspace DIR]
                             bring in a Postman collection or environment, a HAR file or a
                             curl command (from a file, or `-` for standard input)
  aetherpost code LANGUAGE REQUEST.toml [--env NAME] [--workspace DIR]
                             write a request as code: curl, python, javascript, go, httpie
  aetherpost mock SPEC [ADDR]
                             answer requests from routes (.toml) or an OpenAPI description
                             (.json or .yaml), at 127.0.0.1:8081 if no ADDR is given
  aetherpost ws URL [--header \"Name: value\"]...
                             talk to a WebSocket: lines you type are sent, messages are printed
  aetherpost sse URL [--header \"Name: value\"]...
                             listen to a server-sent event stream and print each event
  aetherpost token REQUEST.toml [--env NAME]
                             get the OAuth 2.0 token of a request's login and print it
  aetherpost daemon [--start]
                             the background part: owns the capture and answers commands on a
                             socket (--start begins capturing at once)
  aetherpost ctl COMMAND     start, stop, toggle, status, clear, https on|off, curl, copy-curl,
                             quit: talk to the background part (start and toggle start it)
  aetherpost status [--menubar]
                             one line about the capture, or what the menu bar item prints
  aetherpost menubar install|remove
                             add or remove the menu bar item (a script in
                             ~/Library/aether/config/plugins)
  aetherpost --help
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some("ca") => ca(),
        Some("run") => cli::run(&args[1..]),
        Some("import") => cli::import(&args[1..]),
        Some("code") => cli::code(&args[1..]),
        Some("mock") => cli::mock(&args[1..]),
        Some("ws") => cli::ws(&args[1..]),
        Some("sse") => cli::sse(&args[1..]),
        Some("token") => cli::token(&args[1..]),
        Some("daemon") => cli::daemon(&args[1..]),
        Some("ctl") => cli::ctl(&args[1..]),
        Some("status") => cli::status(&args[1..]),
        Some("menubar") => cli::menubar(&args[1..]),
        Some("proxy") => {
            let https = args.iter().any(|a| a == "--https");
            headless(args[1..].iter().find(|a| !a.starts_with("--")).map_or("127.0.0.1:8080", String::as_str), https)
        }
        _ if args.iter().all(|a| matches!(a.as_str(), "-s" | "-r" | "--send" | "--standalone" | "--browser" | "--settings") || !a.starts_with('-')) => {
            let flag = |f: &str| args.iter().any(|a| a == f);
            let mut launch = aetherpost::gui::Launch { start: flag("-s"), requests: flag("-r"), send: flag("--send"), standalone: flag("--standalone"), browser: flag("--browser"), settings: flag("--settings"), ..Default::default() };
            for arg in args.iter().filter(|a| !a.starts_with('-')) {
                match arg.ends_with(".toml") {
                    true => launch.open = Some(arg.into()),
                    false => launch.address = Some(arg.clone()),
                }
            }
            window(launch)
        }
        other => {
            eprintln!("Unknown option {}\n\n{USAGE}", other.unwrap_or_default());
            ExitCode::FAILURE
        }
    }
}

fn window(launch: aetherpost::gui::Launch) -> ExitCode {
    // the interface is Wayland only, so X11 must not be used even where it's available
    if std::env::var_os("DISPLAY").is_some() {
        // SAFETY: no other threads exist yet
        unsafe { std::env::remove_var("DISPLAY") };
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("WAYLAND_SOCKET").is_none() {
        eprintln!("A Wayland session is required. Use: aetherpost proxy");
        return ExitCode::FAILURE;
    }
    match aetherpost::gui::run(launch) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn ca() -> ExitCode {
    let tls = aetherpost::tls::Tls::new(Some(aetherpost::config::ca_dir()), Default::default());
    match tls.ca() {
        Ok(_) => {
            let path = tls.ca_path().expect("the authority has a folder");
            println!("{}", path.display());
            println!();
            println!("Trust it on this computer (Debian and others that use update-ca-certificates):");
            println!("  sudo cp '{}' /usr/local/share/ca-certificates/aetherpost.crt && sudo update-ca-certificates", path.display());
            println!("Firefox and Chromium keep their own list: import the file in their certificate settings.");
            println!("Then switch HTTPS on in the window, or use: aetherpost proxy --https");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("The certificate authority could not be made: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the proxy and prints one line for each exchange when it is done
fn headless(addr: &str, https: bool) -> ExitCode {
    let store = Store::default();
    let mut config = aetherpost::config::Config::load();
    config.https.enabled = https;
    let tls = aetherpost::tls::Tls::new(Some(aetherpost::config::ca_dir()), config.https);
    if https {
        if let Err(e) = tls.ca() {
            eprintln!("The certificate authority could not be made: {e}");
            return ExitCode::FAILURE;
        }
    }
    // nobody is there to answer a breakpoint, so those rules are left out
    let mut rules = aetherpost::rules::load();
    let before = rules.len();
    rules.retain(|r| !matches!(r.action, aetherpost::rules::Action::Breakpoint { .. }));
    if rules.len() != before {
        eprintln!("Breakpoints are only for the window: {} left out", before - rules.len());
    }
    let engine = std::sync::Arc::new(aetherpost::rules::Engine::new(rules));
    let proxy = match Proxy::start_full(addr, store.clone(), tls, engine) {
        Ok(proxy) => proxy,
        Err(e) => {
            eprintln!("Cannot listen on {addr}: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("Listening on {}", proxy.addr());
    let mut printed = std::collections::HashSet::new();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let lines: Vec<(u64, String)> = store.with(|items| {
            items
                .iter()
                .filter(|e| !e.open)
                .map(|e| {
                    let status = e.status.map_or("---".to_string(), |s| s.to_string());
                    (e.id, format!("{:<7} {status} {} {}", e.method, e.url(), e.error.as_deref().unwrap_or("")))
                })
                .collect()
        });
        for (id, line) in lines {
            if printed.insert(id) {
                println!("{}", line.trim_end());
            }
        }
    }
}

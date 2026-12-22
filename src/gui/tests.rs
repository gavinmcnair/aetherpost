use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::*;
use crate::exchange::Exchange;

fn exchange(method: &str, host: &str, path: &str, status: u16) -> Exchange {
    Exchange {
        method: method.into(),
        scheme: "http".into(),
        host: host.into(),
        port: 80,
        path: path.into(),
        status: Some(status),
        response_headers: vec![("Content-Type".into(), "application/json".into())],
        response_body: b"{\"ok\":true}".to_vec(),
        ..Default::default()
    }
}

fn harness(store: Store) -> Harness<'static, App> {
    let dir = std::env::temp_dir().join(format!("aetherpost-gui-ws-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = crate::config::Config { listen: "127.0.0.1:0".into(), workspace: Some(dir.join("ws").display().to_string()), ..Default::default() };
    let mut app = App::new(egui::Context::default(), store, config);
    // settings and secrets are never written to the user's own folders by a test
    app.persist = false;
    app.workspace = crate::workspace::Workspace::open(dir.join("ws"), dir.join("secrets.toml"));
    let mut harness = Harness::builder().with_size(egui::vec2(1100.0, 500.0)).build_state(|ctx, app: &mut App| app.frame(ctx), app);
    // the context of the harness replaces the one the app was created with
    harness.state_mut().ctx = harness.ctx.clone();
    harness
}

#[test]
fn empty_state_says_what_will_happen() {
    let mut h = harness(Store::default());
    h.run();
    h.get_by_label("Start");
}

#[test]
fn rows_and_counts_show() {
    let store = Store::default();
    store.add(exchange("GET", "example.com", "/a", 200));
    store.add(exchange("POST", "api.example.com", "/b", 500));
    let mut h = harness(store);
    h.run();
    h.get_by_label("1 ok");
    h.get_by_label("1 failed");
}

#[test]
fn start_and_stop_follow_the_button() {
    let mut h = harness(Store::default());
    h.run();
    h.get_by_label("Start").click();
    // a running proxy keeps asking for repaints, so the frames are stepped by hand
    h.step();
    h.step();
    assert!(h.state().running());
    // the button now pauses the list, and goes on with it; the proxy keeps listening
    h.get_by_label("Pause").click();
    h.step();
    h.step();
    assert!(h.state().running() && h.state().paused());
    h.get_by_label("Resume").click();
    h.step();
    h.step();
    assert!(!h.state().paused());
}

#[test]
fn filter_narrows_the_list() {
    let store = Store::default();
    store.add(exchange("GET", "example.com", "/a", 200));
    store.add(exchange("POST", "api.example.com", "/b", 500));
    let mut h = harness(store);
    h.run();
    h.state_mut().filter_text = "method:post".into();
    h.run();
    assert_eq!(h.state().visible.len(), 1);
}

#[test]
fn the_https_dialog_shows_the_certificate_and_closes_on_cancel() {
    let mut h = harness(Store::default());
    // the authority goes in a folder of its own, not the user's
    let dir = std::env::temp_dir().join(format!("aetherpost-gui-test-{}", std::process::id()));
    h.state_mut().tls = crate::tls::Tls::new(Some(dir.clone()), Default::default());
    h.run();
    h.state_mut().open_https();
    h.run();
    h.get_by_label("Copy path");
    h.get_by_label("Never these hosts");
    h.get_by_label("Cancel").click();
    h.run();
    assert!(h.query_by_label("Copy path").is_none());
    assert!(!h.state().tls.policy().enabled, "cancelling changes nothing");
    let _ = std::fs::remove_dir_all(dir);
}

fn local_server() -> u16 {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\n\r\n{\"hello\":\"x\"}");
        }
    });
    port
}

#[test]
fn a_request_is_sent_and_its_answer_shown() {
    let port = local_server();
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    h.state_mut().requests.editor_mut().request_mut().url = format!("http://127.0.0.1:{port}/hello");
    h.run();
    h.get_by_label("Send").click();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h.state().store.is_empty() {
        assert!(std::time::Instant::now() < deadline, "no answer");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    h.step();
    h.step();
    assert!(h.query_all_by_label("200 OK").count() >= 1);
    let sent = h.state().store.get(1).unwrap();
    assert!(sent.sent && sent.status == Some(200));
}

#[test]
fn an_unknown_variable_stops_the_send() {
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    h.state_mut().requests.editor_mut().request_mut().url = "{{base}}/x".into();
    h.run();
    h.get_by_label("Send").click();
    h.run();
    assert!(h.state().store.is_empty());
    h.get_by_label_contains("{{base}} not set");
}

#[test]
fn a_captured_exchange_can_be_edited_and_sent() {
    let store = Store::default();
    let id = store.add(exchange("POST", "api.example.com", "/b?x=1", 500));
    let mut h = harness(store);
    h.run();
    h.state_mut().edit_exchange(id);
    h.run();
    assert_eq!(h.state().mode, super::requests::Mode::Requests);
    assert_eq!(h.state().requests.editor_mut_ref().request_ref().url, "http://api.example.com/b?x=1");
}

#[test]
fn a_held_message_gets_a_window_and_continues_on_execute() {
    use crate::rules::{Decision, Pause, Side};
    let mut h = harness(Store::default());
    h.run();
    let engine = h.state().engine.clone();
    let pause = Pause { id: 1, side: Side::Request, rule: "stop".into(), host: "h.test".into(), method: "GET".into(), path: "/a".into(), status: 0, headers: vec![], body: vec![] };
    let waiting = std::thread::spawn(move || engine.pause(pause));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.state().engine.paused().is_empty() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.step();
    h.step();
    h.get_by_label("Execute").click();
    h.step();
    h.step();
    assert!(matches!(waiting.join().unwrap(), Decision::Continue(p) if p.path == "/a"));
}

#[test]
fn rules_apply_at_once_and_the_dialog_lists_them() {
    let mut h = harness(Store::default());
    h.run();
    h.state_mut().add_rule(crate::rules::Rule { name: "No ads".into(), host: "ads.test".into(), action: crate::rules::Action::Block { status: 403 }, ..Default::default() });
    assert_eq!(h.state().engine.matching("GET", "ads.test", "/").len(), 1);
    h.state_mut().open_rules(None);
    h.run();
    h.get_by_label_contains("No ads");
    h.get_by_label("Cancel").click();
    h.run();
    assert!(h.query_by_label("Add a rule").is_none());
}

#[test]
fn two_exchanges_can_be_compared() {
    let store = Store::default();
    let a = store.add(exchange("GET", "a.test", "/x", 200));
    let b = store.add(exchange("GET", "a.test", "/x", 500));
    let mut h = harness(store);
    h.run();
    h.state_mut().compare(a, b);
    h.run();
    h.get_by_label_contains("Compare");
}

#[test]
fn a_test_script_runs_after_the_send_and_its_results_are_shown() {
    let port = local_server();
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    {
        let request = h.state_mut().requests.editor_mut().request_mut();
        request.url = format!("http://127.0.0.1:{port}/hello");
        request.test_script = "pm.test('is ok', () => pm.response.to.have.status(200)); pm.test('is wrong', () => pm.expect(1).to.equal(2)); pm.environment.set('seen', 'yes');".into();
    }
    h.run();
    h.get_by_label("Send").click();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h.state().store.is_empty() {
        assert!(std::time::Instant::now() < deadline, "no answer");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    h.step();
    h.step();
    h.get_by_label("Tests (1/2)");
    assert_eq!(h.state().requests.env.variables.get("seen").map(String::as_str), Some("yes"));
    h.step();
    h.get_by_label("is wrong");
    h.get_by_label_contains("expected 1 to equal 2");
}

#[test]
fn a_script_that_fails_before_sending_sends_nothing() {
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    {
        let request = h.state_mut().requests.editor_mut().request_mut();
        request.url = "http://127.0.0.1:1/x".into();
        request.pre_script = "nope();".into();
    }
    h.run();
    h.get_by_label("Send").click();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h.query_all_by_label_contains("pre-request script failed").count() == 0 {
        assert!(std::time::Instant::now() < deadline, "no message");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(h.state().store.is_empty());
}

#[test]
fn a_folder_is_run_and_its_results_listed() {
    let port = local_server();
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    let root = h.state().workspace.root.clone();
    let folder = crate::import::Folder {
        name: "Checks".into(),
        requests: vec![
            crate::request::Request { name: "One".into(), url: format!("http://127.0.0.1:{port}/a"), test_script: "pm.test('fine', () => pm.response.to.have.status(200)); pm.environment.set('x', '1');".into(), ..Default::default() },
            crate::request::Request { name: "Two".into(), url: format!("http://127.0.0.1:{port}/b?x={{{{x}}}}"), test_script: "pm.test('bad', () => pm.expect(1).to.equal(2));".into(), ..Default::default() },
        ],
        ..Default::default()
    };
    let path = h.state().workspace.import(&root, &folder).unwrap();
    h.state_mut().start_run(path);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !h.state().requests.run.as_ref().is_some_and(|r| r.finished()) {
        assert!(std::time::Instant::now() < deadline, "the run did not finish");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    h.step();
    h.step();
    h.get_by_label("Run: Checks");
    h.get_by_label_contains("2 requests, 1 failed");
    let results = h.state().requests.run.as_ref().unwrap().results();
    // the second request got the variable the first one set
    assert!(results[1].url.ends_with("?x=1"), "{}", results[1].url);
    std::fs::remove_dir_all(root.parent().unwrap()).ok();
}

#[test]
fn the_import_dialog_opens_and_names_what_it_takes() {
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    h.state_mut().requests.import = Some(super::runs::ImportDialog { text: "curl https://a.test/x".into(), result: None });
    h.step();
    h.step();
    h.get_by_label_contains("Paste a curl command");
}

#[test]
fn the_code_menu_copies_the_request_with_its_variables_filled_in() {
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    h.state_mut().requests.env.variables.insert("base".into(), "https://api.test".into());
    h.state_mut().requests.editor_mut().request_mut().url = "{{base}}/items/{{missing}}".into();
    h.run();
    h.get_by_label("Code").click();
    h.run();
    h.get_by_label("Python (requests)").click();
    let mut copied = String::new();
    for _ in 0..3 {
        h.step();
        for command in &h.output().platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                copied = text.clone();
            }
        }
        if !copied.is_empty() {
            break;
        }
    }
    assert!(copied.contains("requests.request"), "{copied}");
    assert!(copied.contains("https://api.test/items/{{missing}}"), "{copied}");
}

#[test]
fn the_params_table_edits_the_address() {
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    h.state_mut().requests.editor_mut().request_mut().url = "https://a.test/p?x=1#top".into();
    h.run();
    h.get_by_label("Params (1)").click();
    h.run();
    h.get_by_label("Add a parameter").click();
    h.run();
    assert_eq!(h.state().requests.editor_ref_url(), "https://a.test/p?x=1&name#top");
}

#[test]
fn the_form_table_writes_an_encoded_body() {
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    {
        let r = h.state_mut().requests.editor_mut().request_mut();
        r.method = "POST".into();
        r.url = "http://x.test/login".into();
        r.body = "user=a+b&pw=x%26y".into();
        r.headers.push(crate::request::Header { name: "Content-Type".into(), value: "application/x-www-form-urlencoded".into(), enabled: true });
    }
    h.run();
    h.get_by_label("Body").click();
    h.run();
    h.get_by_label("Add a field").click();
    h.run();
    assert_eq!(h.state().requests.editor_mut_ref().request_ref().body, "user=a+b&pw=x%26y&name=");
}

#[test]
fn the_mock_dialog_starts_a_server_that_answers_and_stops() {
    use std::io::{Read, Write};
    let mut h = harness(Store::default());
    h.state_mut().mocks.open_with("[[route]]\nmethod = \"GET\"\npath = \"/hi/{who}\"\nbody = \"hello {{who}}\"\n");
    h.run();
    // "Start" is also the proxy's button: the dialog's is the last one drawn
    h.get_all_by_label("Start").last().unwrap().click();
    h.step();
    h.step();
    h.get_by_label_contains("Answering 1 route at http://127.0.0.1:");
    let addr = h.state().mocks.addr().expect("the mock is running");
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    write!(s, "GET /hi/ada HTTP/1.1\r\nHost: m\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    assert!(out.ends_with("hello ada"), "{out}");
    assert_eq!(h.state().store.len(), 1);
    // and it can be stopped
    h.get_all_by_label("Stop").last().unwrap().click();
    h.step();
    h.step();
    assert!(h.state().mocks.addr().is_none());
    h.get_by_label("Stopped.");
}

#[test]
fn bad_routes_are_explained_in_the_dialog() {
    let mut h = harness(Store::default());
    h.state_mut().mocks.open_with("this is = not [ valid");
    h.run();
    h.get_all_by_label("Start").last().unwrap().click();
    h.step();
    h.step();
    h.get_by_label_contains("The routes could not be read");
    assert!(h.state().mocks.addr().is_none());
}

fn wait_for(h: &mut Harness<'static, App>, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done(h.state()) {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

fn live_texts(h: &Harness<'static, App>) -> Vec<String> {
    h.state().requests.editor_mut_ref().live_lines().iter().map(|l| l.text.clone()).collect()
}

#[test]
fn a_websocket_connects_sends_and_disconnects() {
    let url = crate::ws::tests::server();
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    h.state_mut().requests.editor_mut().request_mut().url = url;
    h.run();
    h.get_by_label("Connect").click();
    wait_for(&mut h, "the welcome", |a| a.requests.editor_mut_ref().live_lines().iter().any(|l| l.text == "welcome"));
    h.state_mut().requests.editor_mut().live_say("hello");
    wait_for(&mut h, "the echo", |a| a.requests.editor_mut_ref().live_lines().iter().any(|l| l.text == "echo: hello"));
    h.step();
    assert!(h.query_all_by_label("connected").count() >= 1);
    assert!(live_texts(&h).contains(&"hello".to_string()), "what was sent is in the log too");
    h.get_by_label("Disconnect").click();
    h.step();
    h.step();
    assert!(h.state().requests.editor_mut_ref().live_lines().is_empty(), "the log goes with the connection");
}

#[test]
fn an_event_stream_is_listened_to() {
    let url = crate::sse::tests::server(true, "text/event-stream");
    let mut h = harness(Store::default());
    h.state_mut().mode = super::requests::Mode::Requests;
    h.state_mut().requests.editor_mut().request_mut().url = url;
    h.run();
    h.get_by_label("Listen").click();
    wait_for(&mut h, "three events", |a| a.requests.editor_mut_ref().live_lines().iter().filter(|l| l.text.starts_with("three") || l.text.starts_with("one") || l.text.starts_with("[tick] two")).count() == 3);
    let texts = live_texts(&h);
    assert_eq!(texts[0], "Listening");
    assert!(texts.contains(&"[tick] two".to_string()), "{texts:?}");
}

#[test]
fn a_window_attached_to_the_background_part_shows_its_list_and_drives_it() {
    let dir = std::env::temp_dir().join(format!("aetherpost-attach-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("d.sock");
    let config = crate::config::Config { listen: "127.0.0.1:0".into(), ..Default::default() };
    let daemon = crate::daemon::Daemon::new_in(config, false, vec![], Some(dir.join("ca")));
    let (d, path) = (daemon.clone(), sock.clone());
    let server = std::thread::spawn(move || d.serve(&path));
    for _ in 0..100 {
        if sock.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let mut h = harness(Store::default());
    assert!(h.state_mut().attach_at(sock.clone()));
    // something the daemon captured appears in the window, with its body
    daemon.store().add(exchange("GET", "seen.test", "/from-daemon", 200));
    wait_for(&mut h, "the copy of the list", |a| a.store.len() == 1);
    h.step();
    h.get_by_label_contains("seen.test");
    assert_eq!(h.state().store.get(1).unwrap().response_body, b"{\"ok\":true}");
    // later changes come too
    daemon.store().update(1, |e| e.status = Some(500));
    wait_for(&mut h, "the change", |a| a.store.get(1).and_then(|e| e.status) == Some(500));
    // Start in the window starts the daemon's capture
    h.get_all_by_label("Start").next().unwrap().click();
    wait_for(&mut h, "the daemon to run", |a| a.running());
    h.step();
    h.get_by_label_contains("Background part is listening on 127.0.0.1:");
    // and Clear empties both
    h.get_all_by_label("Clear").next().unwrap().click();
    wait_for(&mut h, "the list to clear", |a| a.store.is_empty());
    assert!(daemon.store().is_empty());
    // the copy hears of the clear a moment later; after that, what the window adds stays
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        h.step();
    }
    // what the window sends itself does not meet the daemon's ids
    let local = h.state().store.add(exchange("GET", "local.test", "/mine", 200));
    daemon.store().add(exchange("GET", "later.test", "/later", 200));
    wait_for(&mut h, "the next exchange", |a| a.store.len() == 2);
    assert!(local > 1 << 39 && h.state().store.with(|i| i.iter().any(|e| e.host == "later.test")));
    // stopping works too
    h.get_by_label("Pause").click();
    wait_for(&mut h, "the daemon to pause", |a| a.paused());
    assert!(daemon.store().paused());

    drop(h);
    crate::daemon::call(&sock, &serde_json::json!({"cmd": "quit"})).unwrap();
    server.join().unwrap().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_headers_of_both_sides_are_always_shown_whatever_happened() {
    let store = Store::default();
    // an answered request, an HTTPS tunnel, one still waiting, and one that failed
    store.add(Exchange { request_headers: vec![("X-Asked".into(), "yes".into())], version: "HTTP/1.1".into(), reason: "OK".into(), ..exchange("GET", "ok.test", "/a", 200) });
    store.add(Exchange { method: "CONNECT".into(), host: "tun.test".into(), port: 443, tunnel: true, status: Some(200), reason: "Connection Established".into(), request_headers: vec![("Proxy-Connection".into(), "keep-alive".into())], ..Default::default() });
    store.add(Exchange { method: "GET".into(), host: "slow.test".into(), path: "/".into(), open: true, ..Default::default() });
    store.add(Exchange { method: "GET".into(), host: "down.test".into(), path: "/".into(), error: Some("refused".into()), ..Default::default() });
    let mut h = harness(store);
    let mut texts = Vec::new();
    for id in 1..=4 {
        // a click on the row: the pane beside the list shows it
        h.state_mut().selected = Some(id);
        h.step();
        h.step();
        texts.push(id);
        h.get_by_label("REQUEST");
        h.get_by_label("RESPONSE");
        match id {
            1 => {
                h.get_by_label_contains("GET /a HTTP/1.1");
                h.get_by_label_contains("HTTP/1.1 200 OK");
                h.get_by_label("X-Asked");
                h.get_by_label("Content-Type");
            }
            2 => {
                h.get_by_label_contains("CONNECT tun.test:443");
                h.get_by_label_contains("200 Connection Established");
                h.get_by_label("Proxy-Connection");
            }
            3 => {
                h.get_by_label_contains("Waiting for the response");
            }
            _ => {
                h.get_by_label_contains("No response: it failed first");
            }
        }
    }
    assert_eq!(texts.len(), 4);
}

#[test]
fn the_messages_of_a_websocket_are_listed_in_the_detail() {
    use crate::exchange::WsFrame;
    let store = Store::default();
    store.add(Exchange {
        status: Some(101),
        response_headers: vec![("Upgrade".into(), "websocket".into())],
        frames: vec![
            WsFrame { up: true, opcode: 1, data: b"{\"sub\":1}".to_vec(), len: 9 },
            WsFrame { up: false, opcode: 2, data: vec![0, 1, 2], len: 3 },
            WsFrame { up: false, opcode: 9, data: vec![], len: 0 },
        ],
        ..exchange("GET", "live.test", "/ws", 101)
    });
    let mut h = harness(store);
    h.state_mut().selected = Some(1);
    h.step();
    h.step();
    h.get_by_label_contains("MESSAGES (3)");
    h.get_by_label("{\"sub\":1}");
    h.get_by_label("3 bytes");
    h.get_by_label("ping");
}

/// A "browser" that writes down the arguments it was started with
fn fake_browser(dir: &std::path::Path) -> (crate::browser::Browser, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let (exe, out) = (dir.join("fake-chrome"), dir.join("args.txt"));
    std::fs::write(&exe, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", out.display())).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    (crate::browser::Browser { name: "Chrome", exe, family: crate::browser::Family::Chromium }, out)
}

#[test]
fn the_rocket_opens_a_browser_that_goes_through_the_running_proxy() {
    let dir = std::env::temp_dir().join(format!("aetherpost-rocket-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (browser, out) = fake_browser(&dir);
    let mut h = harness(Store::default());
    h.state_mut().browsers = vec![browser];
    h.run();
    h.get_by_label("Start").click();
    h.step();
    h.step();
    assert!(h.state().running());
    h.get_by_label("Open a browser").click();
    h.step();
    for _ in 0..100 {
        if out.is_file() && std::fs::metadata(&out).map(|m| m.len() > 0).unwrap_or(false) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let args = std::fs::read_to_string(&out).expect("the browser was not started");
    assert!(args.contains("--proxy-server=127.0.0.1:"), "{args}");
    assert!(args.contains("--user-data-dir=") && args.contains("--proxy-bypass-list=<-loopback>"), "{args}");
    assert_eq!(h.state().config.browser.as_deref(), Some("Chrome"));
    std::fs::remove_dir_all(&dir).unwrap();
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("aetherpost-profiles-{}", std::process::id())));
}

#[test]
fn the_rocket_says_so_when_there_is_nothing_to_open_or_nothing_listening() {
    let mut h = harness(Store::default());
    h.state_mut().browsers = Vec::new();
    h.run();
    h.get_by_label("Open a browser").click();
    h.step();
    h.get_by_label_contains("No browser was found");

    let dir = std::env::temp_dir().join(format!("aetherpost-rocket2-{}", std::process::id()));
    let (browser, out) = fake_browser(&dir);
    h.state_mut().browsers = vec![browser];
    // the capture is not running: nothing is started, and the reason is shown
    h.get_by_label("Open a browser").click();
    h.step();
    h.get_by_label_contains("not running");
    assert!(!out.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_taken_port_means_another_one_not_a_dead_end() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let mut h = harness(Store::default());
    h.state_mut().listen = format!("127.0.0.1:{port}");
    h.run();
    h.get_by_label("Start").click();
    h.step();
    h.step();
    assert!(h.state().running());
    assert_ne!(h.state().listen, format!("127.0.0.1:{port}"));
    h.get_by_label_contains("was taken: listening on");
}

#[test]
fn the_menu_leads_to_the_settings_and_the_mock_server() {
    let mut h = harness(Store::default());
    h.run();
    h.get_by_label("☰").click();
    h.step();
    h.step();
    h.get_by_label_contains("Mock server");
    h.get_by_label("Settings…").click();
    for _ in 0..6 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.step();
    }
    assert!(h.state().settings_open, "the menu entry did not open the settings");
    for entry in ["Listen on", "Open HTTPS traffic", "Which hosts…", "Trust in browsers", "Make a new certificate", "Copy the path", "The Browser button opens"] {
        assert!(h.get_all_by_label_contains(entry).next().is_some(), "{entry}");
    }
    h.get_by_label_contains("Trust on this computer");
}

#[test]
fn the_listen_address_is_changed_in_the_settings() {
    let mut h = harness(Store::default());
    h.run();
    h.get_by_label("Start").click();
    h.step();
    h.step();
    let first = h.state().listen.clone();
    h.state_mut().settings_open = true;
    h.step();
    h.step();
    h.get_by_label("Apply").click();
    h.step();
    h.step();
    // "127.0.0.1:<port>" asked for again: it is listening, at the address it was given
    assert!(h.state().running());
    assert_eq!(h.state().listen.split(':').next(), first.split(':').next());
}

#[test]
fn a_launched_browser_gets_a_chip_that_closes_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("aetherpost-chip-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // a "browser" that stays open until it is asked to quit
    let exe = dir.join("sleepy-chrome");
    std::fs::write(&exe, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut h = harness(Store::default());
    h.state_mut().browsers = vec![crate::browser::Browser { name: "Chrome", exe, family: crate::browser::Family::Chromium }];
    h.run();
    h.get_by_label("Start").click();
    h.step();
    h.step();
    h.get_by_label("Open a browser").click();
    h.step();
    h.step();
    h.get_by_label("Close Chrome");
    assert_eq!(h.state().launched.len(), 1);
    h.get_by_label("Close Chrome").click();
    // it quits, and the chip goes
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.step();
        if h.state().launched.is_empty() {
            break;
        }
    }
    assert!(h.state().launched.is_empty(), "the browser was not closed");
    std::fs::remove_dir_all(&dir).unwrap();
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("aetherpost-profiles-{}", std::process::id())));
}

fn pane_with(response_body: Vec<u8>, content_type: &str, path: &str) -> Harness<'static, App> {
    let store = Store::default();
    store.add(Exchange { response_headers: vec![("Content-Type".into(), content_type.into())], response_body, ..exchange("GET", "body.test", path, 200) });
    let mut h = harness(store);
    h.state_mut().selected = Some(1);
    h.step();
    h.step();
    h
}

#[test]
fn a_body_can_be_seen_as_hex_and_searched() {
    let body = b"{\"name\":\"one\",\"other\":\"two\"}".to_vec();
    let mut h = pane_with(body, "application/json", "/data");
    // text first, with the JSON laid out
    h.get_all_by_label_contains("\"name\": \"one\"").next().unwrap();
    h.get_by_label("Hex").click();
    h.step();
    h.step();
    h.get_all_by_label_contains("00000000  7b 22 6e 61 6d 65").next().unwrap();
    h.get_by_label("Text").click();
    h.step();
    h.step();
    // the filter of the list is the first text box, the search of the body the last
    let boxes: Vec<_> = h.get_all_by_role(egui::accesskit::Role::TextInput).collect();
    boxes.last().unwrap().click();
    h.step();
    h.get_all_by_role(egui::accesskit::Role::TextInput).last().unwrap().type_text("OTHER");
    h.step();
    h.step();
    h.get_by_label("1 line with it");
}

#[test]
fn a_picture_is_drawn_and_a_body_is_saved_without_overwriting() {
    let png: Vec<u8> = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0x60, 0xf8, 0x5f, 0x0f, 0x00, 0x02, 0x87, 0x01, 0x80, 0xeb, 0x47, 0xba, 0x92, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82];
    let dir = std::env::temp_dir().join(format!("aetherpost-gui-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // only this test reads the variable
    unsafe { std::env::set_var("AETHERPOST_DOWNLOADS", &dir) };
    let mut h = pane_with(png.clone(), "image/png", "/img/dot");
    h.get_by_label("1 × 1 pixels");
    h.get_by_label("Save").click();
    h.step();
    h.step();
    h.get_by_label("Save").click();
    h.step();
    h.step();
    assert_eq!(std::fs::read(dir.join("dot.png")).unwrap(), png);
    assert_eq!(std::fs::read(dir.join("dot-1.png")).unwrap(), png);
    h.get_all_by_label_contains("Saved ").next().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn xml_is_laid_out_and_a_page_offers_a_preview() {
    let h = pane_with(b"<a><b>one</b></a>".to_vec(), "application/xml", "/feed");
    h.get_all_by_label_contains("  <b>one</b>").next().unwrap();
    assert!(h.query_by_label("Preview").is_none());
    let h = pane_with(b"<h1>Hi</h1>".to_vec(), "text/html", "/page");
    h.get_by_label("Preview");
}

#[test]
fn protobuf_is_read_by_field_number() {
    let body = vec![0x08, 0x96, 0x01, 0x12, 0x07, b't', b'e', b's', b't', b'i', b'n', b'g'];
    let mut h = pane_with(body, "application/x-protobuf", "/rpc");
    h.get_all_by_label_contains("1: 150").next().unwrap();
    h.get_by_label("Protobuf");
    h.get_by_label("Hex").click();
    h.step();
    h.step();
    h.get_all_by_label_contains("00000000  08 96 01").next().unwrap();
}

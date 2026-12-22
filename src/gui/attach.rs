//! The window as a client of the background part: it keeps a copy of the list of exchanges that
//! the daemon has, and sends the daemon the start, stop, clear and HTTPS commands.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::egui;
use crate::daemon::call;
use crate::exchange::{Exchange, Store};

/// Ids made in the window, for what it sends itself, start here: far from the daemon's
const LOCAL_IDS: u64 = 1 << 40;

pub struct Attach {
    path: PathBuf,
    status: Arc<Mutex<Value>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Attach {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Attach {
    /// Attaches if a daemon answers at the path; the copy of its list is kept in `store`
    pub fn connect(path: PathBuf, store: Store, ctx: egui::Context) -> Option<Attach> {
        call(&path, &json!({"cmd": "ping"})).ok().filter(|a| a["ok"] == true)?;
        store.start_ids_at(LOCAL_IDS);
        let (status, stop) = (Arc::new(Mutex::new(Value::Null)), Arc::new(AtomicBool::new(false)));
        let (s, st, p) = (status.clone(), stop.clone(), path.clone());
        std::thread::spawn(move || {
            let (mut version, mut epoch) = (0u64, 0u64);
            while !st.load(Ordering::SeqCst) {
                let mut changed = false;
                match call(&p, &json!({"cmd": "changes", "since": version, "epoch": epoch})) {
                    Ok(a) if a["ok"] == true => {
                        if a["reset"] == true {
                            store.reset_to(a["epoch"].as_u64().unwrap_or(0));
                            changed = true;
                        }
                        for e in a["exchanges"].as_array().into_iter().flatten().filter_map(Exchange::from_json) {
                            store.put(e);
                            changed = true;
                        }
                        version = a["version"].as_u64().unwrap_or(version);
                        epoch = a["epoch"].as_u64().unwrap_or(epoch);
                    }
                    // the daemon is gone for now: the list stays as it was, and it is tried again
                    _ => {}
                }
                let now = call(&p, &json!({"cmd": "status"})).ok().filter(|a| a["ok"] == true).unwrap_or(Value::Null);
                if let Ok(mut old) = s.lock() {
                    if *old != now {
                        *old = now;
                        changed = true;
                    }
                }
                if changed {
                    ctx.request_repaint();
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        Some(Attach { path, status, stop })
    }

    pub fn command(&self, request: &Value) -> Result<Value, String> {
        let answer = call(&self.path, request).map_err(|_| "The background part is not answering".to_string())?;
        if answer["ok"] == true { Ok(answer) } else { Err(answer["error"].as_str().unwrap_or("that did not work").to_string()) }
    }

    pub fn status(&self) -> Value {
        self.status.lock().map(|s| s.clone()).unwrap_or(Value::Null)
    }

    pub fn running(&self) -> bool {
        self.status()["running"] == true
    }

    pub fn reachable(&self) -> bool {
        !self.status().is_null()
    }

    pub fn listen(&self) -> String {
        self.status()["listen"].as_str().unwrap_or("").to_string()
    }

    pub fn paused(&self) -> bool {
        self.status()["paused"] == true
    }

    pub fn https(&self) -> bool {
        self.status()["https"] == true
    }
}

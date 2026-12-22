//! Opens a browser that already goes through the proxy, with a profile of its own, so that the
//! user's own browser is left as it is.
//!
//! A Chromium browser is also told to accept the authority of Aetherpost (by the hash of its
//! public key), so nothing has to be installed as trusted. Firefox keeps its own list of
//! authorities: it gets the proxy, and the certificate still has to be imported in it.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Chromium,
    Firefox,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browser {
    pub name: &'static str,
    pub exe: PathBuf,
    pub family: Family,
}

/// Programs to look for, in the order to prefer them
const KNOWN: &[(&str, &str, Family)] = &[
    ("Chrome", "google-chrome-stable", Family::Chromium),
    ("Chrome", "google-chrome", Family::Chromium),
    ("Chromium", "chromium", Family::Chromium),
    ("Chromium", "chromium-browser", Family::Chromium),
    ("Brave", "brave-browser", Family::Chromium),
    ("Brave", "brave", Family::Chromium),
    ("Edge", "microsoft-edge-stable", Family::Chromium),
    ("Edge", "microsoft-edge", Family::Chromium),
    ("Vivaldi", "vivaldi", Family::Chromium),
    ("Vivaldi", "vivaldi-stable", Family::Chromium),
    ("Opera", "opera", Family::Chromium),
    ("Firefox", "firefox", Family::Firefox),
    ("Firefox", "firefox-esr", Family::Firefox),
];

/// What is installed, found on the PATH, one for each name
pub fn installed() -> Vec<Browser> {
    installed_in(&std::env::var_os("PATH").unwrap_or_default())
}

pub fn installed_in(path: &std::ffi::OsStr) -> Vec<Browser> {
    let dirs: Vec<PathBuf> = std::env::split_paths(path).collect();
    let mut found: Vec<Browser> = Vec::new();
    for &(name, program, family) in KNOWN {
        if found.iter().any(|b| b.name == name) {
            continue;
        }
        if let Some(exe) = dirs.iter().map(|d| d.join(program)).find(|p| is_program(p)) {
            found.push(Browser { name, exe, family });
        }
    }
    found
}

fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

pub fn chromium_args(profile: &Path, proxy: &str, spki: Option<&str>) -> Vec<String> {
    let mut args = vec![
        format!("--user-data-dir={}", profile.display()),
        format!("--proxy-server={proxy}"),
        // even the traffic to this computer goes through it
        "--proxy-bypass-list=<-loopback>".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        // hides the bar about the flag below: this profile is for looking at traffic
        "--test-type".to_string(),
    ];
    if let Some(hash) = spki {
        args.push(format!("--ignore-certificate-errors-spki-list={hash}"));
    }
    args
}

fn firefox_prefs(proxy: &str) -> String {
    let (host, port) = proxy.rsplit_once(':').unwrap_or((proxy, "8080"));
    let mut text = String::new();
    for (key, value) in [
        ("network.proxy.type", "1".to_string()),
        ("network.proxy.http", format!("\"{host}\"")),
        ("network.proxy.http_port", port.to_string()),
        ("network.proxy.ssl", format!("\"{host}\"")),
        ("network.proxy.ssl_port", port.to_string()),
        ("network.proxy.no_proxies_on", "\"\"".to_string()),
        ("network.proxy.allow_hijacking_localhost", "true".to_string()),
        ("browser.shell.checkDefaultBrowser", "false".to_string()),
    ] {
        text.push_str(&format!("user_pref(\"{key}\", {value});\n"));
    }
    text
}

/// Starts the browser, which goes on running without us. `spki` is the hash of the public key of
/// the authority (see `Ca::spki_hash`). Returns a line to tell the user, if there is one.
pub fn launch(browser: &Browser, proxy: &str, spki: Option<&str>, pem: Option<&Path>, profiles: &Path) -> io::Result<(std::process::Child, Option<String>)> {
    let profile = profiles.join(browser.name.to_ascii_lowercase());
    std::fs::create_dir_all(&profile)?;
    let mut command = Command::new(&browser.exe);
    let note = match browser.family {
        Family::Chromium => {
            command.args(chromium_args(&profile, proxy, spki));
            None
        }
        Family::Firefox => {
            std::fs::write(profile.join("user.js"), firefox_prefs(proxy))?;
            command.arg("-no-remote").arg("-profile").arg(&profile);
            // Firefox keeps its own list of authorities: put ours in the profile it is given
            match (pem, crate::trust::certutil()) {
                (None, _) => None,
                (Some(pem), Some(tool)) => crate::trust::add_to(&tool, &profile, pem).err().map(|e| format!("Firefox will not read HTTPS: {e}")),
                (Some(_), None) => Some("Firefox will not read HTTPS until certutil is installed (libnss3-tools): it keeps its own list of authorities.".to_string()),
            }
        }
    };
    use std::os::unix::process::CommandExt;
    let child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn()?;
    Ok((child, note))
}

/// Asks the browser, and all it started, to quit: it was made the head of its own group
pub fn close(child: &std::process::Child) {
    let _ = Command::new("kill").args(["-TERM", "--", &format!("-{}", child.id())]).status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn finds_what_is_on_the_path_once_for_each_name() {
        let dir = std::env::temp_dir().join(format!("aetherpost-browsers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["google-chrome", "google-chrome-stable", "firefox", "notabrowser"] {
            let file = dir.join(name);
            std::fs::write(&file, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // present but not runnable
        std::fs::write(dir.join("chromium"), "x").unwrap();
        let found = installed_in(dir.as_os_str());
        let names: Vec<_> = found.iter().map(|b| b.name).collect();
        assert_eq!(names, ["Chrome", "Firefox"]);
        assert!(found[0].exe.ends_with("google-chrome-stable"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn chromium_gets_the_proxy_and_trust() {
        let args = chromium_args(Path::new("/p"), "127.0.0.1:8080", Some("abc="));
        assert!(args.contains(&"--proxy-server=127.0.0.1:8080".to_string()));
        assert!(args.contains(&"--ignore-certificate-errors-spki-list=abc=".to_string()));
        assert!(args.contains(&"--user-data-dir=/p".to_string()));
        assert!(!chromium_args(Path::new("/p"), "x:1", None).iter().any(|a| a.contains("spki")));
        assert!(firefox_prefs("127.0.0.1:8080").contains("network.proxy.ssl_port\", 8080"));
    }

    #[test]
    fn firefox_gets_the_authority_in_its_own_profile() {
        if crate::trust::certutil().is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("aetherpost-firefox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("firefox");
        std::fs::write(&exe, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ca = crate::tls::Ca::load_or_create(&dir.join("ca")).unwrap();
        let _ = ca;
        let browser = Browser { name: "Firefox", exe, family: Family::Firefox };
        let (child, note) = launch(&browser, "127.0.0.1:8080", None, Some(&dir.join("ca/ca.pem")), &dir.join("profiles")).unwrap();
        close(&child);
        assert_eq!(note, None);
        let listed = Command::new(crate::trust::certutil().unwrap()).args(["-L", "-d", &format!("sql:{}", dir.join("profiles/firefox").display())]).output().unwrap();
        assert!(String::from_utf8_lossy(&listed.stdout).contains("Aetherpost Root CA"));
        assert!(dir.join("profiles/firefox/user.js").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

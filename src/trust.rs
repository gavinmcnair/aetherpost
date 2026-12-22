//! Asking the computer to trust the Aetherpost authority.
//!
//! Chrome, Chromium, Brave and Edge on Linux read the user's NSS database (`~/.pki/nssdb`), and
//! Firefox one for each profile: both are filled with `certutil` (package `libnss3-tools`), which
//! needs no password. The programs that use the system's list (curl, Python, ...) need the
//! certificate in the system store, which asks for the password through polkit.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The name the certificate has in those databases
pub const NICKNAME: &str = "Aetherpost Root CA";

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Where `certutil` is, if it is installed
pub fn certutil() -> Option<PathBuf> {
    which("certutil", &["/usr/bin", "/usr/local/bin", "/bin"])
}

fn which(program: &str, extra: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(extra.iter().map(PathBuf::from))
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

/// The databases of the browsers: the shared one, and each Firefox profile
pub fn databases() -> Vec<PathBuf> {
    let Some(home) = home() else { return Vec::new() };
    let mut found = vec![home.join(".pki/nssdb")];
    for base in [home.join(".mozilla/firefox"), home.join("snap/firefox/common/.mozilla/firefox")] {
        if let Ok(entries) = std::fs::read_dir(base) {
            found.extend(entries.flatten().map(|e| e.path()).filter(|p| p.join("cert9.db").is_file()));
        }
    }
    found
}

fn db_arg(dir: &Path) -> String {
    format!("sql:{}", dir.display())
}

/// Is the authority in the database the browsers share (Chrome, Chromium, Brave, Edge)?
pub fn trusted_in_browsers() -> bool {
    let (Some(tool), Some(home)) = (certutil(), home()) else { return false };
    Command::new(tool)
        .args(["-L", "-d", &db_arg(&home.join(".pki/nssdb")), "-n", NICKNAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Puts the certificate in the databases of the browsers. Says what was done.
pub fn trust_in_browsers(pem: &Path) -> Result<String, String> {
    let tool = certutil().ok_or("certutil is not installed: it comes with the package libnss3-tools (sudo apt install libnss3-tools)")?;
    let mut done = 0;
    for dir in databases() {
        add_to(&tool, &dir, pem)?;
        done += 1;
    }
    Ok(format!("Trusted in {done} browser database{}. Restart the browser.", if done == 1 { "" } else { "s" }))
}

/// Puts the certificate in one database, making the database if it is not there yet
pub fn add_to(tool: &Path, dir: &Path, pem: &Path) -> Result<(), String> {
    if !dir.join("cert9.db").is_file() {
        // the database does not exist until a browser makes it: make it, with no password
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let made = Command::new(tool).args(["-N", "-d", &db_arg(dir), "--empty-password"]).output().map_err(|e| e.to_string())?;
        if !made.status.success() {
            return Err(format!("The browser database could not be made: {}", String::from_utf8_lossy(&made.stderr).trim()));
        }
    }
    // an older certificate of the same name goes first
    let _ = Command::new(tool).args(["-D", "-d", &db_arg(dir), "-n", NICKNAME]).output();
    let added = Command::new(tool).args(["-A", "-d", &db_arg(dir), "-n", NICKNAME, "-t", "C,,", "-i"]).arg(pem).output().map_err(|e| e.to_string())?;
    if !added.status.success() {
        return Err(format!("{}: {}", dir.display(), String::from_utf8_lossy(&added.stderr).trim()));
    }
    Ok(())
}

/// The script for the system store, for polkit to run as root: Debian and the like, or Fedora and the like
pub fn system_script(pem: &Path) -> Option<String> {
    let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    if let Some(tool) = which("update-ca-certificates", &["/usr/sbin", "/sbin"]) {
        return Some(format!("cp {} /usr/local/share/ca-certificates/aetherpost.crt && {}", q(pem), tool.display()));
    }
    which("update-ca-trust", &["/usr/sbin", "/sbin"]).map(|tool| format!("cp {} /etc/pki/ca-trust/source/anchors/aetherpost.pem && {}", q(pem), tool.display()))
}

/// Puts the certificate in the system store, asking for the password. Waits for the answer.
pub fn trust_on_computer(pem: &Path) -> Result<String, String> {
    let script = system_script(pem).ok_or("This computer has no update-ca-certificates or update-ca-trust")?;
    let pkexec = which("pkexec", &["/usr/bin"]).ok_or("pkexec is not installed, so the password cannot be asked for")?;
    let out = Command::new(pkexec).args(["sh", "-c", &script]).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok("Trusted on this computer (the programs that use the system's list).".into())
    } else {
        Err(format!("Not added to the system store: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_quotes_the_path() {
        // whichever of the two tools this computer has, the path is one quoted word
        if let Some(script) = system_script(Path::new("/home/o'neil/ca.pem")) {
            assert!(script.starts_with("cp '/home/o'\\''neil/ca.pem' /"), "{script}");
        }
    }
}

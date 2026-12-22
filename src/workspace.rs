//! Collections as plain files: a folder for each collection, a TOML file for each request,
//! environments in `environments/`. Made to be kept in git. Secret values are not in the files:
//! they are in `secrets.toml` in the settings folder (mode 0600).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::request::Request;

const ENVIRONMENTS: &str = "environments";

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Folder { name: String, path: PathBuf, children: Vec<Node> },
    Request { name: String, path: PathBuf, method: String },
}

impl Node {
    pub fn path(&self) -> &Path {
        match self {
            Node::Folder { path, .. } | Node::Request { path, .. } => path,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Environment {
    pub variables: BTreeMap<String, String>,
    /// Names of the variables whose values are kept out of the files
    pub secrets: Vec<String>,
}

pub struct Workspace {
    pub root: PathBuf,
    secrets: PathBuf,
}

/// A name made fit for a file name
pub fn slug(name: &str) -> String {
    let s: String = name.trim().chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') && c != '/' { c } else { '-' }).collect();
    let s = s.trim_matches(['.', ' ', '-']).to_string();
    if s.is_empty() { "untitled".into() } else { s }
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

impl Workspace {
    pub fn open(root: PathBuf, secrets: PathBuf) -> Workspace {
        Workspace { root, secrets }
    }

    /// The default place: `~/Documents/Aetherpost`, with secrets in the settings folder
    pub fn user(configured: Option<&str>) -> Workspace {
        let root = configured.map(PathBuf::from).unwrap_or_else(|| {
            std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Documents").join("Aetherpost")
        });
        Workspace::open(root, crate::config::dir().join("secrets.toml"))
    }

    /// The collections, with their folders and requests, in name order
    pub fn tree(&self) -> Vec<Node> {
        self.read_dir(&self.root, true)
    }

    fn read_dir(&self, dir: &Path, top: bool) -> Vec<Node> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
        let mut nodes = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                if top && file == ENVIRONMENTS {
                    continue;
                }
                nodes.push(Node::Folder { name: file, children: self.read_dir(&path, false), path });
            } else if path.extension().is_some_and(|e| e == "toml") && !top {
                if let Ok(request) = self.load_request(&path) {
                    let name = if request.name.is_empty() { path.file_stem().unwrap_or_default().to_string_lossy().into_owned() } else { request.name };
                    nodes.push(Node::Request { name, method: request.method, path });
                }
            }
        }
        // folders first, then by name
        // by file name: an imported collection keeps its order through a number in the name
        nodes.sort_by_key(|n| (matches!(n, Node::Request { .. }), n.path().file_name().map(|f| f.to_string_lossy().to_lowercase())));
        nodes
    }

    pub fn load_request(&self, path: &Path) -> io::Result<Request> {
        toml::from_str(&std::fs::read_to_string(path)?).map_err(other)
    }

    /// Writes the request; to a file of its own in the folder if it has no path yet
    pub fn save_request(&self, dir: &Path, path: Option<&Path>, request: &Request) -> io::Result<PathBuf> {
        let wanted = dir.join(format!("{}.toml", slug(&request.name)));
        let target = match path {
            Some(p) if p.parent() == Some(dir) && p.file_stem().map(|s| strip_order(&s.to_string_lossy()).to_string()) == wanted.file_stem().map(|s| s.to_string_lossy().into_owned()) => p.to_path_buf(),
            _ => unique(wanted),
        };
        std::fs::create_dir_all(target.parent().unwrap_or(&self.root))?;
        std::fs::write(&target, toml::to_string_pretty(request).map_err(other)?)?;
        if let Some(old) = path.filter(|old| *old != target) {
            let _ = std::fs::remove_file(old);
        }
        Ok(target)
    }

    pub fn new_folder(&self, parent: &Path, name: &str) -> io::Result<PathBuf> {
        let path = unique(parent.join(slug(name)));
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }

    /// Writes an imported folder with its folders below `parent`. Requests keep their order
    /// through a number in the file name. Returns the folder made.
    pub fn import(&self, parent: &Path, folder: &crate::import::Folder) -> io::Result<PathBuf> {
        let dir = unique(parent.join(slug(&folder.name)));
        std::fs::create_dir_all(&dir)?;
        let numbered = folder.requests.len() > 1;
        for (i, request) in folder.requests.iter().enumerate() {
            let file = if numbered { format!("{:03} {}.toml", i + 1, slug(&request.name)) } else { format!("{}.toml", slug(&request.name)) };
            let target = unique(dir.join(file));
            std::fs::write(target, toml::to_string_pretty(request).map_err(other)?)?;
        }
        for sub in &folder.folders {
            self.import(&dir, sub)?;
        }
        Ok(dir)
    }

    pub fn delete(&self, path: &Path) -> io::Result<()> {
        // only inside the workspace
        if !path.starts_with(&self.root) || path == self.root {
            return Err(other("that is not in the workspace"));
        }
        if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
    }

    pub fn environments(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join(ENVIRONMENTS))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|_| e.path().extension().is_some_and(|x| x == "toml")))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    fn secret_values(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        std::fs::read_to_string(&self.secrets).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    /// The environment, with its secret values put back
    pub fn load_environment(&self, name: &str) -> io::Result<Environment> {
        let mut env: Environment = toml::from_str(&std::fs::read_to_string(self.root.join(ENVIRONMENTS).join(format!("{}.toml", slug(name))))?).map_err(other)?;
        if let Some(values) = self.secret_values().get(name) {
            for secret in &env.secrets {
                if let Some(v) = values.get(secret) {
                    env.variables.insert(secret.clone(), v.clone());
                }
            }
        }
        Ok(env)
    }

    /// Writes the environment; the values of its secrets go to the secrets file instead
    pub fn save_environment(&self, name: &str, env: &Environment) -> io::Result<()> {
        let mut public = env.clone();
        let mut all = self.secret_values();
        let mine = all.entry(name.to_string()).or_default();
        mine.clear();
        for secret in &env.secrets {
            if let Some(v) = public.variables.remove(secret) {
                mine.insert(secret.clone(), v);
            }
        }
        if mine.is_empty() {
            all.remove(name);
        }
        let dir = self.root.join(ENVIRONMENTS);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{}.toml", slug(name))), toml::to_string_pretty(&public).map_err(other)?)?;
        if let Some(parent) = self.secrets.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_private(&self.secrets, &toml::to_string_pretty(&all).map_err(other)?)
    }

    pub fn delete_environment(&self, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.root.join(ENVIRONMENTS).join(format!("{}.toml", slug(name))))?;
        let mut all = self.secret_values();
        if all.remove(name).is_some() {
            write_private(&self.secrets, &toml::to_string_pretty(&all).map_err(other)?)?;
        }
        Ok(())
    }
}

impl Node {
    pub fn name(&self) -> &str {
        match self {
            Node::Folder { name, .. } | Node::Request { name, .. } => name,
        }
    }
}

fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?.write_all(text.as_bytes())
}

/// A file name without the number that keeps an imported order ("003 Login" is "Login")
fn strip_order(stem: &str) -> &str {
    match stem.split_once(' ') {
        Some((n, rest)) if n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => stem,
    }
}

/// The path, or one like it that does not exist yet ("name 2.toml")
fn unique(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let (stem, ext) = (path.file_stem().unwrap_or_default().to_string_lossy().into_owned(), path.extension().map(|e| e.to_string_lossy().into_owned()));
    (2..)
        .map(|n| path.with_file_name(match &ext { Some(e) => format!("{stem} {n}.{e}"), None => format!("{stem} {n}") }))
        .find(|p| !p.exists())
        .expect("there is a free name")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::{Auth, Header};

    fn workspace(name: &str) -> Workspace {
        let dir = std::env::temp_dir().join(format!("aetherpost-ws-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Workspace::open(dir.join("ws"), dir.join("cfg").join("secrets.toml"))
    }

    #[test]
    fn requests_round_trip_and_show_in_the_tree() {
        let ws = workspace("tree");
        let request = Request {
            name: "List users".into(),
            url: "{{base}}/users".into(),
            headers: vec![Header { name: "Accept".into(), value: "application/json".into(), enabled: true }],
            body: "line one\nline \"two\"".into(),
            auth: Auth::Bearer { token: "{{token}}".into() },
            ..Default::default()
        };
        let dir = ws.root.join("Demo");
        let path = ws.save_request(&dir, None, &request).unwrap();
        assert_eq!(path, dir.join("List users.toml"));
        assert_eq!(ws.load_request(&path).unwrap(), request);
        let folder = ws.new_folder(&dir, "Admin").unwrap();
        ws.save_request(&folder, None, &Request { name: "Ban".into(), method: "POST".into(), ..Default::default() }).unwrap();
        let tree = ws.tree();
        let Node::Folder { name, children, .. } = &tree[0] else { panic!("{tree:?}") };
        assert_eq!(name, "Demo");
        assert_eq!(children.iter().map(Node::name).collect::<Vec<_>>(), ["Admin", "List users"]);
        // a name that is taken gets a number, and renaming moves the file
        let second = ws.save_request(&dir, None, &request).unwrap();
        assert_eq!(second, dir.join("List users 2.toml"));
        let renamed = ws.save_request(&dir, Some(&second), &Request { name: "Other".into(), ..request.clone() }).unwrap();
        assert!(renamed.ends_with("Other.toml") && !second.exists());
        ws.delete(&renamed).unwrap();
        assert!(ws.delete(Path::new("/etc/passwd")).is_err());
        let _ = std::fs::remove_dir_all(ws.root.parent().unwrap());
    }

    #[test]
    fn secrets_stay_out_of_the_files() {
        let ws = workspace("secrets");
        let mut env = Environment::default();
        env.variables.insert("base".into(), "https://x.test".into());
        env.variables.insert("token".into(), "hunter2".into());
        env.secrets.push("token".into());
        ws.save_environment("Staging", &env).unwrap();
        let file = std::fs::read_to_string(ws.root.join("environments/Staging.toml")).unwrap();
        assert!(file.contains("https://x.test") && !file.contains("hunter2"), "{file}");
        assert_eq!(ws.environments(), ["Staging"]);
        assert_eq!(ws.load_environment("Staging").unwrap(), env);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&ws.secrets).unwrap().permissions().mode() & 0o777, 0o600);
        // environments are not collections
        assert!(ws.tree().is_empty());
        ws.delete_environment("Staging").unwrap();
        assert!(ws.environments().is_empty());
        assert!(!std::fs::read_to_string(&ws.secrets).unwrap().contains("hunter2"));
        let _ = std::fs::remove_dir_all(ws.root.parent().unwrap());
    }
}

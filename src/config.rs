//! Settings, kept in `~/.config/aetherpost/config.toml`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::tls::Policy;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Where the proxy listens
    pub listen: String,
    pub https: Policy,
    /// Set once the user has decided about HTTPS; until then it is open, so that it all just works
    pub https_chosen: bool,
    /// The folder of collections; `~/Documents/Aetherpost` when not set
    pub workspace: Option<String>,
    /// The environment that was selected last
    pub environment: Option<String>,
    /// The browser the rocket opens, by name
    pub browser: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { listen: "127.0.0.1:8080".into(), https: Policy::default(), https_chosen: false, workspace: None, environment: None, browser: None }
    }
}

/// `~/.config/aetherpost`
pub fn dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("aetherpost")
}

pub fn ca_dir() -> PathBuf {
    dir().join("ca")
}

impl Config {
    pub fn load() -> Config {
        let mut config: Config = std::fs::read_to_string(dir().join("config.toml")).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        if !config.https_chosen {
            config.https.enabled = true;
        }
        config
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(dir())?;
        std::fs::write(dir().join("config.toml"), toml::to_string_pretty(self).map_err(std::io::Error::other)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let mut config = Config::default();
        config.https.enabled = true;
        config.https.exclude = vec!["bank.example".into()];
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
        // missing keys take their defaults
        assert_eq!(toml::from_str::<Config>("listen = \"0.0.0.0:9\"").unwrap().https, Policy::default());
    }
}

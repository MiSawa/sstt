use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct Http {
    pub base_url: String,
    pub model: String,
    pub language: String,
    pub api_key_file: Option<PathBuf>,
}

impl Default for Http {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8080/v1".into(),
            model: "whisper-1".into(),
            language: "ja".into(),
            api_key_file: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    #[serde(default = "default_command")]
    pub command: String,
    pub model: PathBuf,
    #[serde(default)]
    pub options: Map<String, Value>,
    #[serde(default)]
    pub load: Load,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Load {
    #[default]
    Startup,
    FirstUse,
}

fn default_idle_timeout_secs() -> u64 {
    600
}

fn default_command() -> String {
    "speech".into()
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Stt {
    Worker(Worker),
    Http(Http),
}

impl Default for Stt {
    fn default() -> Self {
        Self::Http(Http::default())
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(default)]
pub struct Recording {
    pub max_seconds: f64,
    pub silence_seconds: f64,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            max_seconds: 120.0,
            silence_seconds: 15.0,
        }
    }
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub stt: Stt,
    pub recording: Recording,
}

pub fn parse(text: &str) -> Result<Config> {
    Ok(toml::from_str(text)?)
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_default();
    base.join("sstt/config.toml")
}

/// A missing file means the defaults.
pub fn load(path: &Path) -> Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_section_overrides_and_missing_keys_keep_defaults() {
        let config = parse(
            "[stt]\ntype = \"http\"\nbase_url = \"https://api.example/v1\"\napi_key_file = \"/run/key\"\n",
        )
        .unwrap();
        let Stt::Http(http) = config.stt else {
            panic!("{:?}", config.stt)
        };
        assert_eq!(http.base_url, "https://api.example/v1");
        assert_eq!(http.api_key_file, Some("/run/key".into()));
        assert_eq!(http.language, "ja");
    }

    #[test]
    fn worker_section_takes_the_model_file_and_options() {
        let config = parse(
            "[stt]\ntype = \"worker\"\nmodel = \"/m/haas.gguf\"\n[stt.options]\nlanguage = \"ja\"\nkeywords = \"Haas=ハース\"\n",
        )
        .unwrap();
        let Stt::Worker(worker) = config.stt else {
            panic!("{:?}", config.stt)
        };
        assert_eq!(worker.command, "speech");
        assert_eq!(worker.model, PathBuf::from("/m/haas.gguf"));
        assert_eq!(worker.options["language"], "ja");
        assert_eq!(worker.options["keywords"], "Haas=ハース");
        assert_eq!(worker.load, Load::Startup);
        assert_eq!(worker.idle_timeout_secs, 600);
    }

    #[test]
    fn the_load_time_and_idle_timeout_are_settings() {
        let config = parse(
            "[stt]\ntype = \"worker\"\nmodel = \"/m.gguf\"\nload = \"first_use\"\nidle_timeout_secs = 0\n",
        )
        .unwrap();
        let Stt::Worker(worker) = config.stt else {
            panic!("{:?}", config.stt)
        };
        assert_eq!(worker.load, Load::FirstUse);
        assert_eq!(worker.idle_timeout_secs, 0);
        assert!(
            parse("[stt]\ntype = \"worker\"\nmodel = \"/m.gguf\"\nload = \"never\"\n").is_err()
        );
    }

    #[test]
    fn a_worker_without_a_model_file_is_refused() {
        assert!(parse("[stt]\ntype = \"worker\"\n").is_err());
    }

    #[test]
    fn recording_section_overrides_one_limit_and_keeps_the_other() {
        let config = parse("[recording]\nmax_seconds = 10\n").unwrap();
        assert_eq!(config.recording.max_seconds, 10.0);
        assert_eq!(
            config.recording.silence_seconds,
            Recording::default().silence_seconds
        );
    }

    #[test]
    fn empty_config_is_the_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }
}

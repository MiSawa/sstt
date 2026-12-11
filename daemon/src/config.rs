use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct Stt {
    pub base_url: String,
    pub model: String,
    pub language: String,
    pub api_key_file: Option<PathBuf>,
}

impl Default for Stt {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8080/v1".into(),
            model: "whisper-1".into(),
            language: "ja".into(),
            api_key_file: None,
        }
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

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct LlmGroup {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key_file: Option<PathBuf>,
    #[serde(default)]
    pub extra_body: Option<toml::Table>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub glossary_file: Option<PathBuf>,
    #[serde(default = "default_connect_seconds")]
    pub connect_seconds: f64,
    #[serde(default = "default_first_token_seconds")]
    pub first_token_seconds: f64,
    #[serde(default = "default_total_seconds")]
    pub total_seconds: f64,
}

fn default_connect_seconds() -> f64 {
    2.0
}

fn default_first_token_seconds() -> f64 {
    5.0
}

fn default_total_seconds() -> f64 {
    20.0
}

#[derive(Debug, Default, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct Llm {
    pub candidates: Option<LlmGroup>,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub stt: Stt,
    pub recording: Recording,
    pub llm: Llm,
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
    fn stt_section_overrides_and_missing_keys_keep_defaults() {
        let config =
            parse("[stt]\nbase_url = \"https://api.example/v1\"\napi_key_file = \"/run/key\"\n")
                .unwrap();
        assert_eq!(config.stt.base_url, "https://api.example/v1");
        assert_eq!(config.stt.api_key_file, Some("/run/key".into()));
        assert_eq!(config.stt.language, "ja");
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
    fn the_candidates_group_takes_defaults_for_timeouts_and_is_absent_by_default() {
        assert_eq!(parse("").unwrap().llm.candidates, None);
        let config = parse(
            "[llm.candidates]\nbase_url = \"http://h/v1\"\nmodel = \"m\"\nfirst_token_seconds = 3\n\n[llm.candidates.extra_body]\ntemperature = 0.2\n",
        )
        .unwrap();
        let group = config.llm.candidates.unwrap();
        assert_eq!(group.connect_seconds, 2.0);
        assert_eq!(group.first_token_seconds, 3.0);
        assert_eq!(group.total_seconds, 20.0);
        assert_eq!(
            group.extra_body.unwrap()["temperature"].as_float(),
            Some(0.2)
        );
    }

    #[test]
    fn a_candidates_group_without_a_model_is_an_error() {
        assert!(parse("[llm.candidates]\nbase_url = \"http://h/v1\"\n").is_err());
    }

    #[test]
    fn empty_config_is_the_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }
}

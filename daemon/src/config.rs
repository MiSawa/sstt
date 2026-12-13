use std::{
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct Http {
    pub base_url: String,
    pub model: String,
    pub language: String,
    pub api_key_file: Option<PathBuf>,
    pub prompt_max_bytes: usize,
    pub connect_seconds: f64,
    pub total_seconds: f64,
}

impl Default for Http {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8080/v1".into(),
            model: "whisper-1".into(),
            language: "ja".into(),
            api_key_file: None,
            prompt_max_bytes: 600,
            connect_seconds: 2.0,
            total_seconds: 120.0,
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
#[serde(default, deny_unknown_fields)]
pub struct LlmOverrides {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key_file: Option<PathBuf>,
    pub extra_body: Option<toml::Table>,
    pub system_prompt: Option<String>,
    pub glossary_file: Option<PathBuf>,
    pub connect_seconds: Option<f64>,
    pub first_token_seconds: Option<f64>,
    pub total_seconds: Option<f64>,
}

#[derive(Debug, Default, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct Llm {
    pub candidates: Option<LlmGroup>,
    pub rewrite: Option<LlmOverrides>,
}

impl Llm {
    /// Every key `[llm.rewrite]` leaves out takes the `[llm.candidates]` value, except the system prompt, and the group is absent unless a base URL and a model result.
    pub fn rewrite_group(&self) -> Option<LlmGroup> {
        let own = self.rewrite.clone().unwrap_or_default();
        let base = self.candidates.as_ref();
        Some(LlmGroup {
            base_url: own.base_url.or_else(|| base.map(|g| g.base_url.clone()))?,
            model: own.model.or_else(|| base.map(|g| g.model.clone()))?,
            api_key_file: own
                .api_key_file
                .or_else(|| base.and_then(|g| g.api_key_file.clone())),
            extra_body: own
                .extra_body
                .or_else(|| base.and_then(|g| g.extra_body.clone())),
            system_prompt: own.system_prompt,
            glossary_file: own
                .glossary_file
                .or_else(|| base.and_then(|g| g.glossary_file.clone())),
            connect_seconds: own
                .connect_seconds
                .or_else(|| base.map(|g| g.connect_seconds))
                .unwrap_or_else(default_connect_seconds),
            first_token_seconds: own
                .first_token_seconds
                .or_else(|| base.map(|g| g.first_token_seconds))
                .unwrap_or_else(default_first_token_seconds),
            total_seconds: own
                .total_seconds
                .or_else(|| base.map(|g| g.total_seconds))
                .unwrap_or_else(default_total_seconds),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SttEntry {
    pub name: String,
    pub priority: i64,
    pub engine: Stt,
}

#[derive(Deserialize)]
struct RawEntry {
    name: String,
    #[serde(default)]
    priority: i64,
    #[serde(flatten)]
    engine: Stt,
}

impl<'de> Deserialize<'de> for SttEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawEntry::deserialize(deserializer)?;
        if raw.name.is_empty() {
            return Err(D::Error::custom("[[stt]] の name が空です"));
        }
        Ok(Self {
            name: raw.name,
            priority: raw.priority,
            engine: raw.engine,
        })
    }
}

impl Default for SttEntry {
    fn default() -> Self {
        Self {
            name: "http".into(),
            priority: 0,
            engine: Stt::default(),
        }
    }
}

fn stt_entries<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<SttEntry>, D::Error> {
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = Vec<SttEntry>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("[[stt]] の配列")
        }

        fn visit_map<A: MapAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
            Err(A::Error::custom(
                "[stt] は [[stt]] の配列に替わりました。各要素に name を書いてください",
            ))
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut entries: Vec<SttEntry> = Vec::new();
            while let Some(entry) = seq.next_element::<SttEntry>()? {
                if entries.iter().any(|e| e.name == entry.name) {
                    return Err(A::Error::custom(format!(
                        "[[stt]] の name \"{}\" が重なっています",
                        entry.name
                    )));
                }
                entries.push(entry);
            }
            if entries.is_empty() {
                return Err(A::Error::custom("[[stt]] が 1 つもありません"));
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_any(Entries)
}

/// Priority descending, then score descending, then the order in the config.
pub fn order(entries: &[SttEntry], score: impl Fn(&str) -> f64) -> Vec<String> {
    let mut ranked: Vec<_> = entries
        .iter()
        .map(|e| (e.priority, score(&e.name), &e.name))
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    ranked
        .into_iter()
        .map(|(_, _, name)| name.clone())
        .collect()
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub glossary_file: Option<PathBuf>,
    #[serde(deserialize_with = "stt_entries")]
    pub stt: Vec<SttEntry>,
    pub recording: Recording,
    pub llm: Llm,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            glossary_file: None,
            stt: vec![SttEntry::default()],
            recording: Recording::default(),
            llm: Llm::default(),
        }
    }
}

impl Config {
    pub fn glossary_file(&self) -> Option<PathBuf> {
        self.glossary_file.clone().or_else(|| {
            self.llm
                .candidates
                .as_ref()
                .and_then(|group| group.glossary_file.clone())
        })
    }
}

pub fn seconds(value: f64) -> Duration {
    Duration::from_secs_f64(value)
}

fn check_seconds(key: &str, value: f64) -> Result<()> {
    if !value.is_finite() || value <= 0.0 {
        bail!("{key} は 0 より大きい有限の秒数にしてください: {value}");
    }
    Ok(())
}

fn check_llm_seconds(table: &str, values: [(&str, Option<f64>); 3]) -> Result<()> {
    for (key, value) in values {
        if let Some(value) = value {
            check_seconds(&format!("[{table}] の {key}"), value)?;
        }
    }
    Ok(())
}

fn validate(config: &Config) -> Result<()> {
    for entry in &config.stt {
        if let Stt::Http(http) = &entry.engine {
            check_seconds(
                &format!("[[stt]] {} の connect_seconds", entry.name),
                http.connect_seconds,
            )?;
            check_seconds(
                &format!("[[stt]] {} の total_seconds", entry.name),
                http.total_seconds,
            )?;
        }
    }
    if let Some(group) = &config.llm.candidates {
        check_llm_seconds(
            "llm.candidates",
            [
                ("connect_seconds", Some(group.connect_seconds)),
                ("first_token_seconds", Some(group.first_token_seconds)),
                ("total_seconds", Some(group.total_seconds)),
            ],
        )?;
    }
    if let Some(own) = &config.llm.rewrite {
        check_llm_seconds(
            "llm.rewrite",
            [
                ("connect_seconds", own.connect_seconds),
                ("first_token_seconds", own.first_token_seconds),
                ("total_seconds", own.total_seconds),
            ],
        )?;
    }
    Ok(())
}

pub fn parse(text: &str) -> Result<Config> {
    let config: Config = toml::from_str(text)?;
    validate(&config)?;
    Ok(config)
}

pub fn default_path() -> PathBuf {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    config_dir(var("SSTT_CONFIG_DIR"), var("XDG_CONFIG_HOME"), var("HOME")).join("config.toml")
}

fn config_dir(sstt: Option<PathBuf>, xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    sstt.filter(|p| p.is_absolute()).unwrap_or_else(|| {
        xdg.filter(|p| p.is_absolute())
            .or_else(|| home.map(|h| h.join(".config")))
            .unwrap_or_default()
            .join("sstt")
    })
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
    fn config_dir_prefers_sstt_then_xdg_then_home() {
        let p = |s: &str| Some(PathBuf::from(s));
        assert_eq!(config_dir(p("/s"), p("/x"), p("/h")), PathBuf::from("/s"));
        assert_eq!(config_dir(None, p("/x"), p("/h")), PathBuf::from("/x/sstt"));
        assert_eq!(
            config_dir(None, None, p("/h")),
            PathBuf::from("/h/.config/sstt")
        );
    }

    #[test]
    fn config_dir_ignores_relative_values() {
        let p = |s: &str| Some(PathBuf::from(s));
        assert_eq!(
            config_dir(p("s"), p("/x"), p("/h")),
            PathBuf::from("/x/sstt")
        );
        assert_eq!(
            config_dir(p("s"), p("x"), p("/h")),
            PathBuf::from("/h/.config/sstt")
        );
    }

    #[test]
    fn http_section_overrides_and_missing_keys_keep_defaults() {
        let config = parse(
            "[[stt]]\nname = \"x\"\ntype = \"http\"\nbase_url = \"https://api.example/v1\"\napi_key_file = \"/run/key\"\n",
        )
        .unwrap();
        let Stt::Http(http) = config.stt[0].engine.clone() else {
            panic!("{:?}", config.stt)
        };
        assert_eq!(http.base_url, "https://api.example/v1");
        assert_eq!(http.api_key_file, Some("/run/key".into()));
        assert_eq!(http.language, "ja");
        assert_eq!(http.prompt_max_bytes, 600);
        assert_eq!(http.connect_seconds, 2.0);
        assert_eq!(http.total_seconds, 120.0);
    }

    #[test]
    fn the_prompt_limit_is_a_setting_and_zero_is_allowed() {
        let config =
            parse("[[stt]]\nname = \"x\"\ntype = \"http\"\nprompt_max_bytes = 0\n").unwrap();
        let Stt::Http(http) = config.stt[0].engine.clone() else {
            panic!("{:?}", config.stt)
        };
        assert_eq!(http.prompt_max_bytes, 0);
    }

    #[test]
    fn worker_section_takes_the_model_file_and_options() {
        let config = parse(
            "[[stt]]\nname = \"x\"\ntype = \"worker\"\nmodel = \"/m/haas.gguf\"\n[stt.options]\nlanguage = \"ja\"\nkeywords = \"Haas=ハース\"\n",
        )
        .unwrap();
        let Stt::Worker(worker) = config.stt[0].engine.clone() else {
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
            "[[stt]]\nname = \"x\"\ntype = \"worker\"\nmodel = \"/m.gguf\"\nload = \"first_use\"\nidle_timeout_secs = 0\n",
        )
        .unwrap();
        let Stt::Worker(worker) = config.stt[0].engine.clone() else {
            panic!("{:?}", config.stt)
        };
        assert_eq!(worker.load, Load::FirstUse);
        assert_eq!(worker.idle_timeout_secs, 0);
        assert!(
            parse(
                "[[stt]]\nname = \"x\"\ntype = \"worker\"\nmodel = \"/m.gguf\"\nload = \"never\"\n"
            )
            .is_err()
        );
    }

    #[test]
    fn a_worker_without_a_model_file_is_refused() {
        assert!(parse("[[stt]]\nname = \"x\"\ntype = \"worker\"\n").is_err());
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
    fn a_timeout_that_is_not_finite_and_positive_is_refused_naming_its_key() {
        let candidates = "[llm.candidates]\nbase_url = \"http://h/v1\"\nmodel = \"m\"\n";
        for bad in ["0", "-1", "inf", "nan"] {
            for (text, key) in [
                (
                    format!("[[stt]]\nname = \"a\"\ntype = \"http\"\nconnect_seconds = {bad}\n"),
                    "connect_seconds",
                ),
                (
                    format!("[[stt]]\nname = \"a\"\ntype = \"http\"\ntotal_seconds = {bad}\n"),
                    "total_seconds",
                ),
                (
                    format!("{candidates}connect_seconds = {bad}\n"),
                    "connect_seconds",
                ),
                (
                    format!("{candidates}first_token_seconds = {bad}\n"),
                    "first_token_seconds",
                ),
                (
                    format!("{candidates}total_seconds = {bad}\n"),
                    "total_seconds",
                ),
                (
                    format!("{candidates}\n[llm.rewrite]\ntotal_seconds = {bad}\n"),
                    "total_seconds",
                ),
            ] {
                let error = parse(&text).unwrap_err().to_string();
                assert!(error.contains(key), "{bad} {key}: {error}");
            }
        }
        assert!(parse(candidates).is_ok());
        assert!(parse("[[stt]]\nname = \"a\"\ntype = \"http\"\n").is_ok());
    }

    #[test]
    fn a_candidates_group_without_a_model_is_an_error() {
        assert!(parse("[llm.candidates]\nbase_url = \"http://h/v1\"\n").is_err());
    }

    #[test]
    fn the_glossary_is_a_setting_of_its_own_and_the_candidates_one_still_counts() {
        let candidates = "[llm.candidates]\nbase_url = \"http://h/v1\"\nmodel = \"m\"\nglossary_file = \"/g/old\"\n";
        assert_eq!(parse("").unwrap().glossary_file(), None);
        assert_eq!(
            parse(candidates).unwrap().glossary_file(),
            Some("/g/old".into())
        );
        let both = format!("glossary_file = \"/g/new\"\n{candidates}");
        assert_eq!(parse(&both).unwrap().glossary_file(), Some("/g/new".into()));
        assert_eq!(
            parse("glossary_file = \"/g/new\"\n")
                .unwrap()
                .glossary_file(),
            Some("/g/new".into())
        );
    }

    const CANDIDATES: &str = "[llm.candidates]\nbase_url = \"http://h/v1\"\nmodel = \"m\"\napi_key_file = \"/k\"\nsystem_prompt = \"fix\"\ntotal_seconds = 9\n\n[llm.candidates.extra_body]\ntemperature = 0.2\n";

    #[test]
    fn without_a_rewrite_table_the_rewrite_group_is_the_candidates_group_without_its_prompt() {
        let llm = parse(CANDIDATES).unwrap().llm;
        let expected = llm.candidates.clone().map(|group| LlmGroup {
            system_prompt: None,
            ..group
        });
        assert_eq!(llm.rewrite_group(), expected);
        assert_eq!(parse("").unwrap().llm.rewrite_group(), None);
    }

    #[test]
    fn a_rewrite_key_wins_and_every_other_key_falls_back_to_candidates() {
        let config = parse(&format!(
            "{CANDIDATES}\n[llm.rewrite]\nmodel = \"big\"\nsystem_prompt = \"rewrite\"\nconnect_seconds = 1\n"
        ))
        .unwrap();
        let group = config.llm.rewrite_group().unwrap();
        let base = config.llm.candidates.unwrap();
        assert_eq!(group.model, "big");
        assert_eq!(group.system_prompt.as_deref(), Some("rewrite"));
        assert_eq!(group.connect_seconds, 1.0);
        assert_eq!(group.base_url, base.base_url);
        assert_eq!(group.api_key_file, base.api_key_file);
        assert_eq!(group.extra_body, base.extra_body);
        assert_eq!(group.total_seconds, 9.0);
        assert_eq!(group.first_token_seconds, base.first_token_seconds);
    }

    #[test]
    fn a_rewrite_table_can_stand_alone_and_needs_a_base_url_and_a_model() {
        let group = parse("[llm.rewrite]\nbase_url = \"http://r/v1\"\nmodel = \"r\"\n")
            .unwrap()
            .llm
            .rewrite_group()
            .unwrap();
        assert_eq!(group.base_url, "http://r/v1");
        assert_eq!(group.total_seconds, 20.0);
        assert_eq!(
            parse("[llm.rewrite]\nmodel = \"r\"\n")
                .unwrap()
                .llm
                .rewrite_group(),
            None
        );
    }

    #[test]
    fn an_unknown_rewrite_key_is_an_error() {
        assert!(parse("[llm.rewrite]\nmodle = \"r\"\n").is_err());
    }

    #[test]
    fn empty_config_is_the_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    fn entries(text: &str) -> Vec<SttEntry> {
        parse(text).unwrap().stt
    }

    #[test]
    fn without_a_stt_key_there_is_one_http_entry() {
        let entries = parse("").unwrap().stt;
        assert_eq!(
            entries,
            vec![SttEntry {
                name: "http".into(),
                priority: 0,
                engine: Stt::Http(Http::default()),
            }]
        );
    }

    #[test]
    fn each_entry_has_a_name_a_priority_and_the_keys_of_its_engine() {
        let list = entries(
            "[[stt]]\nname = \"qwen\"\npriority = 2\ntype = \"worker\"\nmodel = \"/m.gguf\"\n[stt.options]\nlanguage = \"ja\"\n\n[[stt]]\nname = \"mock\"\ntype = \"http\"\nbase_url = \"http://h/v1\"\n",
        );
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].name.as_str(), list[0].priority), ("qwen", 2));
        let Stt::Worker(worker) = &list[0].engine else {
            panic!("{:?}", list[0].engine)
        };
        assert_eq!(worker.options["language"], "ja");
        assert_eq!((list[1].name.as_str(), list[1].priority), ("mock", 0));
        assert!(matches!(list[1].engine, Stt::Http(_)));
    }

    #[test]
    fn the_old_single_table_names_the_array_in_its_error() {
        let error = parse("[stt]\ntype = \"http\"\n").unwrap_err();
        assert!(format!("{error:#}").contains("[[stt]]"), "{error:#}");
    }

    #[test]
    fn an_empty_array_a_missing_or_empty_name_and_a_duplicate_name_are_errors() {
        assert!(parse("stt = []\n").is_err());
        assert!(parse("[[stt]]\ntype = \"http\"\n").is_err());
        assert!(parse("[[stt]]\nname = \"\"\ntype = \"http\"\n").is_err());
        assert!(
            parse(
                "[[stt]]\nname = \"a\"\ntype = \"http\"\ntype = \"http\"\n[[stt]]\nname = \"a\"\ntype = \"http\"\n"
            )
            .is_err()
        );
    }

    #[test]
    fn an_unknown_key_in_a_worker_entry_is_an_error() {
        assert!(
            parse(
                "[[stt]]\nname = \"x\"\ntype = \"worker\"\nmodel = \"/m.gguf\"\nmodle = \"/n\"\n"
            )
            .is_err()
        );
    }

    fn entry(name: &str, priority: i64) -> SttEntry {
        SttEntry {
            name: name.into(),
            priority,
            engine: Stt::default(),
        }
    }

    #[test]
    fn order_is_priority_then_score_then_config_order() {
        let list = [entry("a", 0), entry("b", 1), entry("c", 0), entry("d", 0)];
        let score = |name: &str| match name {
            "a" => 1.0,
            "c" => 3.0,
            "b" => 0.0,
            _ => 3.0,
        };
        assert_eq!(order(&list, score), ["b", "c", "d", "a"]);
        assert_eq!(order(&list, |_| 0.0), ["b", "a", "c", "d"]);
    }

    #[test]
    fn a_high_score_never_passes_a_higher_priority() {
        let list = [entry("low", 0), entry("high", 1)];
        assert_eq!(
            order(&list, |name| if name == "low" { 100.0 } else { 0.0 }),
            ["high", "low"]
        );
    }
}

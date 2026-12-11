use anyhow::{Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PROTOCOL: u32 = 4;
const CHUNK_SAMPLES: usize = 16_000;
pub const SAMPLE_RATE: u32 = 16_000;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OptionInfo {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ModelInfo {
    #[serde(default)]
    pub name: String,
    pub task: String,
    #[serde(default)]
    pub options: Vec<OptionInfo>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WorkerError {
    pub code: String,
    pub option: Option<String>,
    pub message: String,
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// Why the worker stopped writing. Anything but `complete` (`model_limit`, or a value a newer
/// worker adds) means the text may be cut short.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(from = "String")]
pub enum Stop {
    #[default]
    Complete,
    Other(String),
}

impl From<String> for Stop {
    fn from(reason: String) -> Self {
        if reason == "complete" {
            Self::Complete
        } else {
            Self::Other(reason)
        }
    }
}

/// What a recognition returns: the text, and why the worker stopped.
#[derive(Debug, Clone, PartialEq)]
pub struct Transcript {
    pub text: String,
    pub stop: Stop,
}

impl From<&str> for Transcript {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            stop: Stop::Complete,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Ready {
        protocol: u32,
        model: ModelInfo,
    },
    Fatal {
        error: WorkerError,
    },
    Progress {
        id: String,
    },
    End {
        id: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        stop: Stop,
    },
    Error {
        id: Option<String>,
        error: WorkerError,
    },
    Cancelled {
        id: String,
    },
    #[serde(other)]
    Other,
}

pub fn parse_message(line: &str) -> Result<Message> {
    serde_json::from_str(line).map_err(|e| {
        anyhow::anyhow!(
            "a line of {} bytes on the worker's stdout is not a worker message (line {}, column {})",
            line.len(),
            e.line(),
            e.column()
        )
    })
}

pub fn check_ready(protocol: u32, model: &ModelInfo) -> Result<()> {
    if protocol != PROTOCOL {
        bail!("the worker speaks protocol {protocol}, this daemon speaks {PROTOCOL}");
    }
    if model.task != "recognition" {
        bail!(
            "the model {:?} is a model of {}, not of recognition",
            model.name,
            model.task
        );
    }
    Ok(())
}

pub struct Options {
    pub accepted: Map<String, Value>,
    pub skipped: Vec<String>,
}

pub fn accepted_options(configured: &Map<String, Value>, model: &ModelInfo) -> Options {
    let mut accepted = Map::new();
    let mut skipped = Vec::new();
    for (name, value) in configured {
        if model.options.iter().any(|o| &o.name == name) {
            accepted.insert(name.clone(), value.clone());
        } else {
            skipped.push(name.clone());
        }
    }
    Options { accepted, skipped }
}

#[derive(Default)]
pub struct Hints {
    pub before: String,
    pub keywords: String,
}

impl std::fmt::Debug for Hints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hints(..)")
    }
}

pub fn job_options(configured: &Map<String, Value>, model: &ModelInfo, hints: &Hints) -> Options {
    let mut options = accepted_options(configured, model);
    let takes = |name: &str| model.options.iter().any(|o| o.name == name);
    for (name, text) in [("prompt", &hints.before), ("keywords", &hints.keywords)] {
        if takes(name) && !text.is_empty() && !options.accepted.contains_key(name) {
            options
                .accepted
                .insert(name.into(), Value::String(text.clone()));
        }
    }
    options
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request<'a> {
    Chunk {
        id: &'a str,
        seq: usize,
        pcm: String,
    },
    Transcribe {
        id: &'a str,
        sample_rate: u32,
        #[serde(flatten)]
        options: &'a Map<String, Value>,
    },
    Cancel {
        id: &'a str,
    },
}

fn line(request: &Request) -> String {
    let mut line = serde_json::to_string(request).expect("a request serializes");
    line.push('\n');
    line
}

pub fn pcm_base64(samples: &[f32]) -> String {
    let bytes: Vec<u8> = samples
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes())
        .collect();
    STANDARD.encode(bytes)
}

pub fn transcribe_lines(id: &str, samples: &[f32], options: &Map<String, Value>) -> Vec<String> {
    let mut lines: Vec<String> = samples
        .chunks(CHUNK_SAMPLES)
        .enumerate()
        .map(|(seq, chunk)| {
            line(&Request::Chunk {
                id,
                seq,
                pcm: pcm_base64(chunk),
            })
        })
        .collect();
    lines.push(line(&Request::Transcribe {
        id,
        sample_rate: SAMPLE_RATE,
        options,
    }));
    lines
}

pub fn cancel_line(id: &str) -> String {
    line(&Request::Cancel { id })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const READY: &str = r#"{"type":"ready","protocol":4,"version":"0.16.0","defaults":{},"model":{"name":"Haas","task":"recognition","options":[{"name":"language","type":"string","required":false,"steers":false},{"name":"keywords","type":"string"}],"device":"CPU"}}"#;

    fn ready() -> (u32, ModelInfo) {
        match parse_message(READY).unwrap() {
            Message::Ready { protocol, model } => (protocol, model),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ready_carries_the_model_options() {
        let (protocol, model) = ready();
        assert_eq!(protocol, 4);
        assert_eq!(model.task, "recognition");
        let names: Vec<_> = model.options.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["language", "keywords"]);
        check_ready(protocol, &model).unwrap();
    }

    #[test]
    fn another_protocol_or_task_is_refused() {
        let (_, model) = ready();
        assert!(check_ready(5, &model).is_err());
        let synthesis = ModelInfo {
            task: "synthesis".into(),
            ..model
        };
        assert!(check_ready(4, &synthesis).is_err());
    }

    #[test]
    fn only_the_options_the_model_lists_are_sent() {
        let (_, model) = ready();
        let configured = json!({"language": "ja", "prompt": "x"});
        let options = accepted_options(configured.as_object().unwrap(), &model);
        assert_eq!(Value::Object(options.accepted), json!({"language": "ja"}));
        assert_eq!(options.skipped, ["prompt"]);
    }

    fn model_taking(names: &[&str]) -> ModelInfo {
        ModelInfo {
            name: "m".into(),
            task: "recognition".into(),
            options: names
                .iter()
                .map(|n| OptionInfo { name: (*n).into() })
                .collect(),
        }
    }

    fn sent(names: &[&str], configured: Value) -> Value {
        let hints = Hints {
            before: "前の文".into(),
            keywords: "Haas=ハース".into(),
        };
        let options = job_options(
            configured.as_object().unwrap(),
            &model_taking(names),
            &hints,
        );
        Value::Object(options.accepted)
    }

    #[test]
    fn the_text_before_the_cursor_goes_only_to_a_model_that_takes_prompt() {
        assert_eq!(sent(&["prompt"], json!({})), json!({"prompt": "前の文"}));
    }

    #[test]
    fn the_glossary_goes_only_to_a_model_that_takes_keywords() {
        assert_eq!(
            sent(&["language", "keywords"], json!({"language": "ja"})),
            json!({"language": "ja", "keywords": "Haas=ハース"})
        );
    }

    #[test]
    fn a_model_that_takes_both_gets_both() {
        assert_eq!(
            sent(&["prompt", "keywords"], json!({})),
            json!({"prompt": "前の文", "keywords": "Haas=ハース"})
        );
    }

    #[test]
    fn a_model_that_takes_neither_gets_neither() {
        assert_eq!(
            sent(&["language"], json!({"language": "ja"})),
            json!({"language": "ja"})
        );
    }

    #[test]
    fn an_empty_hint_is_not_sent_and_a_configured_option_is_kept() {
        let model = model_taking(&["prompt", "keywords"]);
        let configured = json!({"prompt": "fixed"});
        let options = job_options(configured.as_object().unwrap(), &model, &Hints::default());
        assert_eq!(Value::Object(options.accepted), json!({"prompt": "fixed"}));
        let hints = Hints {
            before: "ctx".into(),
            keywords: String::new(),
        };
        let options = job_options(configured.as_object().unwrap(), &model, &hints);
        assert_eq!(Value::Object(options.accepted), json!({"prompt": "fixed"}));
    }

    #[test]
    fn hints_never_show_in_debug_output() {
        let hints = Hints {
            before: "secret".into(),
            keywords: "secret=x".into(),
        };
        assert!(!format!("{hints:?}").contains("secret"));
    }

    #[test]
    fn terminal_messages_parse() {
        assert_eq!(
            parse_message(r#"{"type":"end","id":"a","text":"hi","stop":"complete","segments":[]}"#)
                .unwrap(),
            Message::End {
                id: "a".into(),
                text: "hi".into(),
                stop: Stop::Complete,
            }
        );
        assert_eq!(
            parse_message(r#"{"type":"cancelled","id":"a"}"#).unwrap(),
            Message::Cancelled { id: "a".into() }
        );
        assert!(matches!(
            parse_message(
                r#"{"type":"error","error":{"code":"invalid_argument","option":null,"message":"m"}}"#
            )
            .unwrap(),
            Message::Error { id: None, .. }
        ));
        assert!(matches!(
            parse_message(
                r#"{"type":"fatal","error":{"code":"model_file","option":null,"message":"m"}}"#
            )
            .unwrap(),
            Message::Fatal { .. }
        ));
        assert_eq!(
            parse_message(r#"{"type":"something_new","id":"a"}"#).unwrap(),
            Message::Other
        );
    }

    fn stop_of(line: &str) -> Stop {
        match parse_message(line).unwrap() {
            Message::End { stop, .. } => stop,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_stop_reason_of_an_end_is_read() {
        assert_eq!(
            stop_of(r#"{"type":"end","id":"a","text":"t","stop":"model_limit"}"#),
            Stop::Other("model_limit".into())
        );
        assert_eq!(
            stop_of(r#"{"type":"end","id":"a","text":"t","stop":"something_new"}"#),
            Stop::Other("something_new".into())
        );
        assert_eq!(
            stop_of(r#"{"type":"end","id":"a","text":"t","stop":"complete"}"#),
            Stop::Complete
        );
    }

    #[test]
    fn an_end_without_a_stop_counts_as_complete() {
        assert_eq!(
            stop_of(r#"{"type":"end","id":"a","text":"t"}"#),
            Stop::Complete
        );
    }

    #[test]
    fn a_malformed_line_is_an_error_that_does_not_repeat_it() {
        let error = parse_message(r#"{"type":"end","id":7,"text":"secret words"}"#).unwrap_err();
        assert!(!format!("{error:#}").contains("secret"));
        assert!(parse_message("not json secret").is_err());
    }

    #[test]
    fn audio_goes_as_chunks_closed_by_transcribe() {
        let samples = vec![0.5_f32; CHUNK_SAMPLES + 10];
        let options = json!({"language": "ja"});
        let lines = transcribe_lines("r1", &samples, options.as_object().unwrap());
        assert_eq!(lines.len(), 3);
        let first: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(first["type"], "chunk");
        assert_eq!(first["seq"], 0);
        let pcm = STANDARD.decode(first["pcm"].as_str().unwrap()).unwrap();
        assert_eq!(pcm.len(), CHUNK_SAMPLES * 2);
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 16384);
        let second: Value = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(second["seq"], 1);
        let last: Value = serde_json::from_str(&lines[2]).unwrap();
        assert_eq!(
            last,
            json!({"type":"transcribe","id":"r1","sample_rate":16000,"language":"ja"})
        );
        assert!(lines.iter().all(|l| l.ends_with('\n')));
    }

    #[test]
    fn samples_are_clamped_to_16_bit() {
        let pcm = STANDARD.decode(pcm_base64(&[2.0, -2.0])).unwrap();
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 32767);
        assert_eq!(i16::from_le_bytes([pcm[2], pcm[3]]), -32767);
    }

    #[test]
    fn cancel_has_only_type_and_id() {
        assert_eq!(cancel_line("r1"), "{\"type\":\"cancel\",\"id\":\"r1\"}\n");
    }
}

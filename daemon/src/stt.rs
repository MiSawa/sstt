use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use tokio::sync::watch;

use crate::{
    audio::encode_wav,
    config::{Http, Load, Stt},
    glossary::Glossary,
    worker::{Handle, Hints, Job, Policy},
};

#[derive(Deserialize)]
struct Response {
    text: String,
}

pub fn parse_response(body: &str) -> Result<String> {
    let response: Response =
        serde_json::from_str(body).with_context(|| format!("unexpected response: {body}"))?;
    Ok(join_lines(&response.text))
}

fn join_lines(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let needs_space = out
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
            && line
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if needs_space {
            out.push(' ');
        }
        out.push_str(line);
    }
    out
}

pub fn endpoint(base_url: &str) -> String {
    format!("{}/audio/transcriptions", base_url.trim_end_matches('/'))
}

pub struct HttpClient {
    http: reqwest::Client,
    config: Http,
    api_key: Option<String>,
}

impl HttpClient {
    pub fn new(config: Http) -> Result<Self> {
        let api_key = config
            .api_key_file
            .as_ref()
            .map(|path| {
                std::fs::read_to_string(path)
                    .map(|s| s.trim().to_owned())
                    .with_context(|| format!("read {}", path.display()))
            })
            .transpose()?;
        Ok(Self {
            http: reqwest::Client::new(),
            config,
            api_key,
        })
    }

    pub async fn transcribe(&self, wav: Vec<u8>, before: &str) -> Result<String> {
        let mut form = Form::new()
            .text("model", self.config.model.clone())
            .text("language", self.config.language.clone())
            .text("response_format", "json")
            .part(
                "file",
                Part::bytes(wav)
                    .file_name("audio.wav")
                    .mime_str("audio/wav")?,
            );
        if !before.is_empty() {
            form = form.text("prompt", before.to_owned());
        }
        let mut request = self
            .http
            .post(endpoint(&self.config.base_url))
            .multipart(form);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.context("send transcription request")?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            bail!("transcription failed with {status}: {body}");
        }
        parse_response(&body)
    }
}

pub enum Transcriber {
    Http(HttpClient),
    Worker(Handle, Glossary),
}

impl Transcriber {
    pub fn new(config: Stt, glossary: Glossary) -> Result<Self> {
        Ok(match config {
            Stt::Http(http) => Self::Http(HttpClient::new(http)?),
            Stt::Worker(worker) => {
                let idle = (worker.idle_timeout_secs > 0)
                    .then(|| Duration::from_secs(worker.idle_timeout_secs));
                let load = worker.load;
                let handle = Handle::start(worker, Policy { idle })?;
                if load == Load::Startup {
                    handle.want();
                }
                Self::Worker(handle, glossary)
            }
        })
    }

    pub async fn transcribe(&self, job: Job, samples: Vec<f32>, before: &str) -> Result<String> {
        match self {
            Self::Http(client) => client.transcribe(encode_wav(&samples)?, before).await,
            Self::Worker(worker, glossary) => {
                let hints = Hints {
                    before: before.to_owned(),
                    keywords: glossary.keywords(),
                };
                Ok(join_lines(&worker.transcribe(job, samples, hints).await?))
            }
        }
    }

    pub fn want(&self) {
        if let Self::Worker(worker, _) = self {
            worker.want();
        }
    }

    pub fn ready(&self) -> Option<watch::Receiver<bool>> {
        match self {
            Self::Http(_) => None,
            Self::Worker(worker, _) => Some(worker.ready()),
        }
    }

    pub fn abort(&self, job: Job) {
        if let Self::Worker(worker, _) = self {
            worker.abort(job);
        }
    }

    pub async fn shutdown(&self) {
        if let Self::Worker(worker, _) = self {
            worker.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_trimmed() {
        assert_eq!(
            parse_response("{\"text\": \" こんにちは。\\n\"}").unwrap(),
            "こんにちは。"
        );
    }

    #[test]
    fn segments_on_separate_lines_become_one_line() {
        assert_eq!(
            parse_response("{\"text\": \"もって、\\nこの夏の\"}").unwrap(),
            "もって、この夏の"
        );
        assert_eq!(
            parse_response("{\"text\": \"Hello\\nworld\"}").unwrap(),
            "Hello world"
        );
    }

    #[test]
    fn a_body_without_text_is_an_error_that_shows_the_body() {
        let error = parse_response("{\"error\": \"nope\"}").unwrap_err();
        assert!(format!("{error:#}").contains("nope"));
    }

    #[test]
    fn endpoint_ignores_a_trailing_slash() {
        assert_eq!(endpoint("http://h/v1/"), "http://h/v1/audio/transcriptions");
        assert_eq!(endpoint("http://h/v1"), "http://h/v1/audio/transcriptions");
    }
}

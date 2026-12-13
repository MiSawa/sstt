use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use tokio::sync::watch;

use crate::{
    audio::encode_wav,
    config::{Http, Load, Stt},
    glossary::Glossary,
    worker::{Handle, Hints, Job, Policy, Stop, Transcript},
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

/// Kana, CJK ideographs and fullwidth or CJK punctuation, which are written without spaces.
fn is_unspaced(c: char) -> bool {
    matches!(c,
        '\u{3000}'..='\u{30FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FFEF}'
        | '\u{20000}'..='\u{2FFFF}')
}

/// Joins the lines of `text` into one at every kind of line break, so a commit never acts as Enter.
pub fn join_lines(text: &str) -> String {
    let breaks = [
        '\r', '\n', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    let mut out = String::new();
    for line in text.split(breaks).map(str::trim).filter(|l| !l.is_empty()) {
        let before = out.chars().last();
        let after = line.chars().next();
        if before.is_some_and(|c| !is_unspaced(c)) && after.is_some_and(|c| !is_unspaced(c)) {
            out.push(' ');
        }
        out.push_str(line);
    }
    out
}

pub fn endpoint(base_url: &str) -> String {
    format!("{}/audio/transcriptions", base_url.trim_end_matches('/'))
}

const RETRY_DELAY: Duration = Duration::from_millis(500);

fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value).unwrap_or(Duration::ZERO)
}

fn is_transient_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 502..=504)
}

fn is_connect_error(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
        .any(reqwest::Error::is_connect)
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
            http: reqwest::Client::builder()
                .connect_timeout(seconds(config.connect_seconds))
                .timeout(seconds(config.total_seconds))
                .build()?,
            config,
            api_key,
        })
    }

    pub async fn transcribe(
        &self,
        wav: Vec<u8>,
        before: &str,
        glossary: &[String],
    ) -> Result<String> {
        let prompt = remote_prompt(glossary, before, self.config.prompt_max_bytes);
        let sent = (!prompt.is_empty()).then_some(prompt.as_str());
        let (status, body) = self.send(&wav, sent).await?;
        if status.is_success() {
            return parse_response(&body);
        }
        if !prompt.is_empty() && matches!(status.as_u16(), 400 | 422) {
            log::warn!("the server refused the prompt with {status}; retrying without it");
            let (status, body) = self.send(&wav, None).await?;
            if status.is_success() {
                return parse_response(&body);
            }
            bail!("transcription failed with {status}: {body}");
        }
        bail!("transcription failed with {status}: {body}");
    }

    async fn send(
        &self,
        wav: &[u8],
        prompt: Option<&str>,
    ) -> Result<(reqwest::StatusCode, String)> {
        let first = self.send_once(wav, prompt).await;
        let transient = match &first {
            Ok((status, _)) => is_transient_status(*status),
            Err(error) => is_connect_error(error),
        };
        if !transient {
            return first;
        }
        log::warn!("the transcription server did not take the request; retrying once");
        tokio::time::sleep(RETRY_DELAY).await;
        self.send_once(wav, prompt).await
    }

    async fn send_once(
        &self,
        wav: &[u8],
        prompt: Option<&str>,
    ) -> Result<(reqwest::StatusCode, String)> {
        let mut form = Form::new()
            .text("model", self.config.model.clone())
            .text("language", self.config.language.clone())
            .text("response_format", "json")
            .part(
                "file",
                Part::bytes(wav.to_vec())
                    .file_name("audio.wav")
                    .mime_str("audio/wav")?,
            );
        if let Some(prompt) = prompt {
            form = form.text("prompt", prompt.to_owned());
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
        Ok((status, response.text().await?))
    }
}

/// The `prompt` for a remote Whisper-style server: glossary written forms
/// first, the tail of the text before the cursor last, trimmed from the head
/// to at most `max_bytes` bytes (Whisper reads only the end of the prompt).
pub fn remote_prompt(glossary: &[String], before: &str, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    let mut prompt = glossary.join(", ");
    let before = before.trim();
    if !prompt.is_empty() && !before.is_empty() {
        prompt.push(' ');
    }
    prompt.push_str(before);
    let mut start = prompt.len().saturating_sub(max_bytes);
    while !prompt.is_char_boundary(start) {
        start += 1;
    }
    prompt.split_off(start)
}

pub enum Transcriber {
    Http(HttpClient, Glossary),
    Worker(Handle, Glossary),
}

impl Transcriber {
    pub fn new(config: Stt, glossary: Glossary) -> Result<Self> {
        Ok(match config {
            Stt::Http(http) => Self::Http(HttpClient::new(http)?, glossary),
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

    pub async fn transcribe(
        &self,
        job: Job,
        samples: Vec<f32>,
        before: &str,
    ) -> Result<Transcript> {
        match self {
            Self::Http(client, glossary) => {
                let terms = glossary.terms();
                Ok(Transcript {
                    text: client
                        .transcribe(encode_wav(&samples)?, before, &terms)
                        .await?,
                    stop: Stop::Complete,
                })
            }
            Self::Worker(worker, glossary) => {
                let hints = Hints {
                    before: before.to_owned(),
                    keywords: glossary.keywords(),
                };
                let mut transcript = worker.transcribe(job, samples, hints).await?;
                transcript.text = join_lines(&transcript.text);
                Ok(transcript)
            }
        }
    }

    /// Only a worker is read again while the user speaks; a request to a server costs the audio each time.
    pub fn is_worker(&self) -> bool {
        matches!(self, Self::Worker(..))
    }

    pub fn want(&self) {
        if let Self::Worker(worker, _) = self {
            worker.want();
        }
    }

    pub fn ready(&self) -> Option<watch::Receiver<bool>> {
        match self {
            Self::Http(..) => None,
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
    fn every_kind_of_line_break_joins() {
        assert_eq!(
            join_lines("a\r\nb\rc\u{b}d\u{c}e\u{85}f\u{2028}g\u{2029}h"),
            "a b c d e f g h"
        );
        assert_eq!(join_lines("もって、\u{2028}この夏の"), "もって、この夏の");
    }

    #[test]
    fn a_break_gets_a_space_unless_a_side_is_written_without_spaces() {
        assert_eq!(join_lines("Hello.\nWorld"), "Hello. World");
        assert_eq!(join_lines("yes,\nplease"), "yes, please");
        assert_eq!(join_lines("café\nbar"), "café bar");
        assert_eq!(join_lines("안녕\n하세요"), "안녕 하세요");
        assert_eq!(join_lines("今日は\nOK"), "今日はOK");
        assert_eq!(join_lines("OK\n今日"), "OK今日");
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

    fn terms(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_prompt_puts_the_glossary_before_the_text_and_joins_with_commas() {
        assert_eq!(
            remote_prompt(&terms(&["Haas", "AIモデル"]), "今日は晴れ", 600),
            "Haas, AIモデル 今日は晴れ"
        );
        assert_eq!(remote_prompt(&terms(&["Haas"]), "", 600), "Haas");
    }

    #[test]
    fn the_prompt_without_a_glossary_is_the_text() {
        assert_eq!(remote_prompt(&[], "前の文", 600), "前の文");
        assert_eq!(remote_prompt(&[], "", 600), "");
    }

    #[test]
    fn the_prompt_is_cut_from_the_head_to_the_byte_limit() {
        assert_eq!(
            remote_prompt(&terms(&["Haas"]), "abcdefghij", 8),
            "cdefghij"
        );
        assert_eq!(remote_prompt(&terms(&["Haas"]), "ab", 600), "Haas ab");
    }

    #[test]
    fn the_cut_lands_on_a_char_boundary() {
        // Three bytes a char: a limit of 7 cannot start mid-char.
        let prompt = remote_prompt(&[], "あいうえお", 7);
        assert_eq!(prompt, "えお");
        assert!(prompt.len() <= 7);
    }

    #[test]
    fn a_limit_of_zero_sends_no_prompt() {
        assert_eq!(remote_prompt(&terms(&["Haas"]), "前の文", 0), "");
    }

    /// Serves canned answers; `answer` gets whether the form carried a `prompt`.
    /// Returns the base URL and the `prompt` flag of each request seen.
    async fn serve(
        answer: fn(bool) -> (u16, &'static str),
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<bool>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 8192];
                    let body_at = loop {
                        let n = socket.read(&mut buf).await.unwrap();
                        data.extend_from_slice(&buf[..n]);
                        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&data[..body_at]).to_lowercase();
                    let length: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .unwrap()
                        .trim()
                        .parse()
                        .unwrap();
                    while data.len() < body_at + length {
                        let n = socket.read(&mut buf).await.unwrap();
                        data.extend_from_slice(&buf[..n]);
                    }
                    let has_prompt =
                        String::from_utf8_lossy(&data[body_at..]).contains("name=\"prompt\"");
                    log.lock().unwrap().push(has_prompt);
                    let (status, body) = answer(has_prompt);
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                });
            }
        });
        (url, seen)
    }

    fn client(base_url: String, prompt_max_bytes: usize) -> HttpClient {
        HttpClient::new(Http {
            base_url,
            prompt_max_bytes,
            ..Http::default()
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_400_to_a_request_with_a_prompt_is_retried_once_without_it() {
        let (url, seen) = serve(|has_prompt| {
            if has_prompt {
                (400, "{\"error\":\"unknown field prompt\"}")
            } else {
                (200, "{\"text\":\"こんにちは\"}")
            }
        })
        .await;
        let text = client(url, 600)
            .transcribe(vec![0; 4], "前の文", &terms(&["Haas"]))
            .await
            .unwrap();
        assert_eq!(text, "こんにちは");
        assert_eq!(*seen.lock().unwrap(), [true, false]);
    }

    #[tokio::test]
    async fn a_422_is_retried_too() {
        let (url, seen) = serve(|p| {
            if p {
                (422, "{}")
            } else {
                (200, "{\"text\":\"a\"}")
            }
        })
        .await;
        let text = client(url, 600)
            .transcribe(vec![0; 4], "x", &[])
            .await
            .unwrap();
        assert_eq!(text, "a");
        assert_eq!(*seen.lock().unwrap(), [true, false]);
    }

    #[tokio::test]
    async fn auth_and_rate_limit_failures_are_not_retried() {
        for status in [401, 403, 429, 500] {
            let (url, seen) = match status {
                401 => serve(|_| (401, "no")).await,
                403 => serve(|_| (403, "no")).await,
                429 => serve(|_| (429, "no")).await,
                _ => serve(|_| (500, "no")).await,
            };
            let error = client(url, 600)
                .transcribe(vec![0; 4], "x", &[])
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains(&status.to_string()));
            assert_eq!(seen.lock().unwrap().len(), 1, "{status}");
        }
    }

    #[tokio::test]
    async fn a_400_without_a_prompt_is_not_retried() {
        let (url, seen) = serve(|_| (400, "bad")).await;
        assert!(
            client(url, 0)
                .transcribe(vec![0; 4], "x", &terms(&["Haas"]))
                .await
                .is_err()
        );
        assert_eq!(*seen.lock().unwrap(), [false]);
    }

    #[tokio::test]
    async fn a_failing_retry_is_reported() {
        let (url, seen) = serve(|_| (400, "bad")).await;
        let error = client(url, 600)
            .transcribe(vec![0; 4], "x", &[])
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("400"));
        assert_eq!(*seen.lock().unwrap(), [true, false]);
    }

    fn client_with(config: Http) -> HttpClient {
        HttpClient::new(config).unwrap()
    }

    #[tokio::test]
    async fn a_server_that_never_answers_fails_within_total_seconds() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                held.push(socket);
            }
        });
        let started = std::time::Instant::now();
        let error = client_with(Http {
            base_url,
            total_seconds: 0.3,
            ..Http::default()
        })
        .transcribe(vec![0; 4], "x", &[])
        .await
        .unwrap_err();
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(250), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert!(format!("{error:#}").contains("send transcription request"));
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_503_is_retried_once_and_then_succeeds() {
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let (url, seen) = serve(|_| {
            if CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                (503, "busy")
            } else {
                (200, "{\"text\":\"ok\"}")
            }
        })
        .await;
        let text = client(url, 0)
            .transcribe(vec![0; 4], "x", &[])
            .await
            .unwrap();
        assert_eq!(text, "ok");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_503_that_persists_is_tried_twice() {
        let (url, seen) = serve(|_| (503, "busy")).await;
        let error = client(url, 0)
            .transcribe(vec![0; 4], "x", &[])
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("503"));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_refused_connection_is_tried_again_after_a_pause() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        drop(listener);
        let started = std::time::Instant::now();
        assert!(
            client(base_url, 0)
                .transcribe(vec![0; 4], "x", &[])
                .await
                .is_err()
        );
        assert!(started.elapsed() >= RETRY_DELAY);
    }
}

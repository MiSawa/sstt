use std::{path::Path, process::Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

use super::protocol::{self, Message, ModelInfo};
use crate::config;

pub fn check_model_file(path: &Path) -> Result<()> {
    let is_gguf = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
    if !is_gguf {
        bail!(
            "the model {} is not a .gguf file; speech.cpp fetches anything else by name",
            path.display()
        );
    }
    if !path.is_file() {
        bail!("the model file {} does not exist", path.display());
    }
    Ok(())
}

pub fn spawn(config: &config::Worker) -> Result<Child> {
    check_model_file(&config.model)?;
    let mut command = Command::new(&config.command);
    command
        .arg("worker")
        .arg(&config.model)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    // SAFETY: the closure calls prctl, which is async-signal-safe, between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("start {} worker", config.command))?;
    let stderr = child.stderr.take().expect("stderr is piped");
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            eprintln!("sstt-daemon: worker: {line}");
        }
    });
    Ok(child)
}

pub struct Worker {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    options: Map<String, Value>,
    next_id: u64,
}

impl Worker {
    pub async fn start(config: &config::Worker) -> Result<Self> {
        let mut child = spawn(config)?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let mut lines = BufReader::new(stdout).lines();
        let model = read_ready(&mut lines).await?;
        let options = protocol::accepted_options(&config.options, &model);
        if !options.skipped.is_empty() {
            eprintln!(
                "sstt-daemon: the model {:?} does not take the options {:?}; they are not sent",
                model.name, options.skipped
            );
        }
        Ok(Self {
            child,
            stdin,
            lines,
            options: options.accepted,
            next_id: 0,
        })
    }

    pub async fn transcribe(&mut self, samples: &[f32]) -> Result<String> {
        self.next_id += 1;
        let id = format!("r{}", self.next_id);
        for line in protocol::transcribe_lines(&id, samples, &self.options) {
            self.stdin.write_all(line.as_bytes()).await?;
        }
        self.stdin.flush().await?;
        loop {
            let line = self
                .lines
                .next_line()
                .await?
                .ok_or_else(|| anyhow!("the worker exited"))?;
            match protocol::parse_message(&line)? {
                Message::End { id: end, text } if end == id => return Ok(text),
                Message::Cancelled { id: end } if end == id => bail!("the worker cancelled"),
                Message::Error {
                    id: Some(error_id),
                    error,
                } if error_id == id => {
                    bail!("the worker refused the audio: {error}")
                }
                Message::Error { id: None, error } => bail!("the worker reported {error}"),
                _ => {}
            }
        }
    }

    pub async fn shutdown(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait()).await;
    }
}

async fn read_ready(lines: &mut Lines<BufReader<ChildStdout>>) -> Result<ModelInfo> {
    loop {
        let line = lines
            .next_line()
            .await?
            .ok_or_else(|| anyhow!("the worker exited before it said ready"))?;
        match protocol::parse_message(&line)? {
            Message::Ready { protocol, model } => {
                protocol::check_ready(protocol, &model)?;
                return Ok(model);
            }
            Message::Fatal { error } => bail!("the worker could not start: {error}"),
            _ => {}
        }
    }
}

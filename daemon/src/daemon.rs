use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::Result;
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};
use zbus::{Connection, OwnedVariant, interface, message::Header};

use crate::{
    audio::{Recorder, Source, encode_wav, has_speech},
    config, llm,
    session::{Action, Context, Event, Signal, State, step},
    stt,
};

pub const NAME: &str = "dev.sstt.Daemon1";
const WATCHDOG_PERIOD: Duration = Duration::from_millis(250);

pub const PATH: &str = "/dev/sstt/Daemon1";
const MAX_BEFORE_CHARS: usize = 500;
const MAX_AFTER_CHARS: usize = 200;

fn text_of(context: &HashMap<String, OwnedVariant>, key: &str) -> String {
    context
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or_default()
        .to_owned()
}

fn context_of(context: &HashMap<String, OwnedVariant>) -> Context {
    let before = text_of(context, "before");
    let after = text_of(context, "after");
    let skip = before.chars().count().saturating_sub(MAX_BEFORE_CHARS);
    Context {
        before: before.chars().skip(skip).collect(),
        after: after.chars().take(MAX_AFTER_CHARS).collect(),
    }
}

pub struct Interface {
    events: mpsc::UnboundedSender<Event>,
}

#[interface(name = "dev.sstt.Daemon1")]
impl Interface {
    async fn start(
        &self,
        session: u64,
        context: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
    ) {
        let owner = header.sender().map(|s| s.to_string()).unwrap_or_default();
        let _ = self.events.send(Event::Start {
            id: session,
            owner,
            context: context_of(&context),
        });
    }

    async fn stop(&self, session: u64) {
        let _ = self.events.send(Event::Stop { id: session });
    }

    async fn cancel(&self, session: u64) {
        let _ = self.events.send(Event::Cancel { id: session });
    }
}

pub async fn serve(
    source: Source,
    client: stt::Client,
    refiner: Option<llm::Client>,
    limits: config::Recording,
) -> Result<()> {
    let (events, mut inbox) = mpsc::unbounded_channel();
    let connection = zbus::connection::Builder::session()
        .name(NAME)
        .serve_at(
            PATH,
            Interface {
                events: events.clone(),
            },
        )
        .build()
        .await?;
    eprintln!("sstt-daemon: serving {NAME} at {PATH}");

    let client = Arc::new(client);
    let refiner = refiner.map(Arc::new);
    let mut state = State::Idle;
    let mut capture: Option<Recorder> = None;
    let mut transcription: Option<JoinHandle<()>> = None;
    let mut refinement: Option<JoinHandle<()>> = None;
    let mut recording_since = Instant::now();
    let mut watchdog = tokio::time::interval(WATCHDOG_PERIOD);

    loop {
        let event = tokio::select! {
            event = inbox.recv() => match event {
                Some(event) => event,
                None => break,
            },
            _ = watchdog.tick() => match (&state, &capture) {
                (State::Recording { id, .. }, Some(recorder)) => {
                    let id = *id;
                    if recording_since.elapsed().as_secs_f64() >= limits.max_seconds {
                        Event::LimitReached { id }
                    } else if recorder.silent_for(limits.silence_seconds) {
                        Event::SilenceDetected { id }
                    } else {
                        continue;
                    }
                }
                _ => continue,
            },
        };
        let (next, actions) = step(state.clone(), event);
        let id = match &next {
            State::Idle => 0,
            State::Recording { id, .. }
            | State::Transcribing { id, .. }
            | State::Refining { id, .. } => *id,
        };
        if next != state {
            eprintln!("sstt-daemon: {state:?} -> {next:?}");
        }
        state = next;
        for action in actions {
            match action {
                Action::OpenCapture => match Recorder::open(&source) {
                    Ok(recorder) => {
                        capture = Some(recorder);
                        recording_since = Instant::now();
                    }
                    Err(e) => {
                        let _ = events.send(Event::CaptureFailed {
                            id,
                            message: format!("{e:#}"),
                        });
                    }
                },
                Action::DropCapture => capture = None,
                Action::AbortTranscription => {
                    if let Some(task) = transcription.take() {
                        task.abort();
                    }
                }
                Action::BeginTranscription => {
                    let recorder = capture.take();
                    let client = client.clone();
                    let events = events.clone();
                    transcription = Some(tokio::spawn(async move {
                        let outcome = transcribe(recorder, &client)
                            .await
                            .map_err(|e| format!("{e:#}"));
                        let _ = events.send(Event::Finished { id, outcome });
                    }));
                }
                Action::AbortRefinement => {
                    if let Some(task) = refinement.take() {
                        task.abort();
                    }
                }
                Action::BeginRefinement { raw, context } => {
                    let refiner = refiner.clone();
                    let events = events.clone();
                    refinement = Some(tokio::spawn(async move {
                        let outcome = match refiner {
                            Some(refiner) => {
                                refiner.refine(&context.before, &context.after, &raw).await
                            }
                            None => Ok(vec![]),
                        };
                        if let Err(e) = &outcome {
                            eprintln!("sstt-daemon: refinement failed: {e:#}");
                        }
                        let outcome = outcome.map_err(|e| format!("{e:#}"));
                        let _ = events.send(Event::Refined { id, outcome });
                    }));
                }
                Action::Emit { to, id, signal } => emit(&connection, &to, id, signal).await,
            }
        }
    }
    Ok(())
}

async fn transcribe(recorder: Option<Recorder>, client: &stt::Client) -> Result<Vec<String>> {
    let recorder = recorder.ok_or_else(|| anyhow::anyhow!("no capture"))?;
    let samples = tokio::task::spawn_blocking(move || recorder.finish()).await??;
    if !has_speech(&samples) {
        return Ok(vec![]);
    }
    let text = client.transcribe(encode_wav(&samples)?).await?;
    Ok(if text.is_empty() { vec![] } else { vec![text] })
}

async fn emit(connection: &Connection, to: &str, id: u64, signal: Signal) {
    let result = match signal {
        Signal::Transcribing => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Transcribing", &(id,))
                .await
        }
        Signal::Candidates(candidates) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Candidates", &(id, candidates))
                .await
        }
        Signal::Failed(message) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Failed", &(id, message))
                .await
        }
    };
    if let Err(e) = result {
        eprintln!("sstt-daemon: emitting a signal to {to} failed: {e}");
    }
}

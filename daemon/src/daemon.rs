use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::Result;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    task::JoinHandle,
    time::Instant,
};
use zbus::{Connection, OwnedVariant, interface, message::Header};

use crate::{
    audio::{Recorder, Source, has_speech},
    config, llm,
    session::{Action, Context, Event, Kind, Selection, Signal, State, step},
    stt::Transcriber,
    worker::{Job, Stop},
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

fn kind_of(context: &HashMap<String, OwnedVariant>) -> Kind {
    if text_of(context, "mode") == "rewrite" {
        Kind::Rewrite(Selection(text_of(context, "selection")))
    } else {
        Kind::Dictate(context_of(context))
    }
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
            kind: kind_of(&context),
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
    transcriber: Transcriber,
    refiner: Option<llm::Client>,
    rewriter: Option<llm::Client>,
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
    log::info!("serving {NAME} at {PATH}");

    let transcriber = Arc::new(transcriber);
    let refiner = refiner.map(Arc::new);
    let rewriter = rewriter.map(Arc::new);
    let mut state = State::Idle;
    let mut capture: Option<Recorder> = None;
    let mut transcription: Option<JoinHandle<()>> = None;
    let mut refinement: Option<JoinHandle<()>> = None;
    let mut recording_since = Instant::now();
    let mut watchdog = tokio::time::interval(WATCHDOG_PERIOD);

    let mut transcribing_id = None;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut ready = transcriber.ready();
    loop {
        let event = tokio::select! {
            event = inbox.recv() => match event {
                Some(event) => event,
                None => break,
            },
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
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
            changed = async {
                match ready.as_mut() {
                    Some(ready) => ready.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                if changed.is_err() {
                    ready = None;
                } else if let Some((id, owner)) = session(&state) {
                    emit(&connection, &owner, id, Signal::Loading(!is_ready(&ready))).await;
                }
                continue;
            }
        };
        let starting = matches!(event, Event::Start { .. });
        if starting {
            transcriber.want();
        }
        let (next, actions) = step(state.clone(), event);
        let id = match &next {
            State::Idle => 0,
            State::Recording { id, .. }
            | State::Transcribing { id, .. }
            | State::Refining { id, .. } => *id,
        };
        if next != state {
            log::debug!("{state:?} -> {next:?}");
        }
        let stopped_recording =
            matches!(state, State::Recording { .. }) && matches!(next, State::Transcribing { .. });
        state = next;
        let mut late = vec![];
        if (starting || stopped_recording) && !is_ready(&ready) {
            late.extend(session(&state));
        }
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
                    if let Some(job) = transcribing_id.take() {
                        transcriber.abort(job);
                    }
                }
                Action::BeginTranscription => {
                    let recorder = capture.take();
                    let before = match &state {
                        State::Transcribing {
                            kind: Kind::Dictate(context),
                            ..
                        } => context.before.clone(),
                        _ => String::new(),
                    };
                    transcribing_id = Some(id);
                    let transcriber = transcriber.clone();
                    let events = events.clone();
                    transcription = Some(tokio::spawn(async move {
                        let (outcome, cut_short) =
                            match transcribe(id, recorder, &transcriber, &before).await {
                                Ok((candidates, cut_short)) => (Ok(candidates), cut_short),
                                Err(e) => (Err(format!("{e:#}")), false),
                            };
                        let _ = events.send(Event::Finished {
                            id,
                            outcome,
                            cut_short,
                        });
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
                            log::warn!("refinement failed: {e:#}");
                        }
                        let outcome = outcome.map_err(|e| format!("{e:#}"));
                        let _ = events.send(Event::Refined { id, outcome });
                    }));
                }
                Action::BeginRewrite {
                    selection,
                    instruction,
                } => {
                    let rewriter = rewriter.clone();
                    let events = events.clone();
                    refinement = Some(tokio::spawn(async move {
                        let outcome = match rewriter {
                            Some(rewriter) => rewriter.rewrite(&selection.0, &instruction).await,
                            None => Err(anyhow::anyhow!("書き換えの LLM が設定されていません")),
                        };
                        if let Err(e) = &outcome {
                            log::warn!("rewrite failed: {e:#}");
                        }
                        let outcome = outcome.map_err(|e| format!("{e:#}"));
                        let _ = events.send(Event::Refined { id, outcome });
                    }));
                }
                Action::Emit { to, id, signal } => emit(&connection, &to, id, signal).await,
            }
        }
        for (id, owner) in late {
            emit(&connection, &owner, id, Signal::Loading(true)).await;
        }
    }
    drop(transcription);
    transcriber.shutdown().await;
    log::info!("stopped");
    Ok(())
}

async fn transcribe(
    job: Job,
    recorder: Option<Recorder>,
    transcriber: &Transcriber,
    before: &str,
) -> Result<(Vec<String>, bool)> {
    let recorder = recorder.ok_or_else(|| anyhow::anyhow!("no capture"))?;
    let samples = tokio::task::spawn_blocking(move || recorder.finish()).await??;
    if !has_speech(&samples) {
        return Ok((vec![], false));
    }
    let heard = transcriber.transcribe(job, samples, before).await?;
    let cut_short = heard.stop != Stop::Complete;
    if cut_short {
        log::warn!("the transcription was cut short ({:?})", heard.stop);
    }
    let candidates = if heard.text.is_empty() {
        vec![]
    } else {
        vec![heard.text]
    };
    Ok((candidates, cut_short))
}

fn session(state: &State) -> Option<(u64, String)> {
    match state {
        State::Idle => None,
        State::Recording { id, owner, .. } | State::Transcribing { id, owner, .. } => {
            Some((*id, owner.clone()))
        }
        State::Refining { .. } => None,
    }
}

fn is_ready(ready: &Option<tokio::sync::watch::Receiver<bool>>) -> bool {
    ready.as_ref().is_none_or(|r| *r.borrow())
}

async fn emit(connection: &Connection, to: &str, id: u64, signal: Signal) {
    let result = match signal {
        Signal::Transcribing => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Transcribing", &(id,))
                .await
        }
        Signal::Loading(loading) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Loading", &(id, loading))
                .await
        }
        Signal::Instruction(text) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Instruction", &(id, text))
                .await
        }
        Signal::Candidates(candidates) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Candidates", &(id, candidates))
                .await
        }
        Signal::Notice(message) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Notice", &(id, message))
                .await
        }
        Signal::Failed(message) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Failed", &(id, message))
                .await
        }
    };
    if let Err(e) = result {
        log::warn!("emitting a signal to {to} failed: {e}");
    }
}

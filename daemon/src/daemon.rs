use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::Result;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::Instant,
};
use zbus::{Connection, OwnedVariant, interface, message::Header};

use crate::{
    audio::{Recorder, Source, has_speech},
    config::{self, SttEntry},
    llm,
    scores::Store,
    session::{Action, Audio, Context, Event, Heard, Kind, Selection, Signal, State, step},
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
    inbox: mpsc::UnboundedSender<Input>,
}

impl Interface {
    fn event(&self, event: Event) {
        let _ = self.inbox.send(Input::Event(event));
    }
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
        let _ = self.inbox.send(Input::Start {
            id: session,
            owner,
            kind: kind_of(&context),
        });
    }

    async fn stop(&self, session: u64) {
        self.event(Event::Stop { id: session });
    }

    async fn cancel(&self, session: u64) {
        self.event(Event::Cancel { id: session });
    }

    async fn more(&self, session: u64) {
        self.event(Event::More { id: session });
    }

    async fn choose(&self, session: u64, index: u32) {
        self.event(Event::Choose {
            id: session,
            index: index as usize,
        });
    }
}

/// What the loop is told; a start needs the order of the transcriptions, which only the loop can compute.
pub enum Input {
    Start { id: u64, owner: String, kind: Kind },
    Event(Event),
}

struct Running {
    name: String,
    job: Job,
    task: JoinHandle<()>,
}

pub async fn serve(
    source: Source,
    entries: Vec<SttEntry>,
    transcribers: HashMap<String, Transcriber>,
    mut scores: Store,
    refiner: Option<llm::Client>,
    rewriter: Option<llm::Client>,
    limits: config::Recording,
) -> Result<()> {
    let (inbox_tx, mut inbox) = mpsc::unbounded_channel();
    let connection = zbus::connection::Builder::session()
        .name(NAME)
        .serve_at(
            PATH,
            Interface {
                inbox: inbox_tx.clone(),
            },
        )
        .build()
        .await?;
    log::info!("serving {NAME} at {PATH}");

    let events = Events(inbox_tx);
    let transcribers: HashMap<_, _> = transcribers
        .into_iter()
        .map(|(name, transcriber)| (name, Arc::new(transcriber)))
        .collect();
    let refiner = refiner.map(Arc::new);
    let rewriter = rewriter.map(Arc::new);
    let mut state = State::Idle;
    let mut capture: Option<Recorder> = None;
    let mut transcriptions: Vec<Running> = vec![];
    let mut refinement: Option<JoinHandle<()>> = None;
    let mut recording_since = Instant::now();
    let mut watchdog = tokio::time::interval(WATCHDOG_PERIOD);

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut ready: Option<watch::Receiver<bool>> = None;
    loop {
        let input = tokio::select! {
            input = inbox.recv() => match input {
                Some(input) => input,
                None => break,
            },
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
            _ = watchdog.tick() => match (&state, &capture) {
                (State::Recording { id, .. }, Some(recorder)) => {
                    let id = *id;
                    if recording_since.elapsed().as_secs_f64() >= limits.max_seconds {
                        Input::Event(Event::LimitReached { id })
                    } else if recorder.silent_for(limits.silence_seconds) {
                        Input::Event(Event::SilenceDetected { id })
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
        let starting = matches!(input, Input::Start { .. });
        let event = match input {
            Input::Start { id, owner, kind } => {
                let order = config::order(&entries, |name| scores.score(name));
                let first = &transcribers[&order[0]];
                first.want();
                ready = first.ready();
                if let Some(ready) = ready.as_mut() {
                    ready.borrow_and_update();
                }
                Event::Start {
                    id,
                    owner,
                    kind,
                    order,
                }
            }
            Input::Event(event) => event,
        };
        let (next, actions) = step(state.clone(), event);
        let id = session_id(&next);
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
                    Err(e) => events.send(Event::CaptureFailed {
                        id,
                        message: format!("{e:#}"),
                    }),
                },
                Action::DropCapture => capture = None,
                Action::AbortTranscriptions => {
                    for running in transcriptions.drain(..) {
                        running.task.abort();
                        transcribers[&running.name].abort(running.job);
                    }
                }
                Action::BeginTranscription { name } => {
                    transcriptions.retain(|running| !running.task.is_finished());
                    let recorder = capture.take();
                    let before = match &state {
                        State::Transcribing {
                            kind: Kind::Dictate(context),
                            ..
                        } => context.before.clone(),
                        _ => String::new(),
                    };
                    let transcriber = transcribers[&name].clone();
                    let events = events.clone();
                    transcriptions.push(Running {
                        name: name.clone(),
                        job: id,
                        task: tokio::spawn(async move {
                            let outcome = first_heard(id, recorder, &transcriber, &before).await;
                            events.heard(id, name, outcome);
                        }),
                    });
                }
                Action::BeginTranscriptions {
                    names,
                    audio,
                    before,
                } => {
                    transcriptions.retain(|running| !running.task.is_finished());
                    for name in names {
                        let transcriber = transcribers[&name].clone();
                        transcriber.want();
                        let events = events.clone();
                        let (audio, before) = (audio.clone(), before.clone());
                        transcriptions.push(Running {
                            name: name.clone(),
                            job: id,
                            task: tokio::spawn(async move {
                                let outcome = transcribe(id, &transcriber, audio, &before).await;
                                events.heard(id, name, outcome);
                            }),
                        });
                    }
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
                        events.send(Event::Refined { id, outcome });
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
                        events.send(Event::Refined { id, outcome });
                    }));
                }
                Action::Learn { names } => scores.credit(&names),
                Action::Emit { to, id, signal } => emit(&connection, &to, id, signal).await,
            }
        }
        for (id, owner) in late {
            emit(&connection, &owner, id, Signal::Loading(true)).await;
        }
    }
    drop(transcriptions);
    for transcriber in transcribers.values() {
        transcriber.shutdown().await;
    }
    log::info!("stopped");
    Ok(())
}

#[derive(Clone)]
struct Events(mpsc::UnboundedSender<Input>);

impl Events {
    fn send(&self, event: Event) {
        let _ = self.0.send(Input::Event(event));
    }

    fn heard(&self, id: u64, name: String, outcome: Result<Heard>) {
        if let Err(e) = &outcome {
            log::warn!("the transcription {name} failed: {e:#}");
        }
        self.send(Event::Heard {
            id,
            name,
            outcome: outcome.map_err(|e| format!("{e:#}")),
        });
    }
}

/// The first transcription reads the recording to its end, and nothing heard is a result with no text.
async fn first_heard(
    job: Job,
    recorder: Option<Recorder>,
    transcriber: &Transcriber,
    before: &str,
) -> Result<Heard> {
    let recorder = recorder.ok_or_else(|| anyhow::anyhow!("no capture"))?;
    let samples = tokio::task::spawn_blocking(move || recorder.finish()).await??;
    let audio = Audio(samples.into());
    if !has_speech(&audio.0) {
        return Ok(Heard {
            text: String::new(),
            cut_short: false,
            audio,
        });
    }
    transcribe(job, transcriber, audio, before).await
}

async fn transcribe(
    job: Job,
    transcriber: &Transcriber,
    audio: Audio,
    before: &str,
) -> Result<Heard> {
    let transcript = transcriber
        .transcribe(job, audio.0.to_vec(), before)
        .await?;
    let cut_short = transcript.stop != Stop::Complete;
    if cut_short {
        log::warn!("the transcription was cut short ({:?})", transcript.stop);
    }
    Ok(Heard {
        text: transcript.text,
        cut_short,
        audio,
    })
}

fn session_id(state: &State) -> u64 {
    match state {
        State::Idle => 0,
        State::Recording { id, .. }
        | State::Transcribing { id, .. }
        | State::Rewriting { id, .. } => *id,
        State::Choosing(choosing) => choosing.id,
    }
}

fn session(state: &State) -> Option<(u64, String)> {
    match state {
        State::Recording { id, owner, .. } | State::Transcribing { id, owner, .. } => {
            Some((*id, owner.clone()))
        }
        State::Idle | State::Rewriting { .. } | State::Choosing(_) => None,
    }
}

fn is_ready(ready: &Option<watch::Receiver<bool>>) -> bool {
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
        Signal::Label(index, label) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Label", &(id, index as u32, label))
                .await
        }
        Signal::Pending(count) => {
            connection
                .emit_signal(Some(to), PATH, NAME, "Pending", &(id, count as u32))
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

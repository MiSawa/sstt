use std::time::Duration;

use anyhow::Result;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    task::JoinHandle,
    time::Instant,
};
use zbus::{Connection, interface, message::Header};

use crate::{
    audio::{Recorder, Source, has_speech},
    config,
    session::{Action, Event, Signal, State, step},
    stt::Transcriber,
    worker::Job,
};

pub const NAME: &str = "dev.sstt.Daemon1";
const WATCHDOG_PERIOD: Duration = Duration::from_millis(250);

pub const PATH: &str = "/dev/sstt/Daemon1";

pub struct Interface {
    events: mpsc::UnboundedSender<Event>,
}

#[interface(name = "dev.sstt.Daemon1")]
impl Interface {
    async fn start(&self, session: u64, #[zbus(header)] header: Header<'_>) {
        let owner = header.sender().map(|s| s.to_string()).unwrap_or_default();
        let _ = self.events.send(Event::Start { id: session, owner });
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

    let transcriber = std::sync::Arc::new(transcriber);
    let mut state = State::Idle;
    let mut capture: Option<Recorder> = None;
    let mut transcription: Option<JoinHandle<()>> = None;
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
            State::Recording { id, .. } | State::Transcribing { id, .. } => *id,
        };
        if next != state {
            eprintln!("sstt-daemon: {state:?} -> {next:?}");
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
                    transcribing_id = Some(id);
                    let transcriber = transcriber.clone();
                    let events = events.clone();
                    transcription = Some(tokio::spawn(async move {
                        let outcome = transcribe(id, recorder, &transcriber)
                            .await
                            .map_err(|e| format!("{e:#}"));
                        let _ = events.send(Event::Finished { id, outcome });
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
    eprintln!("sstt-daemon: stopped");
    Ok(())
}

async fn transcribe(
    job: Job,
    recorder: Option<Recorder>,
    transcriber: &Transcriber,
) -> Result<Vec<String>> {
    let recorder = recorder.ok_or_else(|| anyhow::anyhow!("no capture"))?;
    let samples = tokio::task::spawn_blocking(move || recorder.finish()).await??;
    if !has_speech(&samples) {
        return Ok(vec![]);
    }
    let text = transcriber.transcribe(job, samples).await?;
    Ok(if text.is_empty() { vec![] } else { vec![text] })
}

fn session(state: &State) -> Option<(u64, String)> {
    match state {
        State::Idle => None,
        State::Recording { id, owner } | State::Transcribing { id, owner } => {
            Some((*id, owner.clone()))
        }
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

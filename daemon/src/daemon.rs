use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::Instant,
};
use zbus::{Connection, OwnedVariant, interface, message::Header};

use crate::{
    audio::{Recorder, Source, TARGET_RATE, Tap, has_speech},
    config::{self, SttEntry},
    interim::Interim,
    llm,
    scores::Store,
    session::{Action, Audio, Context, Event, Kind, Selection, Signal, State, Transcribed, step},
    stt::Transcriber,
    worker::{Job, READING, Stop},
};

pub const NAME: &str = "dev.sstt.Daemon1";
const WATCHDOG_PERIOD: Duration = Duration::from_millis(250);
/// A reading that runs longer than this is aborted, so that a worker that hangs is killed and started again. A
/// reading of the longest recording takes about 5 s.
const READING_DEADLINE: Duration = Duration::from_secs(15);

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

fn flag_of(context: &HashMap<String, OwnedVariant>, key: &str) -> bool {
    context
        .get(key)
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or_default()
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
            interim: flag_of(&context, "interim"),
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
    Start {
        id: u64,
        owner: String,
        kind: Kind,
        interim: bool,
    },
    Event(Event),
    /// A reading of the recording so far ended; `Ok(None)` when it held no speech.
    Reading {
        session: u64,
        name: String,
        outcome: Result<Option<String>>,
    },
}

/// The readings of the recording so far, for the session that is recording. A worker holds one job waiting, so at
/// most one reading is out at a transcriber. A reading is only aborted when it is over its deadline, never at a stop, a cancel or a start.
#[derive(Default)]
struct Readings {
    asked: bool,
    session: u64,
    interim: Interim,
    out: HashSet<String>,
    jobs: u64,
}

impl Readings {
    fn begin(&mut self, session: u64, asked: bool) {
        self.asked = asked;
        self.session = session;
        self.interim = Interim::default();
    }

    /// Reads the recording so far when one is due, on the first transcription of the session, and only while the
    /// session is recording: a final that waits at the worker is never replaced by a reading.
    fn start(
        &mut self,
        state: &State,
        recorder: &Recorder,
        transcribers: &HashMap<String, Arc<Transcriber>>,
        awaited: &Awaited,
        events: &Events,
    ) {
        let State::Recording {
            id,
            kind: Kind::Dictate(context),
            order,
            ..
        } = state
        else {
            return;
        };
        let name = &order[0];
        let transcriber = &transcribers[name];
        if !self.asked
            || *id != self.session
            || !transcriber.is_worker()
            || !awaited.is_ready()
            || self.out.contains(name)
        {
            return;
        }
        let tap = recorder.tap();
        let samples = tap.len_16k();
        if !self.interim.due(samples) {
            return;
        }
        self.interim.begin(samples);
        self.jobs += 1;
        let job = READING | self.jobs;
        self.out.insert(name.clone());
        let (session, name) = (*id, name.clone());
        let (transcriber, events) = (transcriber.clone(), events.clone());
        let before = context.before.clone();
        tokio::spawn(async move {
            let outcome = read_so_far(job, tap, &transcriber, &before).await;
            events.send_input(Input::Reading {
                session,
                name,
                outcome,
            });
        });
    }

    /// What a reading heard, as the agreed beginning and the rest, when it is still of use.
    fn heard(
        &mut self,
        state: &State,
        session: u64,
        name: &str,
        outcome: Result<Option<String>>,
    ) -> Option<(u64, String, String, String)> {
        self.out.remove(name);
        let text = match outcome {
            Ok(Some(text)) => text,
            Ok(None) => return None,
            Err(e) => {
                log::debug!("an interim reading by {name} failed: {e:#}");
                return None;
            }
        };
        let owner = match state {
            State::Recording { id, owner, .. }
            | State::Finishing { id, owner, .. }
            | State::Transcribing { id, owner, .. }
                if *id == session && session == self.session =>
            {
                owner
            }
            _ => return None,
        };
        let changed = self.interim.is_new(&text);
        let (stable, tail) = self.interim.heard(text);
        changed.then_some((session, owner.clone(), stable, tail))
    }
}

/// The transcriber whose loading the session shows to its owner, and whether it has loaded.
#[derive(Default)]
struct Awaited {
    name: String,
    /// `None` for a transcriber that needs no loading.
    ready: Option<watch::Receiver<bool>>,
}

impl Awaited {
    /// Asks the transcriber to load and starts watching it.
    fn of(name: &str, transcriber: &Transcriber) -> Self {
        transcriber.want();
        let mut ready = transcriber.ready();
        if let Some(ready) = ready.as_mut() {
            ready.borrow_and_update();
        }
        Awaited {
            name: name.to_owned(),
            ready,
        }
    }

    fn is_ready(&self) -> bool {
        self.ready.as_ref().is_none_or(|r| *r.borrow())
    }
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
    let mut awaited = Awaited::default();
    let mut readings = Readings::default();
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
                        readings.start(&state, recorder, &transcribers, &awaited, &events);
                        continue;
                    }
                }
                _ => continue,
            },
            changed = async {
                match awaited.ready.as_mut() {
                    Some(ready) => ready.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                if changed.is_err() {
                    awaited.ready = None;
                } else if let Some((id, owner)) = session(&state) {
                    emit(&connection, &owner, id, Signal::Loading(!awaited.is_ready())).await;
                }
                continue;
            }
        };
        if let Input::Reading {
            session,
            name,
            outcome,
        } = input
        {
            if let Some((id, owner, stable, tail)) = readings.heard(&state, session, &name, outcome)
            {
                emit_interim(&connection, &owner, id, stable, tail).await;
            }
            continue;
        }
        let starting = matches!(input, Input::Start { .. });
        let event = match input {
            Input::Start {
                id,
                owner,
                kind,
                interim,
            } => {
                readings.begin(id, interim && matches!(kind, Kind::Dictate(_)));
                let order = config::order(&entries, |name| scores.score(name));
                awaited = Awaited::of(&order[0], &transcribers[&order[0]]);
                Event::Start {
                    id,
                    owner,
                    kind,
                    order,
                }
            }
            Input::Event(event) => event,
            Input::Reading { .. } => continue,
        };
        let (next, actions) = step(state.clone(), event);
        let id = session_id(&next);
        if next != state {
            log::debug!("{state:?} -> {next:?}");
        }
        let stopped_recording =
            matches!(state, State::Recording { .. }) && matches!(next, State::Finishing { .. });
        state = next;
        let mut late = vec![];
        if (starting || stopped_recording) && !awaited.is_ready() {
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
                Action::FinishCapture => {
                    let recorder = capture.take();
                    let events = events.clone();
                    tokio::spawn(async move {
                        let audio = match finish(recorder).await {
                            Ok(audio) => audio,
                            Err(e) => {
                                events.send(Event::CaptureFailed {
                                    id,
                                    message: format!("{e:#}"),
                                });
                                return;
                            }
                        };
                        events.send(Event::Captured { id, audio });
                    });
                }
                Action::BeginTranscription {
                    name,
                    audio,
                    before,
                } => {
                    transcriptions.retain(|running| !running.task.is_finished());
                    let transcriber = &transcribers[&name];
                    if awaited.name != name {
                        awaited = Awaited::of(&name, transcriber);
                        if let Some((id, owner)) = session(&state) {
                            let loading = Signal::Loading(!awaited.is_ready());
                            emit(&connection, &owner, id, loading).await;
                        }
                    }
                    transcriptions.push(begin(id, name, transcriber, audio, before, &events));
                }
                Action::BeginTranscriptions {
                    names,
                    audio,
                    before,
                } => {
                    transcriptions.retain(|running| !running.task.is_finished());
                    for name in names {
                        let transcriber = &transcribers[&name];
                        transcriber.want();
                        let (audio, before) = (audio.clone(), before.clone());
                        transcriptions.push(begin(id, name, transcriber, audio, before, &events));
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

    fn send_input(&self, input: Input) {
        let _ = self.0.send(input);
    }

    fn heard(&self, id: u64, name: String, outcome: Result<Transcribed>) {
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

/// Reads the recording to its end, off the event loop; `None` when it holds no speech.
async fn finish(recorder: Option<Recorder>) -> Result<Option<Audio>> {
    let recorder = recorder.ok_or_else(|| anyhow::anyhow!("no capture"))?;
    let samples = tokio::task::spawn_blocking(move || recorder.finish()).await??;
    Ok(has_speech(&samples).then(|| Audio(samples.into())))
}

/// Runs the transcription `name` on `audio` and sends its result to the loop.
fn begin(
    job: Job,
    name: String,
    transcriber: &Arc<Transcriber>,
    audio: Audio,
    before: String,
    events: &Events,
) -> Running {
    let (transcriber, events) = (transcriber.clone(), events.clone());
    Running {
        name: name.clone(),
        job,
        task: tokio::spawn(async move {
            let outcome = transcribe(job, &transcriber, audio, &before).await;
            events.heard(job, name, outcome);
        }),
    }
}

/// Waits for `work`; when it is still running after `limit`, calls `overdue` once and goes on waiting for it.
async fn within<T>(limit: Duration, work: impl Future<Output = T>, overdue: impl FnOnce()) -> T {
    let mut work = std::pin::pin!(work);
    match tokio::time::timeout(limit, work.as_mut()).await {
        Ok(done) => done,
        Err(_) => {
            overdue();
            work.await
        }
    }
}

/// Reads what the recording holds now. A copy of the audio is made off the event loop, and one with no speech in it
/// is not read, as the final does not read it.
async fn read_so_far(
    job: Job,
    tap: Tap,
    transcriber: &Transcriber,
    before: &str,
) -> Result<Option<String>> {
    let started = Instant::now();
    let samples = tokio::task::spawn_blocking(move || tap.snapshot()).await??;
    let seconds = samples.len() as f64 / f64::from(TARGET_RATE);
    if !has_speech(&samples) {
        log::debug!("interim reading skipped: {seconds:.1} s of audio has no speech");
        return Ok(None);
    }
    let reading = transcriber.transcribe(job, samples, before);
    let text = within(READING_DEADLINE, reading, || {
        log::warn!(
            "an interim reading of {seconds:.1} s of audio is still running after {} s; aborting it",
            READING_DEADLINE.as_secs()
        );
        transcriber.abort(job);
    })
    .await?
    .text;
    log::debug!(
        "interim reading: {seconds:.1} s of audio, {} chars, {:.2} s",
        text.chars().count(),
        started.elapsed().as_secs_f64()
    );
    Ok(Some(text))
}

async fn transcribe(
    job: Job,
    transcriber: &Transcriber,
    audio: Audio,
    before: &str,
) -> Result<Transcribed> {
    let transcript = transcriber
        .transcribe(job, audio.0.to_vec(), before)
        .await?;
    let cut_short = transcript.stop != Stop::Complete;
    if cut_short {
        log::warn!("the transcription was cut short ({:?})", transcript.stop);
    }
    Ok(Transcribed {
        text: transcript.text,
        cut_short,
    })
}

fn session_id(state: &State) -> u64 {
    match state {
        State::Idle => 0,
        State::Recording { id, .. }
        | State::Finishing { id, .. }
        | State::Transcribing { id, .. }
        | State::Rewriting { id, .. } => *id,
        State::Choosing(choosing) => choosing.id,
    }
}

fn session(state: &State) -> Option<(u64, String)> {
    match state {
        State::Recording { id, owner, .. }
        | State::Finishing { id, owner, .. }
        | State::Transcribing { id, owner, .. } => Some((*id, owner.clone())),
        State::Idle | State::Rewriting { .. } | State::Choosing(_) => None,
    }
}

async fn emit_interim(connection: &Connection, to: &str, id: u64, stable: String, tail: String) {
    if let Err(e) = connection
        .emit_signal(Some(to), PATH, NAME, "Interim", &(id, stable, tail))
        .await
    {
        log::warn!("emitting a signal to {to} failed: {e}");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(id: u64) -> State {
        State::Recording {
            id,
            owner: ":1.5".into(),
            kind: Kind::Dictate(Context::default()),
            order: vec!["haas".into()],
        }
    }

    fn finishing(id: u64) -> State {
        State::Finishing {
            id,
            owner: ":1.5".into(),
            kind: Kind::Dictate(Context::default()),
            order: vec!["haas".into()],
        }
    }

    fn transcribing(id: u64) -> State {
        State::Transcribing {
            id,
            owner: ":1.5".into(),
            kind: Kind::Dictate(Context::default()),
            audio: Audio(Arc::from(vec![])),
            order: vec!["haas".into()],
            empty: 0,
            failed: vec![],
        }
    }

    fn readings(session: u64) -> Readings {
        let mut readings = Readings::default();
        readings.begin(session, true);
        readings.out.insert("haas".into());
        readings
    }

    fn text(s: &str) -> Result<Option<String>> {
        Ok(Some(s.into()))
    }

    #[test]
    fn a_reading_while_recording_or_transcribing_is_sent_to_the_owner_and_frees_the_transcriber() {
        for state in [recording(3), finishing(3), transcribing(3)] {
            let mut readings = readings(3);
            assert_eq!(
                readings.heard(&state, 3, "haas", text("ask not")),
                Some((3, ":1.5".into(), String::new(), "ask not".into()))
            );
            assert!(readings.out.is_empty());
        }
    }

    #[test]
    fn a_reading_of_another_session_or_a_finished_one_is_dropped_but_frees_the_transcriber() {
        for (state, session) in [
            (recording(4), 3),
            (State::Idle, 3),
            (
                State::Rewriting {
                    id: 3,
                    owner: ":1.5".into(),
                },
                3,
            ),
        ] {
            let mut readings = readings(3);
            assert_eq!(
                readings.heard(&state, session, "haas", text("ask not")),
                None
            );
            assert!(readings.out.is_empty());
        }
        let mut readings = readings(4);
        assert_eq!(readings.heard(&recording(3), 3, "haas", text("old")), None);
    }

    #[test]
    fn a_failed_or_silent_reading_sends_nothing_and_frees_the_transcriber() {
        for outcome in [
            Ok(None),
            Err(anyhow::anyhow!("superseded by a newer request")),
        ] {
            let mut readings = readings(3);
            assert_eq!(readings.heard(&recording(3), 3, "haas", outcome), None);
            assert!(readings.out.is_empty());
        }
    }

    #[test]
    fn a_reading_that_gives_the_same_text_again_sends_nothing() {
        let mut readings = readings(3);
        let state = recording(3);
        assert!(
            readings
                .heard(&state, 3, "haas", text("ask not what"))
                .is_some()
        );
        assert_eq!(
            readings.heard(&state, 3, "haas", text("ask not what")),
            None
        );
        assert_eq!(
            readings.heard(&state, 3, "haas", text("ask not what you")),
            Some((3, ":1.5".into(), "ask not what".into(), " you".into()))
        );
    }

    #[test]
    fn a_new_session_starts_with_no_earlier_reading() {
        let mut readings = readings(3);
        readings.heard(&recording(3), 3, "haas", text("ask not what"));
        readings.begin(4, true);
        assert_eq!(
            readings.heard(&recording(4), 4, "haas", text("ask not what")),
            Some((4, ":1.5".into(), String::new(), "ask not what".into()))
        );
    }
    #[tokio::test]
    async fn work_that_ends_in_time_is_not_overdue() {
        let overdue = std::cell::Cell::new(0);
        let done = within(Duration::from_secs(5), async { 7 }, || overdue.set(1)).await;
        assert_eq!((done, overdue.get()), (7, 0));
    }

    #[tokio::test]
    async fn work_over_its_limit_is_called_overdue_once_and_still_awaited() {
        let overdue = std::cell::Cell::new(0);
        let work = async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            "late"
        };
        let started = std::time::Instant::now();
        let done = within(Duration::from_millis(30), work, || {
            overdue.set(overdue.get() + 1)
        })
        .await;
        assert_eq!((done, overdue.get()), ("late", 1));
        assert!(started.elapsed() >= Duration::from_millis(120));
    }
}

use std::{fmt, sync::Arc};

#[derive(Clone, Default, PartialEq)]
pub struct Context {
    pub before: String,
    pub after: String,
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Context(..)")
    }
}

#[derive(Clone, PartialEq)]
pub struct Selection(pub String);

impl fmt::Debug for Selection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Selection(..)")
    }
}

/// What was recorded, kept for the transcriptions that have not run yet.
#[derive(Clone)]
pub struct Audio(pub Arc<[f32]>);

impl fmt::Debug for Audio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Audio({} samples)", self.0.len())
    }
}

impl PartialEq for Audio {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Dictate(Context),
    Rewrite(Selection),
}

/// A text shown to the user, the transcriptions that heard it and the
/// transcription the LLM refined it from.
#[derive(Clone, PartialEq)]
pub struct Candidate {
    pub text: String,
    pub heard_by: Vec<String>,
    pub refined_from: Option<String>,
}

impl Candidate {
    fn heard(text: String, name: String) -> Self {
        Candidate {
            text,
            heard_by: vec![name],
            refined_from: None,
        }
    }

    fn refined(text: String, from: String) -> Self {
        Candidate {
            text,
            heard_by: vec![],
            refined_from: Some(from),
        }
    }

    fn sources(&self) -> Vec<String> {
        let mut names = self.heard_by.clone();
        if let Some(from) = &self.refined_from
            && !names.contains(from)
        {
            names.push(from.clone());
        }
        names
    }
}

impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Candidate(.., {:?}, {:?})",
            self.heard_by, self.refined_from
        )
    }
}

/// The names of what gave the candidate, as shown next to it.
fn label(candidate: &Candidate) -> String {
    let mut parts = vec![];
    if let Some(from) = &candidate.refined_from {
        parts.push(format!("LLM（{from}）"));
    }
    parts.extend(candidate.heard_by.iter().cloned());
    parts.join(", ")
}

/// The transcriptions after the first.
#[derive(Debug, Clone, PartialEq)]
pub enum Rest {
    NotAsked(Vec<String>),
    /// The names still outstanding; empty once every one has arrived.
    Running(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choosing {
    pub id: u64,
    pub owner: String,
    pub context: Context,
    pub audio: Audio,
    /// Exactly what was emitted, in the order emitted.
    pub candidates: Vec<Candidate>,
    pub rest: Rest,
    /// Transcriptions that returned a result, an empty one included.
    pub heard: usize,
    pub refining: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Idle,
    Recording {
        id: u64,
        owner: String,
        kind: Kind,
        order: Vec<String>,
    },
    /// The recording is being read to its end.
    Finishing {
        id: u64,
        owner: String,
        kind: Kind,
        order: Vec<String>,
    },
    /// `order[0]` is running on `audio`; the names after it have not been asked.
    Transcribing {
        id: u64,
        owner: String,
        kind: Kind,
        audio: Audio,
        order: Vec<String>,
        /// Transcriptions of this session that returned an empty text.
        empty: usize,
        /// Transcriptions of this session that failed, in the order tried.
        failed: Vec<String>,
    },
    Rewriting {
        id: u64,
        owner: String,
    },
    Choosing(Choosing),
}

/// What a transcription returned.
#[derive(Clone, PartialEq)]
pub struct Transcribed {
    pub text: String,
    pub cut_short: bool,
}

impl fmt::Debug for Transcribed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Transcribed(.., {:?})", self.cut_short)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Start {
        id: u64,
        owner: String,
        kind: Kind,
        order: Vec<String>,
    },
    Stop {
        id: u64,
    },
    LimitReached {
        id: u64,
    },
    SilenceDetected {
        id: u64,
    },
    /// The user threw the session away.
    Cancel {
        id: u64,
    },
    CaptureFailed {
        id: u64,
        message: String,
    },
    /// The user asked for the other transcriptions.
    More {
        id: u64,
    },
    /// The user committed the candidate at `index`.
    Choose {
        id: u64,
        index: usize,
    },
    /// The recording was read to its end; `None` when it holds no speech.
    Captured {
        id: u64,
        audio: Option<Audio>,
    },
    /// A transcription finished; the one in `order[0]` is the one the session waits for.
    Heard {
        id: u64,
        name: String,
        outcome: Result<Transcribed, String>,
    },
    Refined {
        id: u64,
        outcome: Result<Vec<String>, String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Signal {
    Transcribing,
    Loading(bool),
    Instruction(String),
    Candidates(Vec<(String, String)>),
    Label(usize, String),
    Pending(usize),
    Notice(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    OpenCapture,
    DropCapture,
    /// Read the recording to its end.
    FinishCapture,
    /// Run the transcription the session waits for.
    BeginTranscription {
        name: String,
        audio: Audio,
        before: String,
    },
    /// Run these concurrently on audio already captured.
    BeginTranscriptions {
        names: Vec<String>,
        audio: Audio,
        before: String,
    },
    AbortTranscriptions,
    BeginRefinement {
        raw: String,
        context: Context,
    },
    BeginRewrite {
        selection: Selection,
        instruction: String,
    },
    AbortRefinement,
    /// The user committed a text that all of these transcriptions gave.
    Learn {
        names: Vec<String>,
    },
    Emit {
        to: String,
        id: u64,
        signal: Signal,
    },
}

pub const CUT_SHORT: &str = "途中で切れた恐れがあります";
pub const EMPTY_REWRITE: &str = "書き換えの結果が空でした";

pub fn failed_notice(name: &str) -> String {
    format!("{name} の文字起こしに失敗しました")
}

fn emit(to: &str, id: u64, signal: Signal) -> Action {
    Action::Emit {
        to: to.to_owned(),
        id,
        signal,
    }
}

fn teardown(state: &State) -> Vec<Action> {
    match state {
        State::Idle => vec![],
        State::Recording { .. } => vec![Action::DropCapture],
        State::Finishing { .. } => vec![],
        State::Transcribing { .. } => vec![Action::AbortTranscriptions],
        State::Rewriting { .. } => vec![Action::AbortRefinement],
        State::Choosing(choosing) => {
            let mut actions = vec![];
            if matches!(&choosing.rest, Rest::Running(outstanding) if !outstanding.is_empty()) {
                actions.push(Action::AbortTranscriptions);
            }
            if choosing.refining {
                actions.push(Action::AbortRefinement);
            }
            actions
        }
    }
}

/// The text before the cursor that a transcription is given; a rewrite has none.
fn before_of(kind: &Kind) -> String {
    match kind {
        Kind::Dictate(context) => context.before.clone(),
        Kind::Rewrite(_) => String::new(),
    }
}

fn current_id(state: &State) -> Option<u64> {
    match state {
        State::Idle => None,
        State::Recording { id, .. }
        | State::Finishing { id, .. }
        | State::Transcribing { id, .. }
        | State::Rewriting { id, .. } => Some(*id),
        State::Choosing(choosing) => Some(choosing.id),
    }
}

/// Calls and results for any id but the current session's leave the state alone.
pub fn step(state: State, event: Event) -> (State, Vec<Action>) {
    match (state, event) {
        (
            state,
            Event::Start {
                id,
                owner,
                kind,
                order,
            },
        ) => {
            let mut actions = teardown(&state);
            actions.push(Action::OpenCapture);
            (
                State::Recording {
                    id,
                    owner,
                    kind,
                    order,
                },
                actions,
            )
        }
        (
            State::Recording {
                id,
                owner,
                kind,
                order,
            },
            Event::Stop { id: stop }
            | Event::LimitReached { id: stop }
            | Event::SilenceDetected { id: stop },
        ) if id == stop => (
            State::Finishing {
                id,
                owner: owner.clone(),
                kind,
                order,
            },
            vec![
                emit(&owner, id, Signal::Transcribing),
                Action::FinishCapture,
            ],
        ),
        (
            State::Finishing {
                id,
                owner,
                kind,
                order,
            },
            Event::Captured { id: done, audio },
        ) if id == done => match audio {
            Some(audio) => {
                let begin = Action::BeginTranscription {
                    name: order[0].clone(),
                    audio: audio.clone(),
                    before: before_of(&kind),
                };
                (
                    State::Transcribing {
                        id,
                        owner,
                        kind,
                        audio,
                        order,
                        empty: 0,
                        failed: vec![],
                    },
                    vec![begin],
                )
            }
            None => (
                State::Idle,
                vec![emit(&owner, id, Signal::Candidates(vec![]))],
            ),
        },
        (
            State::Recording { id, owner, .. } | State::Finishing { id, owner, .. },
            Event::CaptureFailed {
                id: failed,
                message,
            },
        ) if id == failed => (State::Idle, vec![emit(&owner, id, Signal::Failed(message))]),
        (state, Event::Cancel { id: cancel }) if current_id(&state) == Some(cancel) => {
            let actions = teardown(&state);
            (State::Idle, actions)
        }
        (
            state
            @ (State::Finishing { .. } | State::Transcribing { .. } | State::Rewriting { .. }),
            Event::Choose { id: chosen, .. },
        ) if current_id(&state) == Some(chosen) => {
            let actions = teardown(&state);
            (State::Idle, actions)
        }
        (State::Choosing(choosing), Event::Choose { id, index }) if choosing.id == id => {
            let mut actions = teardown(&State::Choosing(choosing.clone()));
            let chosen = choosing.candidates.get(index);
            if let Some(candidate) = chosen.filter(|_| choosing.heard >= 2) {
                actions.push(Action::Learn {
                    names: candidate.sources(),
                });
            }
            (State::Idle, actions)
        }
        (State::Choosing(mut choosing), Event::More { id }) if choosing.id == id => {
            let Rest::NotAsked(names) = &choosing.rest else {
                return (State::Choosing(choosing), vec![]);
            };
            let names = names.clone();
            let mut actions = vec![];
            if !names.is_empty() {
                actions.push(Action::BeginTranscriptions {
                    names: names.clone(),
                    audio: choosing.audio.clone(),
                    before: choosing.context.before.clone(),
                });
            }
            actions.push(emit(&choosing.owner, id, Signal::Pending(names.len())));
            choosing.rest = Rest::Running(names);
            (State::Choosing(choosing), actions)
        }
        (
            State::Transcribing {
                id,
                owner,
                kind,
                audio,
                mut order,
                mut empty,
                mut failed,
            },
            Event::Heard {
                id: done,
                name,
                outcome,
            },
        ) if id == done && name == order[0] => {
            let mut last_failure = None;
            match outcome {
                Ok(heard) if !heard.text.is_empty() => {
                    return match kind {
                        Kind::Dictate(context) => {
                            let name = order[0].clone();
                            let mut actions = vec![emit(
                                &owner,
                                id,
                                Signal::Candidates(vec![(heard.text.clone(), name.clone())]),
                            )];
                            for failed in &failed {
                                actions.push(emit(
                                    &owner,
                                    id,
                                    Signal::Notice(failed_notice(failed)),
                                ));
                            }
                            if heard.cut_short {
                                actions.push(emit(&owner, id, Signal::Notice(CUT_SHORT.into())));
                            }
                            actions.push(Action::BeginRefinement {
                                raw: heard.text.clone(),
                                context: context.clone(),
                            });
                            let choosing = Choosing {
                                id,
                                owner,
                                context,
                                audio,
                                candidates: vec![Candidate::heard(heard.text, name)],
                                rest: Rest::NotAsked(order[1..].to_vec()),
                                heard: empty + 1,
                                refining: true,
                            };
                            (State::Choosing(choosing), actions)
                        }
                        Kind::Rewrite(selection) => {
                            let instruction = heard.text;
                            (
                                State::Rewriting {
                                    id,
                                    owner: owner.clone(),
                                },
                                vec![
                                    emit(&owner, id, Signal::Instruction(instruction.clone())),
                                    Action::BeginRewrite {
                                        selection,
                                        instruction,
                                    },
                                ],
                            )
                        }
                    };
                }
                Ok(_) => empty += 1,
                Err(message) => {
                    failed.push(name);
                    last_failure = Some(message);
                }
            }
            order.remove(0);
            if let Some(next) = order.first() {
                let begin = Action::BeginTranscription {
                    name: next.clone(),
                    audio: audio.clone(),
                    before: before_of(&kind),
                };
                let state = State::Transcribing {
                    id,
                    owner,
                    kind,
                    audio,
                    order,
                    empty,
                    failed,
                };
                return (state, vec![begin]);
            }
            let signal = match last_failure {
                Some(message) if empty == 0 => Signal::Failed(message),
                _ => Signal::Candidates(vec![]),
            };
            (State::Idle, vec![emit(&owner, id, signal)])
        }
        (State::Choosing(choosing), Event::Heard { id, name, outcome }) if choosing.id == id => {
            rest_heard(choosing, name, outcome)
        }
        (State::Choosing(mut choosing), Event::Refined { id, outcome }) if choosing.id == id => {
            choosing.refining = false;
            let first = choosing.candidates[0].heard_by[0].clone();
            let mut added = vec![];
            for text in outcome.unwrap_or_default() {
                if !choosing.candidates.iter().any(|c| c.text == text) {
                    let candidate = Candidate::refined(text, first.clone());
                    added.push((candidate.text.clone(), label(&candidate)));
                    choosing.candidates.push(candidate);
                }
            }
            let actions = if added.is_empty() {
                vec![]
            } else {
                vec![emit(&choosing.owner, id, Signal::Candidates(added))]
            };
            (State::Choosing(choosing), actions)
        }
        (State::Rewriting { id, owner }, Event::Refined { id: done, outcome }) if id == done => {
            let signal = match outcome {
                Ok(candidates) if !candidates.is_empty() => Signal::Candidates(
                    candidates
                        .into_iter()
                        .map(|text| (text, String::new()))
                        .collect(),
                ),
                Ok(_) => Signal::Failed(EMPTY_REWRITE.into()),
                Err(message) => Signal::Failed(message),
            };
            (State::Idle, vec![emit(&owner, id, signal)])
        }
        (state, _) => (state, vec![]),
    }
}

fn rest_heard(
    mut choosing: Choosing,
    name: String,
    outcome: Result<Transcribed, String>,
) -> (State, Vec<Action>) {
    let id = choosing.id;
    let Rest::Running(outstanding) = &mut choosing.rest else {
        return (State::Choosing(choosing), vec![]);
    };
    let Some(at) = outstanding.iter().position(|n| *n == name) else {
        return (State::Choosing(choosing), vec![]);
    };
    outstanding.remove(at);
    let remaining = outstanding.len();
    let mut actions = vec![];
    match outcome {
        Ok(heard) => {
            choosing.heard += 1;
            if !heard.text.is_empty() {
                let same = choosing
                    .candidates
                    .iter()
                    .position(|c| c.text == heard.text);
                match same {
                    Some(at) => {
                        choosing.candidates[at].heard_by.push(name);
                        let text = label(&choosing.candidates[at]);
                        actions.push(emit(&choosing.owner, id, Signal::Label(at, text)));
                    }
                    None => {
                        actions.push(emit(
                            &choosing.owner,
                            id,
                            Signal::Candidates(vec![(heard.text.clone(), name.clone())]),
                        ));
                        choosing.candidates.push(Candidate::heard(heard.text, name));
                    }
                }
            }
        }
        Err(_) => actions.push(emit(
            &choosing.owner,
            id,
            Signal::Notice(failed_notice(&name)),
        )),
    }
    actions.push(emit(&choosing.owner, id, Signal::Pending(remaining)));
    (State::Choosing(choosing), actions)
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    static AUDIO: LazyLock<Audio> = LazyLock::new(|| Audio(Arc::from(vec![0.0f32; 160])));

    fn context() -> Context {
        Context {
            before: "before".into(),
            after: "after".into(),
        }
    }

    fn dictate() -> Kind {
        Kind::Dictate(context())
    }

    fn rewrite() -> Kind {
        Kind::Rewrite(Selection("chosen".into()))
    }

    fn order() -> Vec<String> {
        vec!["a".into(), "b".into(), "c".into()]
    }

    fn recording(id: u64) -> State {
        State::Recording {
            id,
            owner: ":1.7".into(),
            kind: dictate(),
            order: order(),
        }
    }

    fn finishing(id: u64) -> State {
        State::Finishing {
            id,
            owner: ":1.7".into(),
            kind: dictate(),
            order: order(),
        }
    }

    fn transcribing_names(id: u64, kind: Kind, names: &[&str]) -> State {
        State::Transcribing {
            id,
            owner: ":1.7".into(),
            kind,
            audio: AUDIO.clone(),
            order: names.iter().map(|s| s.to_string()).collect(),
            empty: 0,
            failed: vec![],
        }
    }

    fn transcribing(id: u64) -> State {
        transcribing_names(id, dictate(), &["a", "b", "c"])
    }

    fn transcribing_rewrite(id: u64) -> State {
        transcribing_names(id, rewrite(), &["a", "b", "c"])
    }

    /// The names tried so far: `empty` returned no text and `failed` failed, and `names` are still to run.
    fn transcribing_after(kind: Kind, empty: usize, failed: &[&str], names: &[&str]) -> State {
        let State::Transcribing {
            id,
            owner,
            kind,
            audio,
            order,
            ..
        } = transcribing_names(1, kind, names)
        else {
            unreachable!()
        };
        State::Transcribing {
            id,
            owner,
            kind,
            audio,
            order,
            empty,
            failed: failed.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn begin(name: &str) -> Action {
        Action::BeginTranscription {
            name: name.into(),
            audio: AUDIO.clone(),
            before: "before".into(),
        }
    }

    fn captured(id: u64) -> Event {
        Event::Captured {
            id,
            audio: Some(AUDIO.clone()),
        }
    }

    fn rewriting(id: u64) -> State {
        State::Rewriting {
            id,
            owner: ":1.7".into(),
        }
    }

    fn start(id: u64) -> Event {
        Event::Start {
            id,
            owner: ":1.7".into(),
            kind: dictate(),
            order: order(),
        }
    }

    fn choosing_with(
        id: u64,
        candidates: &[(&str, &[&str])],
        rest: Rest,
        heard: usize,
        refining: bool,
    ) -> State {
        State::Choosing(Choosing {
            id,
            owner: ":1.7".into(),
            context: context(),
            audio: AUDIO.clone(),
            candidates: candidates
                .iter()
                .map(|(text, sources)| Candidate {
                    text: text.to_string(),
                    heard_by: sources
                        .iter()
                        .filter(|s| !s.starts_with('~'))
                        .map(|s| s.to_string())
                        .collect(),
                    refined_from: sources
                        .iter()
                        .find_map(|s| s.strip_prefix('~'))
                        .map(|s| s.to_string()),
                })
                .collect(),
            rest,
            heard,
            refining,
        })
    }

    fn not_asked(names: &[&str]) -> Rest {
        Rest::NotAsked(names.iter().map(|s| s.to_string()).collect())
    }

    fn running(names: &[&str]) -> Rest {
        Rest::Running(names.iter().map(|s| s.to_string()).collect())
    }

    /// The first transcription "raw" has been shown and the LLM is still asked.
    fn first_shown(id: u64) -> State {
        choosing_with(id, &[("raw", &["a"])], not_asked(&["b", "c"]), 1, true)
    }

    fn heard(id: u64, name: &str, text: &str) -> Event {
        Event::Heard {
            id,
            name: name.into(),
            outcome: Ok(Transcribed {
                text: text.into(),
                cut_short: false,
            }),
        }
    }

    fn heard_error(id: u64, name: &str) -> Event {
        Event::Heard {
            id,
            name: name.into(),
            outcome: Err("boom".into()),
        }
    }

    fn signal(id: u64, signal: Signal) -> Action {
        Action::Emit {
            to: ":1.7".into(),
            id,
            signal,
        }
    }

    fn failed(id: u64, message: &str) -> Action {
        signal(id, Signal::Failed(message.into()))
    }

    fn candidates(id: u64, list: &[(&str, &str)]) -> Action {
        signal(
            id,
            Signal::Candidates(
                list.iter()
                    .map(|(text, label)| (text.to_string(), label.to_string()))
                    .collect(),
            ),
        )
    }

    fn label_of(id: u64, index: usize, label: &str) -> Action {
        signal(id, Signal::Label(index, label.into()))
    }

    fn notice(id: u64, message: &str) -> Action {
        signal(id, Signal::Notice(message.into()))
    }

    fn pending(id: u64, count: usize) -> Action {
        signal(id, Signal::Pending(count))
    }

    fn refined(id: u64, list: &[&str]) -> Event {
        Event::Refined {
            id,
            outcome: Ok(list.iter().map(|s| s.to_string()).collect()),
        }
    }

    #[test]
    fn start_opens_the_capture_and_a_new_start_discards_the_previous_session() {
        let (state, actions) = step(State::Idle, start(1));
        assert_eq!(state, recording(1));
        assert_eq!(actions, vec![Action::OpenCapture]);

        let (state, actions) = step(state, start(2));
        assert_eq!(state, recording(2));
        assert_eq!(actions, vec![Action::DropCapture, Action::OpenCapture]);

        let (state, actions) = step(transcribing(2), start(3));
        assert_eq!(state, recording(3));
        assert_eq!(
            actions,
            vec![Action::AbortTranscriptions, Action::OpenCapture]
        );
    }

    #[test]
    fn stop_tells_the_owner_and_finishes_the_capture_without_asking_a_model() {
        let (state, actions) = step(recording(1), Event::Stop { id: 1 });
        assert_eq!(state, finishing(1));
        assert_eq!(
            actions,
            vec![signal(1, Signal::Transcribing), Action::FinishCapture]
        );
    }

    #[test]
    fn the_captured_audio_begins_the_first_transcription_with_the_audio() {
        let (state, actions) = step(finishing(1), captured(1));
        assert_eq!(state, transcribing(1));
        assert_eq!(actions, vec![begin("a")]);
    }

    #[test]
    fn a_rewrite_begins_its_transcription_with_no_text_before() {
        let state = State::Finishing {
            id: 1,
            owner: ":1.7".into(),
            kind: rewrite(),
            order: order(),
        };
        let (state, actions) = step(state, captured(1));
        assert_eq!(state, transcribing_rewrite(1));
        assert_eq!(
            actions,
            vec![Action::BeginTranscription {
                name: "a".into(),
                audio: AUDIO.clone(),
                before: String::new()
            }]
        );
    }

    #[test]
    fn a_capture_with_no_speech_ends_the_session_with_empty_candidates_and_asks_no_model() {
        let event = Event::Captured { id: 1, audio: None };
        assert_eq!(
            step(finishing(1), event),
            (State::Idle, vec![candidates(1, &[])])
        );
    }

    #[test]
    fn a_capture_failure_while_finishing_fails_the_session() {
        let event = Event::CaptureFailed {
            id: 1,
            message: "no capture".into(),
        };
        assert_eq!(
            step(finishing(1), event),
            (State::Idle, vec![failed(1, "no capture")])
        );
    }

    #[test]
    fn choose_while_finishing_is_a_cancel_and_more_does_nothing() {
        assert_eq!(
            step(finishing(1), Event::Choose { id: 1, index: 0 }),
            step(finishing(1), Event::Cancel { id: 1 })
        );
        assert_eq!(
            step(finishing(1), Event::Cancel { id: 1 }),
            (State::Idle, vec![])
        );
        assert_eq!(
            step(finishing(1), Event::More { id: 1 }),
            (finishing(1), vec![])
        );
    }

    #[test]
    fn a_capture_that_ends_after_a_new_start_is_dropped() {
        let (state, _) = step(finishing(1), start(2));
        assert_eq!(step(state, captured(1)), (recording(2), vec![]));
    }

    #[test]
    fn the_limit_and_silence_stop_a_recording_like_a_stop() {
        for event in [
            Event::LimitReached { id: 1 },
            Event::SilenceDetected { id: 1 },
        ] {
            assert_eq!(
                step(recording(1), event),
                step(recording(1), Event::Stop { id: 1 })
            );
        }
    }

    #[test]
    fn the_limit_and_silence_leave_other_sessions_and_states_alone() {
        for event in [
            Event::LimitReached { id: 9 },
            Event::SilenceDetected { id: 9 },
        ] {
            assert_eq!(step(recording(1), event), (recording(1), vec![]));
        }
        for event in [
            Event::LimitReached { id: 1 },
            Event::SilenceDetected { id: 1 },
        ] {
            assert_eq!(
                step(transcribing(1), event.clone()),
                (transcribing(1), vec![])
            );
            assert_eq!(step(State::Idle, event), (State::Idle, vec![]));
        }
    }

    #[test]
    fn cancel_discards_whatever_the_session_holds() {
        assert_eq!(
            step(recording(1), Event::Cancel { id: 1 }),
            (State::Idle, vec![Action::DropCapture])
        );
        assert_eq!(
            step(transcribing(1), Event::Cancel { id: 1 }),
            (State::Idle, vec![Action::AbortTranscriptions])
        );
    }

    #[test]
    fn calls_for_another_session_are_ignored() {
        let events = [
            Event::Stop { id: 9 },
            Event::Cancel { id: 9 },
            Event::More { id: 9 },
            Event::Choose { id: 9, index: 0 },
            Event::CaptureFailed {
                id: 9,
                message: "x".into(),
            },
            captured(9),
            heard(9, "a", "x"),
            heard(9, "b", "x"),
            refined(9, &["x"]),
        ];
        let states = [
            recording(1),
            finishing(1),
            transcribing(1),
            rewriting(1),
            first_shown(1),
            choosing_with(1, &[("raw", &["a"])], running(&["b"]), 1, false),
        ];
        for event in events {
            for state in &states {
                assert_eq!(
                    step(state.clone(), event.clone()),
                    (state.clone(), vec![]),
                    "{state:?} {event:?}"
                );
            }
        }
        assert_eq!(
            step(State::Idle, Event::Stop { id: 1 }),
            (State::Idle, vec![])
        );
    }

    #[test]
    fn a_result_after_cancel_is_dropped() {
        let (state, _) = step(transcribing(1), Event::Cancel { id: 1 });
        assert_eq!(step(state, heard(1, "a", "late")), (State::Idle, vec![]));
    }

    #[test]
    fn an_empty_first_transcript_begins_the_second_on_the_same_audio_and_emits_nothing() {
        let (state, actions) = step(transcribing(1), heard(1, "a", ""));
        assert_eq!(state, transcribing_after(dictate(), 1, &[], &["b", "c"]));
        assert_eq!(actions, vec![begin("b")]);
    }

    #[test]
    fn a_failed_first_transcription_begins_the_second_and_emits_nothing() {
        let (state, actions) = step(transcribing(1), heard_error(1, "a"));
        assert_eq!(state, transcribing_after(dictate(), 0, &["a"], &["b", "c"]));
        assert_eq!(actions, vec![begin("b")]);
    }

    #[test]
    fn the_fallbacks_text_is_the_candidate_and_the_names_before_it_are_not_asked_again() {
        let state = transcribing_after(dictate(), 1, &["a"], &["c"]);
        let (state, actions) = step(state, heard(1, "c", "raw"));
        assert_eq!(
            state,
            choosing_with(1, &[("raw", &["c"])], not_asked(&[]), 2, true)
        );
        assert_eq!(
            actions,
            vec![
                candidates(1, &[("raw", "c")]),
                notice(1, &failed_notice("a")),
                Action::BeginRefinement {
                    raw: "raw".into(),
                    context: context()
                }
            ]
        );
    }

    #[test]
    fn the_fallback_leaves_the_names_after_it_for_more_and_the_llm_refines_from_it() {
        let (state, _) = step(
            transcribing_after(dictate(), 1, &[], &["b", "c"]),
            heard(1, "b", "raw"),
        );
        assert_eq!(
            state,
            choosing_with(1, &[("raw", &["b"])], not_asked(&["c"]), 2, true)
        );
        let (state, _) = step(state, refined(1, &["fixed"]));
        let (state, actions) = step(state, Event::More { id: 1 });
        assert_eq!(
            actions,
            vec![
                Action::BeginTranscriptions {
                    names: vec!["c".into()],
                    audio: AUDIO.clone(),
                    before: "before".into()
                },
                pending(1, 1)
            ]
        );
        let State::Choosing(choosing) = state else {
            panic!()
        };
        assert_eq!(choosing.candidates[1].refined_from.as_deref(), Some("b"));
    }

    #[test]
    fn the_failure_notices_follow_the_candidates_and_come_before_the_cut_short_notice() {
        let state = transcribing_after(dictate(), 0, &["a", "b"], &["c"]);
        let event = Event::Heard {
            id: 1,
            name: "c".into(),
            outcome: Ok(Transcribed {
                text: "raw".into(),
                cut_short: true,
            }),
        };
        let (_, actions) = step(state, event);
        assert_eq!(
            actions,
            vec![
                candidates(1, &[("raw", "c")]),
                notice(1, &failed_notice("a")),
                notice(1, &failed_notice("b")),
                notice(1, CUT_SHORT),
                Action::BeginRefinement {
                    raw: "raw".into(),
                    context: context()
                }
            ]
        );
    }

    #[test]
    fn every_transcription_empty_ends_the_session_with_empty_candidates() {
        let (state, _) = step(transcribing(1), heard(1, "a", ""));
        let (state, actions) = step(state, heard(1, "b", ""));
        assert_eq!(actions, vec![begin("c")]);
        let (state, actions) = step(state, heard(1, "c", ""));
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![candidates(1, &[])]);
    }

    #[test]
    fn every_transcription_failed_ends_the_session_with_the_last_message() {
        let (state, _) = step(transcribing(1), heard_error(1, "a"));
        let (state, _) = step(state, heard_error(1, "b"));
        let last = Event::Heard {
            id: 1,
            name: "c".into(),
            outcome: Err("last".into()),
        };
        let (state, actions) = step(state, last);
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![failed(1, "last")]);
    }

    #[test]
    fn a_failure_and_then_an_empty_result_ends_the_session_with_empty_candidates() {
        let (state, _) = step(transcribing(1), heard_error(1, "a"));
        let (state, actions) = step(state, heard(1, "b", ""));
        assert_eq!(actions, vec![begin("c")]);
        let (state, actions) = step(state, heard_error(1, "c"));
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![candidates(1, &[])]);
    }

    #[test]
    fn a_result_for_a_name_that_is_not_the_one_awaited_is_ignored() {
        for name in ["b", "c", "x"] {
            for event in [
                heard(1, name, "late"),
                heard(1, name, ""),
                heard_error(1, name),
            ] {
                assert_eq!(step(transcribing(1), event), (transcribing(1), vec![]));
            }
        }
    }

    #[test]
    fn an_empty_transcript_and_then_a_text_that_is_chosen_credits_the_fallback() {
        let (state, _) = step(transcribing(1), heard(1, "a", ""));
        let (state, _) = step(state, heard(1, "b", "raw"));
        let (state, _) = step(state, refined(1, &[]));
        assert_eq!(
            step(state, Event::Choose { id: 1, index: 0 }),
            (
                State::Idle,
                vec![Action::Learn {
                    names: vec!["b".into()]
                }]
            )
        );
    }

    #[test]
    fn a_failed_transcription_before_the_text_does_not_count_as_heard() {
        let (state, _) = step(transcribing(1), heard_error(1, "a"));
        let (state, _) = step(state, heard(1, "b", "raw"));
        let State::Choosing(choosing) = state else {
            panic!()
        };
        assert_eq!(choosing.heard, 1);
    }

    #[test]
    fn the_first_transcript_is_emitted_at_once_the_llm_is_asked_and_the_rest_wait() {
        let (state, actions) = step(transcribing(1), heard(1, "a", "raw"));
        assert_eq!(state, first_shown(1));
        assert_eq!(
            actions,
            vec![
                candidates(1, &[("raw", "a")]),
                Action::BeginRefinement {
                    raw: "raw".into(),
                    context: context()
                }
            ]
        );
    }

    #[test]
    fn a_cut_short_transcript_is_a_candidate_followed_by_a_notice() {
        let event = Event::Heard {
            id: 1,
            name: "a".into(),
            outcome: Ok(Transcribed {
                text: "raw".into(),
                cut_short: true,
            }),
        };
        let (state, actions) = step(transcribing(1), event);
        assert_eq!(state, first_shown(1));
        assert_eq!(
            actions,
            vec![
                candidates(1, &[("raw", "a")]),
                notice(1, CUT_SHORT),
                Action::BeginRefinement {
                    raw: "raw".into(),
                    context: context()
                }
            ]
        );
    }

    #[test]
    fn nothing_heard_or_a_rewrite_instruction_gets_no_cut_short_notice() {
        let event = Event::Heard {
            id: 1,
            name: "a".into(),
            outcome: Ok(Transcribed {
                text: String::new(),
                cut_short: true,
            }),
        };
        let only = transcribing_names(1, dictate(), &["a"]);
        let (_, actions) = step(only, event);
        assert_eq!(actions, vec![candidates(1, &[])]);
        let event = Event::Heard {
            id: 1,
            name: "a".into(),
            outcome: Ok(Transcribed {
                text: "do it".into(),
                cut_short: true,
            }),
        };
        let (_, actions) = step(transcribing_rewrite(1), event);
        assert!(!actions.contains(&notice(1, CUT_SHORT)));
    }

    #[test]
    fn a_refinement_is_emitted_as_a_further_candidates_signal() {
        let (state, actions) = step(first_shown(1), refined(1, &["fixed", "alt"]));
        assert_eq!(
            state,
            choosing_with(
                1,
                &[("raw", &["a"]), ("fixed", &["~a"]), ("alt", &["~a"])],
                not_asked(&["b", "c"]),
                1,
                false
            )
        );
        assert_eq!(
            actions,
            vec![candidates(1, &[("fixed", "LLM（a）"), ("alt", "LLM（a）")])]
        );
    }

    #[test]
    fn a_refined_text_equal_to_a_candidate_is_not_added_and_its_sources_stay() {
        let state = choosing_with(
            1,
            &[("raw", &["a"]), ("other", &["b"])],
            running(&[]),
            2,
            true,
        );
        let (state, actions) = step(state, refined(1, &["other", "raw", "new"]));
        assert_eq!(
            state,
            choosing_with(
                1,
                &[("raw", &["a"]), ("other", &["b"]), ("new", &["~a"])],
                running(&[]),
                2,
                false
            )
        );
        assert_eq!(actions, vec![candidates(1, &[("new", "LLM（a）")])]);
    }

    #[test]
    fn an_empty_or_failed_refinement_emits_nothing_more_and_the_session_goes_on() {
        for outcome in [Ok(vec![]), Err("timed out".into())] {
            assert_eq!(
                step(first_shown(1), Event::Refined { id: 1, outcome }),
                (
                    choosing_with(1, &[("raw", &["a"])], not_asked(&["b", "c"]), 1, false),
                    vec![]
                )
            );
        }
    }

    #[test]
    fn cancel_and_a_new_start_drop_the_llm_request() {
        assert_eq!(
            step(first_shown(1), Event::Cancel { id: 1 }),
            (State::Idle, vec![Action::AbortRefinement])
        );
        assert_eq!(
            step(first_shown(1), start(2)),
            (
                recording(2),
                vec![Action::AbortRefinement, Action::OpenCapture]
            )
        );
        let (state, _) = step(first_shown(1), Event::Cancel { id: 1 });
        assert_eq!(step(state, refined(1, &["late"])), (State::Idle, vec![]));
    }

    #[test]
    fn a_start_while_choosing_drops_the_old_sessions_late_results() {
        let state = choosing_with(1, &[("raw", &["a"])], running(&["b"]), 1, true);
        let (state, actions) = step(state, start(2));
        assert_eq!(
            actions,
            vec![
                Action::AbortTranscriptions,
                Action::AbortRefinement,
                Action::OpenCapture
            ]
        );
        for event in [
            refined(1, &["late"]),
            Event::Refined {
                id: 1,
                outcome: Err("late".into()),
            },
            heard(1, "b", "late"),
            Event::Cancel { id: 1 },
            Event::Choose { id: 1, index: 0 },
        ] {
            assert_eq!(step(state.clone(), event), (recording(2), vec![]));
        }
        let (state, _) = step(state, Event::Stop { id: 2 });
        assert_eq!(step(state, heard(1, "b", "late")).0, finishing(2));
    }

    #[test]
    fn stop_and_the_limit_do_nothing_while_choosing() {
        assert_eq!(
            step(first_shown(1), Event::Stop { id: 1 }),
            (first_shown(1), vec![])
        );
    }

    #[test]
    fn more_runs_the_rest_with_the_audio_and_the_text_before_and_says_how_many() {
        let (state, actions) = step(first_shown(1), Event::More { id: 1 });
        assert_eq!(
            state,
            choosing_with(1, &[("raw", &["a"])], running(&["b", "c"]), 1, true)
        );
        assert_eq!(
            actions,
            vec![
                Action::BeginTranscriptions {
                    names: vec!["b".into(), "c".into()],
                    audio: AUDIO.clone(),
                    before: "before".into()
                },
                pending(1, 2)
            ]
        );
    }

    #[test]
    fn a_second_more_does_nothing() {
        let (state, _) = step(first_shown(1), Event::More { id: 1 });
        assert_eq!(step(state.clone(), Event::More { id: 1 }), (state, vec![]));
    }

    #[test]
    fn with_one_transcription_more_says_nothing_is_pending_and_runs_nothing() {
        let (state, _) = step(
            transcribing_names(1, dictate(), &["a"]),
            heard(1, "a", "raw"),
        );
        let (state, actions) = step(state, Event::More { id: 1 });
        assert_eq!(actions, vec![pending(1, 0)]);
        assert_eq!(
            step(state.clone(), Event::More { id: 1 }),
            (state.clone(), vec![])
        );
        let State::Choosing(choosing) = state else {
            panic!()
        };
        assert_eq!(choosing.rest, running(&[]));
    }

    #[test]
    fn more_while_transcribing_or_rewriting_does_nothing() {
        for state in [transcribing(1), rewriting(1), recording(1), finishing(1)] {
            assert_eq!(step(state.clone(), Event::More { id: 1 }), (state, vec![]));
        }
    }

    #[test]
    fn a_rest_transcript_that_is_new_is_appended_and_emitted_with_the_pending_count() {
        let (state, _) = step(first_shown(1), Event::More { id: 1 });
        let (state, actions) = step(state, heard(1, "b", "other"));
        assert_eq!(
            state,
            choosing_with(
                1,
                &[("raw", &["a"]), ("other", &["b"])],
                running(&["c"]),
                2,
                true
            )
        );
        assert_eq!(
            actions,
            vec![candidates(1, &[("other", "b")]), pending(1, 1)]
        );
    }

    #[test]
    fn a_rest_transcript_equal_to_a_candidate_adds_its_name_and_emits_no_candidate() {
        let (state, _) = step(first_shown(1), Event::More { id: 1 });
        let (state, actions) = step(state, heard(1, "c", "raw"));
        assert_eq!(
            state,
            choosing_with(1, &[("raw", &["a", "c"])], running(&["b"]), 2, true)
        );
        assert_eq!(actions, vec![label_of(1, 0, "a, c"), pending(1, 1)]);
    }

    #[test]
    fn the_label_names_the_transcriptions_and_the_source_of_a_refinement() {
        let candidate = |heard_by: &[&str], refined_from: Option<&str>| Candidate {
            text: String::new(),
            heard_by: heard_by.iter().map(|s| s.to_string()).collect(),
            refined_from: refined_from.map(|s| s.to_string()),
        };
        assert_eq!(label(&candidate(&["haas"], None)), "haas");
        assert_eq!(label(&candidate(&["haas", "cohere"], None)), "haas, cohere");
        assert_eq!(label(&candidate(&[], Some("haas"))), "LLM（haas）");
        assert_eq!(
            label(&candidate(&["cohere"], Some("haas"))),
            "LLM（haas）, cohere"
        );
    }

    #[test]
    fn a_rest_transcript_equal_to_a_refined_candidate_updates_its_label() {
        let state = choosing_with(
            1,
            &[("raw", &["a"]), ("fixed", &["~a"])],
            running(&["b"]),
            1,
            false,
        );
        let (state, actions) = step(state, heard(1, "b", "fixed"));
        assert_eq!(
            state,
            choosing_with(
                1,
                &[("raw", &["a"]), ("fixed", &["b", "~a"])],
                running(&[]),
                2,
                false
            )
        );
        assert_eq!(actions, vec![label_of(1, 1, "LLM（a）, b"), pending(1, 0)]);
    }

    #[test]
    fn an_empty_rest_transcript_adds_nothing_but_counts_as_heard() {
        let (state, _) = step(first_shown(1), Event::More { id: 1 });
        let (state, actions) = step(state, heard(1, "b", ""));
        assert_eq!(
            state,
            choosing_with(1, &[("raw", &["a"])], running(&["c"]), 2, true)
        );
        assert_eq!(actions, vec![pending(1, 1)]);
    }

    #[test]
    fn a_failed_rest_transcription_gives_a_notice_and_does_not_count_as_heard() {
        let (state, _) = step(first_shown(1), Event::More { id: 1 });
        let (state, actions) = step(state, heard_error(1, "b"));
        assert_eq!(
            state,
            choosing_with(1, &[("raw", &["a"])], running(&["c"]), 1, true)
        );
        assert_eq!(actions, vec![notice(1, &failed_notice("b")), pending(1, 1)]);
    }

    #[test]
    fn a_rest_result_that_was_not_asked_for_is_ignored() {
        assert_eq!(
            step(first_shown(1), heard(1, "b", "early")),
            (first_shown(1), vec![])
        );
        let (state, _) = step(first_shown(1), Event::More { id: 1 });
        let (state, _) = step(state, heard(1, "b", "x"));
        assert_eq!(step(state.clone(), heard(1, "b", "again")), (state, vec![]));
    }

    #[test]
    fn choosing_after_the_rest_ran_credits_every_source_of_the_chosen_text() {
        let state = choosing_with(
            1,
            &[("raw", &["a", "c"]), ("other", &["b"])],
            running(&[]),
            3,
            false,
        );
        assert_eq!(
            step(state.clone(), Event::Choose { id: 1, index: 0 }),
            (
                State::Idle,
                vec![Action::Learn {
                    names: vec!["a".into(), "c".into()]
                }]
            )
        );
        assert_eq!(
            step(state, Event::Choose { id: 1, index: 1 }),
            (
                State::Idle,
                vec![Action::Learn {
                    names: vec!["b".into()]
                }]
            )
        );
    }

    #[test]
    fn choosing_learns_only_when_two_transcriptions_were_heard() {
        let state = choosing_with(1, &[("raw", &["a"])], running(&[]), 1, false);
        assert_eq!(
            step(state, Event::Choose { id: 1, index: 0 }),
            (State::Idle, vec![])
        );
        assert_eq!(
            step(first_shown(1), Event::Choose { id: 1, index: 0 }),
            (State::Idle, vec![Action::AbortRefinement])
        );
        let state = choosing_with(1, &[("raw", &["a"])], running(&["c"]), 2, false);
        let (_, actions) = step(state, Event::Choose { id: 1, index: 0 });
        assert_eq!(
            actions,
            vec![
                Action::AbortTranscriptions,
                Action::Learn {
                    names: vec!["a".into()]
                }
            ]
        );
    }

    #[test]
    fn an_index_out_of_range_ends_the_session_without_learning() {
        let state = choosing_with(1, &[("raw", &["a"])], running(&[]), 2, false);
        assert_eq!(
            step(state, Event::Choose { id: 1, index: 5 }),
            (State::Idle, vec![])
        );
    }

    #[test]
    fn choose_while_transcribing_or_rewriting_is_a_cancel() {
        for state in [transcribing(1), rewriting(1)] {
            assert_eq!(
                step(state.clone(), Event::Choose { id: 1, index: 0 }),
                step(state, Event::Cancel { id: 1 })
            );
        }
        assert_eq!(
            step(recording(1), Event::Choose { id: 1, index: 0 }),
            (recording(1), vec![])
        );
    }

    #[test]
    fn cancel_while_choosing_learns_nothing_and_aborts_what_is_outstanding() {
        let state = choosing_with(1, &[("raw", &["a"])], running(&["b"]), 2, false);
        assert_eq!(
            step(state, Event::Cancel { id: 1 }),
            (State::Idle, vec![Action::AbortTranscriptions])
        );
    }

    #[test]
    fn the_context_never_shows_in_debug_output() {
        let text = format!("{:?}", recording(1));
        assert!(
            !text.contains("before") && !text.contains("after"),
            "{text}"
        );
    }

    #[test]
    fn the_selection_never_shows_in_debug_output() {
        let state = transcribing_rewrite(1);
        let text = format!("{state:?}");
        assert!(!text.contains("chosen"), "{text}");
        let event = Event::Start {
            id: 1,
            owner: ":1.7".into(),
            kind: rewrite(),
            order: order(),
        };
        let text = format!("{event:?}");
        assert!(!text.contains("chosen"), "{text}");
    }

    #[test]
    fn candidate_texts_and_audio_never_show_in_debug_output() {
        let state = choosing_with(
            1,
            &[("secret raw", &["a"]), ("secret other", &["b"])],
            running(&["c"]),
            2,
            false,
        );
        let text = format!("{state:?}");
        assert!(!text.contains("secret"), "{text}");
        assert!(
            !text.contains("before") && !text.contains("after"),
            "{text}"
        );
        assert!(text.contains("160 samples"), "{text}");
        let text = format!("{:?}", heard(1, "b", "secret heard"));
        assert!(!text.contains("secret"), "{text}");
        let (_, actions) = step(first_shown(1), Event::More { id: 1 });
        assert!(!format!("{:?}", actions[0]).contains("0.0, 0.0"));
    }

    #[test]
    fn a_rewrite_start_records_like_a_dictation_start() {
        let (state, actions) = step(
            State::Idle,
            Event::Start {
                id: 1,
                owner: ":1.7".into(),
                kind: rewrite(),
                order: order(),
            },
        );
        assert_eq!(
            state,
            State::Recording {
                id: 1,
                owner: ":1.7".into(),
                kind: rewrite(),
                order: order()
            }
        );
        assert_eq!(actions, vec![Action::OpenCapture]);
        let (state, _) = step(state, Event::Stop { id: 1 });
        assert_eq!(
            state,
            State::Finishing {
                id: 1,
                owner: ":1.7".into(),
                kind: rewrite(),
                order: order()
            }
        );
    }

    #[test]
    fn a_rewrite_transcript_is_the_instruction_and_never_a_candidate() {
        let (state, actions) = step(transcribing_rewrite(1), heard(1, "a", "translate"));
        assert_eq!(state, rewriting(1));
        assert_eq!(
            actions,
            vec![
                signal(1, Signal::Instruction("translate".into())),
                Action::BeginRewrite {
                    selection: Selection("chosen".into()),
                    instruction: "translate".into()
                }
            ]
        );
    }

    #[test]
    fn a_rewrite_falls_back_like_a_dictation_and_takes_its_instruction_from_the_fallback() {
        let (state, actions) = step(transcribing_rewrite(1), heard(1, "a", ""));
        assert_eq!(state, transcribing_after(rewrite(), 1, &[], &["b", "c"]));
        assert_eq!(
            actions,
            vec![Action::BeginTranscription {
                name: "b".into(),
                audio: AUDIO.clone(),
                before: String::new()
            }]
        );
        let (state, actions) = step(state, heard(1, "b", "translate"));
        assert_eq!(state, rewriting(1));
        assert_eq!(
            actions,
            vec![
                signal(1, Signal::Instruction("translate".into())),
                Action::BeginRewrite {
                    selection: Selection("chosen".into()),
                    instruction: "translate".into()
                }
            ]
        );
    }

    #[test]
    fn a_rewrite_with_nothing_heard_or_every_transcription_failed_stops() {
        let only = transcribing_names(1, rewrite(), &["a"]);
        let (state, actions) = step(only.clone(), heard(1, "a", ""));
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![candidates(1, &[])]);
        let (state, actions) = step(only, heard_error(1, "a"));
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![failed(1, "boom")]);
    }

    #[test]
    fn a_rewrite_result_is_emitted_as_candidates() {
        let (state, actions) = step(rewriting(1), refined(1, &["done"]));
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![candidates(1, &[("done", "")])]);
    }

    #[test]
    fn a_failed_or_empty_rewrite_is_reported_unlike_a_refinement() {
        assert_eq!(
            step(
                rewriting(1),
                Event::Refined {
                    id: 1,
                    outcome: Err("llm returned 500".into())
                }
            ),
            (State::Idle, vec![failed(1, "llm returned 500")])
        );
        assert_eq!(
            step(rewriting(1), refined(1, &[])),
            (State::Idle, vec![failed(1, EMPTY_REWRITE)])
        );
    }

    #[test]
    fn cancel_and_a_new_start_drop_the_rewrite_request_and_a_late_result() {
        assert_eq!(
            step(rewriting(1), Event::Cancel { id: 1 }),
            (State::Idle, vec![Action::AbortRefinement])
        );
        assert_eq!(
            step(rewriting(1), start(2)),
            (
                recording(2),
                vec![Action::AbortRefinement, Action::OpenCapture]
            )
        );
        assert_eq!(
            step(State::Idle, refined(1, &["late"])),
            (State::Idle, vec![])
        );
    }

    #[test]
    fn a_capture_failure_while_recording_is_reported() {
        let (state, actions) = step(
            recording(1),
            Event::CaptureFailed {
                id: 1,
                message: "no mic".into(),
            },
        );
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![failed(1, "no mic")]);
    }
}

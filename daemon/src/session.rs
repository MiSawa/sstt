use std::fmt;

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

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Dictate(Context),
    Rewrite(Selection),
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Idle,
    Recording {
        id: u64,
        owner: String,
        kind: Kind,
    },
    Transcribing {
        id: u64,
        owner: String,
        kind: Kind,
    },
    Refining {
        id: u64,
        owner: String,
        rewrite: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Start {
        id: u64,
        owner: String,
        kind: Kind,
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
    Cancel {
        id: u64,
    },
    CaptureFailed {
        id: u64,
        message: String,
    },
    Finished {
        id: u64,
        outcome: Result<Vec<String>, String>,
        cut_short: bool,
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
    Candidates(Vec<String>),
    Notice(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    OpenCapture,
    DropCapture,
    AbortTranscription,
    BeginTranscription,
    BeginRefinement {
        raw: String,
        context: Context,
    },
    BeginRewrite {
        selection: Selection,
        instruction: String,
    },
    AbortRefinement,
    Emit {
        to: String,
        id: u64,
        signal: Signal,
    },
}

pub const CUT_SHORT: &str = "途中で切れた恐れがあります";
pub const EMPTY_REWRITE: &str = "書き換えの結果が空でした";

fn teardown(state: &State) -> Option<Action> {
    match state {
        State::Idle => None,
        State::Recording { .. } => Some(Action::DropCapture),
        State::Transcribing { .. } => Some(Action::AbortTranscription),
        State::Refining { .. } => Some(Action::AbortRefinement),
    }
}

/// Calls and results for any id but the current session's leave the state alone.
pub fn step(state: State, event: Event) -> (State, Vec<Action>) {
    match (state, event) {
        (state, Event::Start { id, owner, kind }) => {
            let mut actions: Vec<_> = teardown(&state).into_iter().collect();
            actions.push(Action::OpenCapture);
            (State::Recording { id, owner, kind }, actions)
        }
        (
            State::Recording { id, owner, kind },
            Event::Stop { id: stop }
            | Event::LimitReached { id: stop }
            | Event::SilenceDetected { id: stop },
        ) if id == stop => (
            State::Transcribing {
                id,
                owner: owner.clone(),
                kind,
            },
            vec![
                Action::Emit {
                    to: owner,
                    id,
                    signal: Signal::Transcribing,
                },
                Action::BeginTranscription,
            ],
        ),
        (
            state @ (State::Recording { .. } | State::Transcribing { .. } | State::Refining { .. }),
            Event::Cancel { id: cancel },
        ) if current_id(&state) == Some(cancel) => {
            (State::Idle, teardown(&state).into_iter().collect())
        }
        (
            State::Recording { id, owner, .. },
            Event::CaptureFailed {
                id: failed,
                message,
            },
        ) if id == failed => (
            State::Idle,
            vec![Action::Emit {
                to: owner,
                id,
                signal: Signal::Failed(message),
            }],
        ),
        (
            State::Transcribing { id, owner, kind },
            Event::Finished {
                id: done,
                outcome,
                cut_short,
            },
        ) if id == done => match outcome {
            Ok(candidates) if !candidates.is_empty() => match kind {
                Kind::Dictate(context) => {
                    let raw = candidates[0].clone();
                    let mut actions = vec![Action::Emit {
                        to: owner.clone(),
                        id,
                        signal: Signal::Candidates(candidates),
                    }];
                    if cut_short {
                        actions.push(Action::Emit {
                            to: owner.clone(),
                            id,
                            signal: Signal::Notice(CUT_SHORT.into()),
                        });
                    }
                    actions.push(Action::BeginRefinement { raw, context });
                    (
                        State::Refining {
                            id,
                            owner: owner.clone(),
                            rewrite: false,
                        },
                        actions,
                    )
                }
                Kind::Rewrite(selection) => {
                    let instruction = candidates[0].clone();
                    (
                        State::Refining {
                            id,
                            owner: owner.clone(),
                            rewrite: true,
                        },
                        vec![
                            Action::Emit {
                                to: owner,
                                id,
                                signal: Signal::Instruction(instruction.clone()),
                            },
                            Action::BeginRewrite {
                                selection,
                                instruction,
                            },
                        ],
                    )
                }
            },
            Ok(candidates) => (
                State::Idle,
                vec![Action::Emit {
                    to: owner,
                    id,
                    signal: Signal::Candidates(candidates),
                }],
            ),
            Err(message) => (
                State::Idle,
                vec![Action::Emit {
                    to: owner,
                    id,
                    signal: Signal::Failed(message),
                }],
            ),
        },
        (State::Refining { id, owner, rewrite }, Event::Refined { id: done, outcome })
            if id == done =>
        {
            let signal = match outcome {
                Ok(candidates) if !candidates.is_empty() => Some(Signal::Candidates(candidates)),
                Ok(_) if rewrite => Some(Signal::Failed(EMPTY_REWRITE.into())),
                Err(message) if rewrite => Some(Signal::Failed(message)),
                _ => None,
            };
            let actions = signal
                .map(|signal| Action::Emit {
                    to: owner,
                    id,
                    signal,
                })
                .into_iter()
                .collect();
            (State::Idle, actions)
        }
        (state, _) => (state, vec![]),
    }
}

fn current_id(state: &State) -> Option<u64> {
    match state {
        State::Idle => None,
        State::Recording { id, .. }
        | State::Transcribing { id, .. }
        | State::Refining { id, .. } => Some(*id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn recording(id: u64) -> State {
        State::Recording {
            id,
            owner: ":1.7".into(),
            kind: dictate(),
        }
    }

    fn transcribing(id: u64) -> State {
        State::Transcribing {
            id,
            owner: ":1.7".into(),
            kind: dictate(),
        }
    }

    fn refining(id: u64) -> State {
        State::Refining {
            id,
            owner: ":1.7".into(),
            rewrite: false,
        }
    }

    fn start(id: u64) -> Event {
        Event::Start {
            id,
            owner: ":1.7".into(),
            kind: dictate(),
        }
    }

    fn rewriting(id: u64) -> State {
        State::Refining {
            id,
            owner: ":1.7".into(),
            rewrite: true,
        }
    }

    fn failed(id: u64, message: &str) -> Action {
        Action::Emit {
            to: ":1.7".into(),
            id,
            signal: Signal::Failed(message.into()),
        }
    }

    fn transcribing_rewrite(id: u64) -> State {
        State::Transcribing {
            id,
            owner: ":1.7".into(),
            kind: rewrite(),
        }
    }

    fn candidates(id: u64, list: &[&str]) -> Action {
        Action::Emit {
            to: ":1.7".into(),
            id,
            signal: Signal::Candidates(list.iter().map(|s| s.to_string()).collect()),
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
            vec![Action::AbortTranscription, Action::OpenCapture]
        );
    }

    #[test]
    fn stop_tells_the_owner_and_begins_transcribing() {
        let (state, actions) = step(recording(1), Event::Stop { id: 1 });
        assert_eq!(state, transcribing(1));
        assert_eq!(
            actions,
            vec![
                Action::Emit {
                    to: ":1.7".into(),
                    id: 1,
                    signal: Signal::Transcribing
                },
                Action::BeginTranscription
            ]
        );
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
            (State::Idle, vec![Action::AbortTranscription])
        );
    }

    #[test]
    fn calls_for_another_session_are_ignored() {
        for event in [
            Event::Stop { id: 9 },
            Event::Cancel { id: 9 },
            Event::CaptureFailed {
                id: 9,
                message: "x".into(),
            },
            Event::Finished {
                id: 9,
                outcome: Ok(vec!["x".into()]),
                cut_short: false,
            },
            Event::Refined {
                id: 9,
                outcome: Ok(vec!["x".into()]),
            },
        ] {
            assert_eq!(step(recording(1), event.clone()), (recording(1), vec![]));
            assert_eq!(
                step(transcribing(1), event.clone()),
                (transcribing(1), vec![])
            );
            assert_eq!(step(refining(1), event), (refining(1), vec![]));
        }
        assert_eq!(
            step(State::Idle, Event::Stop { id: 1 }),
            (State::Idle, vec![])
        );
    }

    #[test]
    fn a_result_after_cancel_is_dropped() {
        let (state, _) = step(transcribing(1), Event::Cancel { id: 1 });
        let (state, actions) = step(
            state,
            Event::Finished {
                id: 1,
                outcome: Ok(vec!["late".into()]),
                cut_short: false,
            },
        );
        assert_eq!((state, actions), (State::Idle, vec![]));
    }

    #[test]
    fn finished_emits_candidates_or_failure_and_returns_to_idle() {
        let (state, actions) = step(
            transcribing(1),
            Event::Finished {
                id: 1,
                outcome: Ok(vec![]),
                cut_short: false,
            },
        );
        assert_eq!(state, State::Idle);
        assert_eq!(
            actions,
            vec![Action::Emit {
                to: ":1.7".into(),
                id: 1,
                signal: Signal::Candidates(vec![])
            }]
        );
        let (_, actions) = step(
            transcribing(1),
            Event::Finished {
                id: 1,
                outcome: Err("boom".into()),
                cut_short: false,
            },
        );
        assert_eq!(
            actions,
            vec![Action::Emit {
                to: ":1.7".into(),
                id: 1,
                signal: Signal::Failed("boom".into())
            }]
        );
    }

    #[test]
    fn a_transcript_is_emitted_at_once_and_the_llm_is_asked_with_the_context() {
        let (state, actions) = step(
            transcribing(1),
            Event::Finished {
                id: 1,
                outcome: Ok(vec!["raw".into()]),
                cut_short: false,
            },
        );
        assert_eq!(state, refining(1));
        assert_eq!(
            actions,
            vec![
                candidates(1, &["raw"]),
                Action::BeginRefinement {
                    raw: "raw".into(),
                    context: context()
                }
            ]
        );
    }

    fn notice(id: u64, message: &str) -> Action {
        Action::Emit {
            to: ":1.7".into(),
            id,
            signal: Signal::Notice(message.into()),
        }
    }

    #[test]
    fn a_cut_short_transcript_is_a_candidate_followed_by_a_notice() {
        let (state, actions) = step(
            transcribing(1),
            Event::Finished {
                id: 1,
                outcome: Ok(vec!["raw".into()]),
                cut_short: true,
            },
        );
        assert_eq!(state, refining(1));
        assert_eq!(
            actions,
            vec![
                candidates(1, &["raw"]),
                notice(1, CUT_SHORT),
                Action::BeginRefinement {
                    raw: "raw".into(),
                    context: context()
                }
            ]
        );
    }

    #[test]
    fn nothing_heard_or_a_rewrite_instruction_gets_no_notice() {
        let (_, actions) = step(
            transcribing(1),
            Event::Finished {
                id: 1,
                outcome: Ok(vec![]),
                cut_short: true,
            },
        );
        assert_eq!(actions, vec![candidates(1, &[])]);
        let (_, actions) = step(
            State::Transcribing {
                id: 1,
                owner: ":1.7".into(),
                kind: rewrite(),
            },
            Event::Finished {
                id: 1,
                outcome: Ok(vec!["do it".into()]),
                cut_short: true,
            },
        );
        assert!(!actions.contains(&notice(1, CUT_SHORT)));
    }

    #[test]
    fn a_refinement_is_emitted_as_a_further_candidates_signal() {
        let (state, actions) = step(
            refining(1),
            Event::Refined {
                id: 1,
                outcome: Ok(vec!["fixed".into(), "alt".into()]),
            },
        );
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![candidates(1, &["fixed", "alt"])]);
    }

    #[test]
    fn an_empty_or_failed_refinement_emits_nothing_more() {
        for outcome in [Ok(vec![]), Err("timed out".into())] {
            assert_eq!(
                step(refining(1), Event::Refined { id: 1, outcome }),
                (State::Idle, vec![])
            );
        }
    }

    #[test]
    fn cancel_and_a_new_start_drop_the_llm_request() {
        assert_eq!(
            step(refining(1), Event::Cancel { id: 1 }),
            (State::Idle, vec![Action::AbortRefinement])
        );
        assert_eq!(
            step(refining(1), start(2)),
            (
                recording(2),
                vec![Action::AbortRefinement, Action::OpenCapture]
            )
        );
        let (state, _) = step(refining(1), Event::Cancel { id: 1 });
        assert_eq!(
            step(
                state,
                Event::Refined {
                    id: 1,
                    outcome: Ok(vec!["late".into()])
                }
            ),
            (State::Idle, vec![])
        );
    }

    #[test]
    fn a_start_while_refining_drops_the_old_sessions_late_results() {
        let (state, _) = step(refining(1), start(2));
        for event in [
            Event::Refined {
                id: 1,
                outcome: Ok(vec!["late".into()]),
            },
            Event::Refined {
                id: 1,
                outcome: Err("late".into()),
            },
            Event::Cancel { id: 1 },
        ] {
            assert_eq!(step(state.clone(), event), (recording(2), vec![]));
        }
        let (state, _) = step(state, Event::Stop { id: 2 });
        assert_eq!(
            step(
                state,
                Event::Refined {
                    id: 1,
                    outcome: Ok(vec!["late".into()])
                }
            )
            .0,
            transcribing(2)
        );
    }

    #[test]
    fn stop_and_the_limit_do_nothing_while_refining() {
        assert_eq!(
            step(refining(1), Event::Stop { id: 1 }),
            (refining(1), vec![])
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
        };
        let text = format!("{event:?}");
        assert!(!text.contains("chosen"), "{text}");
    }

    #[test]
    fn a_rewrite_start_records_like_a_dictation_start() {
        let (state, actions) = step(
            State::Idle,
            Event::Start {
                id: 1,
                owner: ":1.7".into(),
                kind: rewrite(),
            },
        );
        assert_eq!(
            state,
            State::Recording {
                id: 1,
                owner: ":1.7".into(),
                kind: rewrite()
            }
        );
        assert_eq!(actions, vec![Action::OpenCapture]);
        let (state, _) = step(state, Event::Stop { id: 1 });
        assert_eq!(state, transcribing_rewrite(1));
    }

    #[test]
    fn a_rewrite_transcript_is_the_instruction_and_never_a_candidate() {
        let (state, actions) = step(
            transcribing_rewrite(1),
            Event::Finished {
                id: 1,
                outcome: Ok(vec!["translate".into()]),
                cut_short: false,
            },
        );
        assert_eq!(state, rewriting(1));
        assert_eq!(
            actions,
            vec![
                Action::Emit {
                    to: ":1.7".into(),
                    id: 1,
                    signal: Signal::Instruction("translate".into())
                },
                Action::BeginRewrite {
                    selection: Selection("chosen".into()),
                    instruction: "translate".into()
                }
            ]
        );
    }

    #[test]
    fn a_rewrite_with_nothing_heard_or_a_failed_transcription_stops_at_once() {
        let (state, actions) = step(
            transcribing_rewrite(1),
            Event::Finished {
                id: 1,
                outcome: Ok(vec![]),
                cut_short: false,
            },
        );
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![candidates(1, &[])]);
        let (state, actions) = step(
            transcribing_rewrite(1),
            Event::Finished {
                id: 1,
                outcome: Err("boom".into()),
                cut_short: false,
            },
        );
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![failed(1, "boom")]);
    }

    #[test]
    fn a_rewrite_result_is_emitted_as_candidates() {
        let (state, actions) = step(
            rewriting(1),
            Event::Refined {
                id: 1,
                outcome: Ok(vec!["done".into()]),
            },
        );
        assert_eq!(state, State::Idle);
        assert_eq!(actions, vec![candidates(1, &["done"])]);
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
            step(
                rewriting(1),
                Event::Refined {
                    id: 1,
                    outcome: Ok(vec![])
                }
            ),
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
            step(
                State::Idle,
                Event::Refined {
                    id: 1,
                    outcome: Ok(vec!["late".into()])
                }
            ),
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
        assert_eq!(
            actions,
            vec![Action::Emit {
                to: ":1.7".into(),
                id: 1,
                signal: Signal::Failed("no mic".into())
            }]
        );
    }
}

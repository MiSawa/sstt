use std::time::Duration;

use super::protocol::{self, ModelInfo, Transcript};

pub type Job = u64;

/// Job ids of the readings of a recording so far, which never meet the ids of the sessions that the final
/// transcriptions use. A reading waits behind the job at the worker and never takes the place of one that is not a reading.
pub const READING: Job = 1 << 63;

pub const CANCEL_GRACE: Duration = Duration::from_millis(500);
const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_CAP: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    pub idle: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Stopped,
    Starting {
        failures: u32,
        pending: Option<Job>,
    },
    Ready {
        model: ModelInfo,
    },
    Busy {
        model: ModelInfo,
        job: Job,
        cancelling: bool,
        pending: Option<Job>,
    },
    Backoff {
        failures: u32,
        pending: Option<Job>,
    },
}

impl State {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. } | Self::Busy { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timer {
    Cancel,
    Backoff,
    Idle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Want,
    Submit(Job),
    Abort(Job),
    Ready {
        protocol: u32,
        model: ModelInfo,
    },
    Fatal(String),
    Finished {
        job: Job,
        outcome: Result<Transcript, String>,
    },
    Exited,
    Timer(Timer),
    Shutdown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Spawn,
    Kill,
    Stop,
    Send(Job),
    SendCancel(Job),
    Reply {
        job: Job,
        outcome: Result<Transcript, String>,
    },
    Arm(Timer, Duration),
    Disarm(Timer),
}

pub fn backoff_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(5);
    (BACKOFF_BASE * 2u32.pow(doublings)).min(BACKOFF_CAP)
}

fn timer_in(state: &State, timer: Timer, policy: &Policy) -> Option<Duration> {
    match (timer, state) {
        (
            Timer::Cancel,
            State::Busy {
                cancelling: true, ..
            },
        ) => Some(CANCEL_GRACE),
        (Timer::Backoff, State::Backoff { failures, .. }) => Some(backoff_delay(*failures)),
        (Timer::Idle, State::Ready { .. }) => policy.idle,
        _ => None,
    }
}

fn reply(job: Job, message: &str) -> Action {
    Action::Reply {
        job,
        outcome: Err(message.into()),
    }
}

fn replace_pending(slot: &mut Option<Job>, job: Job, actions: &mut Vec<Action>) {
    match *slot {
        Some(old) if job & READING != 0 && old & READING == 0 => {
            actions.push(reply(job, "superseded by a newer request"));
        }
        Some(old) => {
            *slot = Some(job);
            actions.push(reply(old, "superseded by a newer request"));
        }
        None => *slot = Some(job),
    }
}

fn clear_pending(slot: &mut Option<Job>, job: Job, actions: &mut Vec<Action>) -> bool {
    if *slot == Some(job) {
        *slot = None;
        actions.push(reply(job, "cancelled"));
        true
    } else {
        false
    }
}

fn failed_start(failures: u32, pending: Option<Job>, message: String) -> (State, Vec<Action>) {
    let mut actions = vec![Action::Kill];
    if let Some(job) = pending {
        actions.push(Action::Reply {
            job,
            outcome: Err(message),
        });
    }
    (
        State::Backoff {
            failures: failures + 1,
            pending: None,
        },
        actions,
    )
}

fn transition(state: State, event: Event, policy: &Policy) -> (State, Vec<Action>) {
    match (state, event) {
        (State::Stopped, Event::Want) => (
            State::Starting {
                failures: 0,
                pending: None,
            },
            vec![Action::Spawn],
        ),
        (state @ State::Ready { .. }, Event::Want) => {
            let mut actions = vec![];
            if let Some(idle) = policy.idle {
                actions.push(Action::Arm(Timer::Idle, idle));
            }
            (state, actions)
        }
        (state, Event::Want) => (state, vec![]),

        (State::Stopped, Event::Submit(job)) => (
            State::Starting {
                failures: 0,
                pending: Some(job),
            },
            vec![Action::Spawn],
        ),
        (
            State::Starting {
                failures,
                mut pending,
            },
            Event::Submit(job),
        ) => {
            let mut actions = vec![];
            replace_pending(&mut pending, job, &mut actions);
            (State::Starting { failures, pending }, actions)
        }
        (
            State::Backoff {
                failures,
                mut pending,
            },
            Event::Submit(job),
        ) => {
            let mut actions = vec![];
            replace_pending(&mut pending, job, &mut actions);
            (State::Backoff { failures, pending }, actions)
        }
        (State::Ready { model }, Event::Submit(job)) => (
            State::Busy {
                model,
                job,
                cancelling: false,
                pending: None,
            },
            vec![Action::Send(job)],
        ),
        (
            State::Busy {
                model,
                job: running,
                cancelling,
                mut pending,
            },
            Event::Submit(job),
        ) => {
            let mut actions = vec![];
            replace_pending(&mut pending, job, &mut actions);
            (
                State::Busy {
                    model,
                    job: running,
                    cancelling,
                    pending,
                },
                actions,
            )
        }

        (
            State::Busy {
                model,
                job: running,
                cancelling,
                mut pending,
            },
            Event::Abort(job),
        ) => {
            let mut actions = vec![];
            let mut cancelling = cancelling;
            if running == job {
                if !cancelling {
                    cancelling = true;
                    actions.push(Action::SendCancel(job));
                }
            } else {
                clear_pending(&mut pending, job, &mut actions);
            }
            (
                State::Busy {
                    model,
                    job: running,
                    cancelling,
                    pending,
                },
                actions,
            )
        }
        (
            State::Starting {
                failures,
                mut pending,
            },
            Event::Abort(job),
        ) => {
            let mut actions = vec![];
            clear_pending(&mut pending, job, &mut actions);
            (State::Starting { failures, pending }, actions)
        }
        (
            State::Backoff {
                failures,
                mut pending,
            },
            Event::Abort(job),
        ) => {
            let mut actions = vec![];
            clear_pending(&mut pending, job, &mut actions);
            (State::Backoff { failures, pending }, actions)
        }

        (State::Starting { failures, pending }, Event::Ready { protocol, model }) => {
            if let Err(e) = protocol::check_ready(protocol, &model) {
                return failed_start(failures, pending, format!("{e:#}"));
            }
            match pending {
                Some(job) => (
                    State::Busy {
                        model,
                        job,
                        cancelling: false,
                        pending: None,
                    },
                    vec![Action::Send(job)],
                ),
                None => (State::Ready { model }, vec![]),
            }
        }
        (State::Starting { failures, pending }, Event::Fatal(message)) => {
            failed_start(failures, pending, message)
        }
        (State::Starting { failures, pending }, Event::Exited) => failed_start(
            failures,
            pending,
            "the worker exited before it said ready".into(),
        ),

        (State::Ready { .. }, Event::Exited) => (
            State::Backoff {
                failures: 1,
                pending: None,
            },
            vec![Action::Kill],
        ),
        (State::Busy { job, pending, .. }, Event::Exited) => (
            State::Backoff {
                failures: 1,
                pending,
            },
            vec![Action::Kill, reply(job, "the worker exited")],
        ),

        (
            State::Busy {
                model,
                job: running,
                pending,
                ..
            },
            Event::Finished { job, outcome },
        ) if running == job => {
            let mut actions = vec![Action::Reply { job, outcome }];
            match pending {
                Some(next) => {
                    actions.push(Action::Send(next));
                    (
                        State::Busy {
                            model,
                            job: next,
                            cancelling: false,
                            pending: None,
                        },
                        actions,
                    )
                }
                None => (State::Ready { model }, actions),
            }
        }

        (
            State::Busy {
                job,
                pending,
                cancelling: true,
                ..
            },
            Event::Timer(Timer::Cancel),
        ) => (
            State::Starting {
                failures: 0,
                pending,
            },
            vec![Action::Kill, reply(job, "cancelled"), Action::Spawn],
        ),
        (State::Backoff { failures, pending }, Event::Timer(Timer::Backoff)) => {
            (State::Starting { failures, pending }, vec![Action::Spawn])
        }
        (State::Ready { .. }, Event::Timer(Timer::Idle)) => (State::Stopped, vec![Action::Kill]),

        (state, Event::Shutdown) => {
            let mut actions = vec![Action::Stop];
            match state {
                State::Starting { pending, .. } | State::Backoff { pending, .. } => {
                    actions.extend(pending.map(|job| reply(job, "the daemon is stopping")));
                }
                State::Busy { job, pending, .. } => {
                    actions.push(reply(job, "the daemon is stopping"));
                    actions.extend(pending.map(|job| reply(job, "the daemon is stopping")));
                }
                State::Stopped | State::Ready { .. } => {}
            }
            (State::Stopped, actions)
        }

        (state, _) => (state, vec![]),
    }
}

pub fn step(state: State, event: Event, policy: &Policy) -> (State, Vec<Action>) {
    let before = state.clone();
    let (next, mut actions) = transition(state, event, policy);
    for timer in [Timer::Cancel, Timer::Backoff, Timer::Idle] {
        let was = timer_in(&before, timer, policy);
        let now = timer_in(&next, timer, policy);
        match (was, now) {
            (Some(_), None) => actions.push(Action::Disarm(timer)),
            (None, Some(delay)) => actions.push(Action::Arm(timer, delay)),
            (Some(a), Some(b)) if a != b => actions.push(Action::Arm(timer, b)),
            _ => {}
        }
    }
    (next, actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: Policy = Policy { idle: None };
    const IDLE: Policy = Policy {
        idle: Some(Duration::from_secs(60)),
    };

    fn model() -> ModelInfo {
        ModelInfo {
            name: "m".into(),
            task: "recognition".into(),
            options: vec![],
        }
    }

    fn ready() -> State {
        State::Ready { model: model() }
    }

    fn busy(job: Job, cancelling: bool, pending: Option<Job>) -> State {
        State::Busy {
            model: model(),
            job,
            cancelling,
            pending,
        }
    }

    fn starting(pending: Option<Job>) -> State {
        State::Starting {
            failures: 0,
            pending,
        }
    }

    fn run(state: State, event: Event) -> (State, Vec<Action>) {
        step(state, event, &POLICY)
    }

    fn hello(protocol: u32) -> Event {
        Event::Ready {
            protocol,
            model: model(),
        }
    }

    #[test]
    fn only_a_loaded_worker_is_ready() {
        assert!(ready().is_ready());
        assert!(busy(1, false, None).is_ready());
        assert!(!State::Stopped.is_ready());
        assert!(!starting(None).is_ready());
        assert!(
            !State::Backoff {
                failures: 1,
                pending: None
            }
            .is_ready()
        );
    }

    #[test]
    fn want_starts_a_stopped_worker_once() {
        assert_eq!(
            run(State::Stopped, Event::Want),
            (starting(None), vec![Action::Spawn])
        );
        assert_eq!(run(starting(None), Event::Want), (starting(None), vec![]));
        assert_eq!(run(ready(), Event::Want), (ready(), vec![]));
    }

    #[test]
    fn a_job_submitted_while_stopped_starts_the_worker_and_runs_when_ready() {
        let (state, actions) = run(State::Stopped, Event::Submit(1));
        assert_eq!((&state, actions), (&starting(Some(1)), vec![Action::Spawn]));
        assert_eq!(
            run(state, hello(4)),
            (busy(1, false, None), vec![Action::Send(1)])
        );
    }

    #[test]
    fn ready_without_a_job_waits_and_a_job_then_runs() {
        let (state, actions) = run(starting(None), hello(4));
        assert_eq!((&state, actions), (&ready(), vec![]));
        assert_eq!(
            run(state, Event::Submit(2)),
            (busy(2, false, None), vec![Action::Send(2)])
        );
    }

    #[test]
    fn a_wrong_protocol_fails_the_job_and_backs_off() {
        let (state, actions) = run(starting(Some(1)), hello(5));
        assert_eq!(
            state,
            State::Backoff {
                failures: 1,
                pending: None
            }
        );
        assert_eq!(actions[0], Action::Kill);
        assert!(
            matches!(&actions[1], Action::Reply { job: 1, outcome: Err(m) } if m.contains("protocol 5"))
        );
        assert_eq!(actions[2], Action::Arm(Timer::Backoff, backoff_delay(1)));
    }

    #[test]
    fn a_fatal_line_reaches_the_job_as_the_error() {
        let (_, actions) = run(starting(Some(1)), Event::Fatal("model_file: gone".into()));
        assert!(actions.contains(&Action::Reply {
            job: 1,
            outcome: Err("model_file: gone".into())
        }));
    }

    #[test]
    fn a_result_returns_to_ready_or_runs_the_next_job() {
        let done = |job| Event::Finished {
            job,
            outcome: Ok("text".into()),
        };
        let reply_ok = |job| Action::Reply {
            job,
            outcome: Ok("text".into()),
        };
        assert_eq!(
            run(busy(1, false, None), done(1)),
            (ready(), vec![reply_ok(1)])
        );
        assert_eq!(
            run(busy(1, false, Some(2)), done(1)),
            (busy(2, false, None), vec![reply_ok(1), Action::Send(2)])
        );
        assert_eq!(
            run(busy(1, false, None), done(9)),
            (busy(1, false, None), vec![])
        );
    }

    #[test]
    fn a_newer_job_replaces_the_one_waiting() {
        let (state, actions) = run(busy(1, false, Some(2)), Event::Submit(3));
        assert_eq!(state, busy(1, false, Some(3)));
        assert!(matches!(&actions[..], [Action::Reply { job: 2, .. }]));
    }

    #[test]
    fn a_final_submitted_while_a_reading_is_busy_waits_and_runs_next_without_a_kill() {
        const FINAL: Job = 7;
        let reading = READING | 1;
        let (state, actions) = run(busy(reading, false, None), Event::Submit(FINAL));
        assert_eq!(state, busy(reading, false, Some(FINAL)));
        assert_eq!(actions, vec![]);
        let (state, actions) = run(
            state,
            Event::Finished {
                job: reading,
                outcome: Ok("text".into()),
            },
        );
        assert_eq!(state, busy(FINAL, false, None));
        assert_eq!(
            actions,
            vec![
                Action::Reply {
                    job: reading,
                    outcome: Ok("text".into())
                },
                Action::Send(FINAL)
            ]
        );
    }

    #[test]
    fn a_final_replaces_a_reading_that_waits_and_cancels_nothing() {
        let waiting = READING | 2;
        let (state, actions) = run(busy(5, false, Some(waiting)), Event::Submit(7));
        assert_eq!(state, busy(5, false, Some(7)));
        assert_eq!(
            actions,
            vec![reply(waiting, "superseded by a newer request")]
        );
    }

    #[test]
    fn a_reading_never_replaces_a_final_that_waits() {
        let reading = READING | 3;
        for state in [
            busy(5, false, Some(7)),
            busy(5, true, Some(7)),
            starting(Some(7)),
        ] {
            let (next, actions) = run(state.clone(), Event::Submit(reading));
            assert_eq!(next, state);
            assert_eq!(
                actions,
                vec![reply(reading, "superseded by a newer request")]
            );
        }
    }

    #[test]
    fn a_reading_replaces_a_reading_that_waits() {
        let (old, new) = (READING | 3, READING | 4);
        let (state, actions) = run(busy(5, false, Some(old)), Event::Submit(new));
        assert_eq!(state, busy(5, false, Some(new)));
        assert_eq!(actions, vec![reply(old, "superseded by a newer request")]);
    }

    #[test]
    fn a_hung_reading_that_is_aborted_is_killed_after_the_grace_and_the_final_runs_on_a_new_worker()
    {
        const FINAL: Job = 7;
        let reading = READING | 1;
        let (state, _) = run(busy(reading, false, Some(FINAL)), Event::Abort(reading));
        assert_eq!(state, busy(reading, true, Some(FINAL)));
        let (state, actions) = run(state, Event::Timer(Timer::Cancel));
        assert_eq!(state, starting(Some(FINAL)));
        assert_eq!(
            actions,
            vec![
                Action::Kill,
                reply(reading, "cancelled"),
                Action::Spawn,
                Action::Disarm(Timer::Cancel)
            ]
        );
        let (state, actions) = run(state, hello(protocol::PROTOCOL));
        assert_eq!(state, busy(FINAL, false, None));
        assert_eq!(actions, vec![Action::Send(FINAL)]);
    }

    #[test]
    fn cancel_asks_the_worker_and_arms_the_grace_timer() {
        assert_eq!(
            run(busy(1, false, None), Event::Abort(1)),
            (
                busy(1, true, None),
                vec![
                    Action::SendCancel(1),
                    Action::Arm(Timer::Cancel, CANCEL_GRACE)
                ]
            )
        );
        assert_eq!(
            run(busy(1, true, None), Event::Abort(1)),
            (busy(1, true, None), vec![])
        );
    }

    #[test]
    fn the_end_of_a_cancel_disarms_the_grace_timer() {
        let (state, actions) = run(
            busy(1, true, None),
            Event::Finished {
                job: 1,
                outcome: Err("cancelled".into()),
            },
        );
        assert_eq!(state, ready());
        assert!(actions.contains(&Action::Disarm(Timer::Cancel)));
    }

    #[test]
    fn a_worker_that_ignores_cancel_is_killed_and_started_again_for_the_waiting_job() {
        let (state, actions) = run(busy(1, true, Some(2)), Event::Timer(Timer::Cancel));
        assert_eq!(state, starting(Some(2)));
        assert_eq!(
            actions[..3],
            [Action::Kill, reply(1, "cancelled"), Action::Spawn]
        );
        assert_eq!(
            run(state, hello(4)),
            (busy(2, false, None), vec![Action::Send(2)])
        );
    }

    #[test]
    fn a_late_cancel_timer_does_nothing_unless_cancelling() {
        assert_eq!(
            run(busy(1, false, None), Event::Timer(Timer::Cancel)),
            (busy(1, false, None), vec![])
        );
        assert_eq!(run(ready(), Event::Timer(Timer::Cancel)), (ready(), vec![]));
    }

    #[test]
    fn a_waiting_job_can_be_cancelled_without_touching_the_worker() {
        let (state, actions) = run(busy(1, false, Some(2)), Event::Abort(2));
        assert_eq!(state, busy(1, false, None));
        assert_eq!(actions, vec![reply(2, "cancelled")]);
        let (state, actions) = run(starting(Some(2)), Event::Abort(2));
        assert_eq!(state, starting(None));
        assert_eq!(actions, vec![reply(2, "cancelled")]);
    }

    #[test]
    fn a_crash_fails_the_running_job_and_restarts_after_a_delay() {
        let (state, actions) = run(busy(1, false, Some(2)), Event::Exited);
        assert_eq!(
            state,
            State::Backoff {
                failures: 1,
                pending: Some(2)
            }
        );
        assert_eq!(
            actions,
            vec![
                Action::Kill,
                reply(1, "the worker exited"),
                Action::Arm(Timer::Backoff, backoff_delay(1))
            ]
        );
        assert_eq!(
            run(state, Event::Timer(Timer::Backoff)),
            (
                State::Starting {
                    failures: 1,
                    pending: Some(2)
                },
                vec![Action::Spawn, Action::Disarm(Timer::Backoff)]
            )
        );
    }

    #[test]
    fn an_idle_crash_restarts_and_a_job_in_the_meantime_waits() {
        let (state, _) = run(ready(), Event::Exited);
        let (state, actions) = run(state, Event::Submit(3));
        assert_eq!(
            state,
            State::Backoff {
                failures: 1,
                pending: Some(3)
            }
        );
        assert_eq!(actions, vec![]);
    }

    #[test]
    fn repeated_failures_wait_longer_up_to_a_cap() {
        let delays: Vec<_> = (1..=8).map(backoff_delay).map(|d| d.as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30]);
        let (state, _) = run(starting(None), Event::Exited);
        let (state, _) = run(state, Event::Timer(Timer::Backoff));
        let (state, _) = run(state, Event::Exited);
        assert_eq!(
            state,
            State::Backoff {
                failures: 2,
                pending: None
            }
        );
    }

    #[test]
    fn an_idle_ready_worker_is_stopped_when_the_timer_fires() {
        let (state, actions) = step(starting(None), hello(4), &IDLE);
        assert_eq!(state, ready());
        assert_eq!(
            actions,
            vec![Action::Arm(Timer::Idle, Duration::from_secs(60))]
        );
        assert_eq!(
            step(state.clone(), Event::Timer(Timer::Idle), &IDLE),
            (
                State::Stopped,
                vec![Action::Kill, Action::Disarm(Timer::Idle)]
            )
        );
        let (state, actions) = step(state, Event::Submit(1), &IDLE);
        assert_eq!(state, busy(1, false, None));
        assert!(actions.contains(&Action::Disarm(Timer::Idle)));
    }

    #[test]
    fn a_hotkey_press_renews_the_idle_timer() {
        assert_eq!(
            step(ready(), Event::Want, &IDLE),
            (
                ready(),
                vec![Action::Arm(Timer::Idle, Duration::from_secs(60))]
            )
        );
    }

    #[test]
    fn shutdown_stops_everything_and_answers_every_waiting_job() {
        let (state, actions) = run(busy(1, true, Some(2)), Event::Shutdown);
        assert_eq!(state, State::Stopped);
        assert_eq!(actions[0], Action::Stop);
        assert!(actions.contains(&reply(1, "the daemon is stopping")));
        assert!(actions.contains(&reply(2, "the daemon is stopping")));
        assert!(actions.contains(&Action::Disarm(Timer::Cancel)));
        assert_eq!(run(ready(), Event::Shutdown).0, State::Stopped);
    }

    #[test]
    fn a_stopped_worker_ignores_stray_events() {
        for event in [
            Event::Exited,
            Event::Abort(1),
            Event::Timer(Timer::Idle),
            Event::Finished {
                job: 1,
                outcome: Ok("x".into()),
            },
        ] {
            assert_eq!(run(State::Stopped, event), (State::Stopped, vec![]));
        }
    }
}

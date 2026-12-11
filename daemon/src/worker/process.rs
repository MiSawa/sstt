use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

use super::{
    lifecycle::{self, Action, Event, Job, Policy, State, Timer},
    protocol::{self, Hints, Message},
};
use crate::config;

const STOP_GRACE: Duration = Duration::from_secs(2);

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

type Outcome = Result<String, String>;

enum Order {
    Want,
    Submit {
        job: Job,
        samples: Vec<f32>,
        hints: Hints,
        reply: oneshot::Sender<Outcome>,
    },
    Abort(Job),
    Shutdown(oneshot::Sender<()>),
}

pub struct Handle {
    commands: mpsc::UnboundedSender<Order>,
    ready: watch::Receiver<bool>,
}

impl Handle {
    pub fn start(config: config::Worker, policy: Policy) -> Result<Self> {
        check_model_file(&config.model)?;
        let (commands, inbox) = mpsc::unbounded_channel();
        let (ready_tx, ready) = watch::channel(false);
        tokio::spawn(Supervisor::new(config, policy, ready_tx).run(inbox));
        Ok(Self { commands, ready })
    }

    pub fn ready(&self) -> watch::Receiver<bool> {
        self.ready.clone()
    }

    pub fn want(&self) {
        let _ = self.commands.send(Order::Want);
    }

    pub async fn transcribe(&self, job: Job, samples: Vec<f32>, hints: Hints) -> Result<String> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Order::Submit {
                job,
                samples,
                hints,
                reply,
            })
            .map_err(|_| anyhow!("the worker supervisor has stopped"))?;
        answer
            .await
            .map_err(|_| anyhow!("the worker supervisor has stopped"))?
            .map_err(|message| anyhow!(message))
    }

    pub fn abort(&self, job: Job) {
        let _ = self.commands.send(Order::Abort(job));
    }

    pub async fn shutdown(&self) {
        let (ack, done) = oneshot::channel();
        if self.commands.send(Order::Shutdown(ack)).is_ok() {
            let _ = done.await;
        }
    }
}

struct Process {
    child: Child,
    writer: Option<mpsc::UnboundedSender<String>>,
}

impl Process {
    fn kill(mut self) {
        kill_group(&self.child);
        let _ = self.child.start_kill();
    }

    async fn stop(mut self) {
        drop(self.writer.take());
        if tokio::time::timeout(STOP_GRACE, self.child.wait())
            .await
            .is_err()
        {
            eprintln!("sstt-daemon: the worker did not exit after its stdin closed; killing it");
            kill_group(&self.child);
            let _ = self.child.kill().await;
        }
    }
}

fn kill_group(child: &Child) {
    if let Some(pid) = child.id() {
        // SAFETY: kill(2) with a negative pid signals the process group of the worker, which it leads.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

struct Entry {
    samples: Option<Vec<f32>>,
    hints: Hints,
    reply: oneshot::Sender<Outcome>,
}

struct Supervisor {
    config: config::Worker,
    policy: Policy,
    ready: watch::Sender<bool>,
    state: State,
    process: Option<Process>,
    generation: u64,
    jobs: HashMap<Job, Entry>,
    deadlines: HashMap<Timer, Instant>,
    queue: VecDeque<Event>,
    from_process: mpsc::UnboundedSender<(u64, Event)>,
    process_events: Option<mpsc::UnboundedReceiver<(u64, Event)>>,
}

fn request_id(job: Job) -> String {
    format!("j{job}")
}

fn job_of(id: &str) -> Option<Job> {
    id.strip_prefix('j')?.parse().ok()
}

impl Supervisor {
    fn new(config: config::Worker, policy: Policy, ready: watch::Sender<bool>) -> Self {
        let (from_process, process_events) = mpsc::unbounded_channel();
        Self {
            config,
            policy,
            ready,
            state: State::Stopped,
            process: None,
            generation: 0,
            jobs: HashMap::new(),
            deadlines: HashMap::new(),
            queue: VecDeque::new(),
            from_process,
            process_events: Some(process_events),
        }
    }

    async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Order>) {
        let mut process_events = self.process_events.take().expect("taken once");
        let mut shutdown_ack = None;
        loop {
            let event = if let Some(event) = self.queue.pop_front() {
                event
            } else {
                let deadline = self
                    .deadlines
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(timer, at)| (*timer, *at));
                let timer = async {
                    match deadline {
                        Some((timer, at)) => {
                            tokio::time::sleep_until(at).await;
                            timer
                        }
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    command = inbox.recv() => match command {
                        Some(Order::Want) => Event::Want,
                        Some(Order::Submit { job, samples, hints, reply }) => {
                            self.jobs.insert(job, Entry { samples: Some(samples), hints, reply });
                            Event::Submit(job)
                        }
                        Some(Order::Abort(job)) => Event::Abort(job),
                        Some(Order::Shutdown(ack)) => {
                            shutdown_ack = Some(ack);
                            Event::Shutdown
                        }
                        None => Event::Shutdown,
                    },
                    Some((generation, event)) = process_events.recv() => {
                        if generation != self.generation {
                            continue;
                        }
                        event
                    }
                    timer = timer => {
                        self.deadlines.remove(&timer);
                        Event::Timer(timer)
                    }
                }
            };
            if let Event::Ready { model, .. } = &event {
                let skipped = protocol::accepted_options(&self.config.options, model).skipped;
                if !skipped.is_empty() {
                    eprintln!(
                        "sstt-daemon: the model {:?} does not take the options {skipped:?}; they are not sent",
                        model.name
                    );
                }
            }
            let stopping = event == Event::Shutdown;
            let state = std::mem::replace(&mut self.state, State::Stopped);
            let before = name(&state);
            let (next, actions) = lifecycle::step(state, event, &self.policy);
            if name(&next) != before {
                eprintln!("sstt-daemon: worker {}", name(&next));
            }
            self.state = next;
            for action in actions {
                self.perform(action).await;
            }
            let ready = self.state.is_ready();
            self.ready.send_if_modified(|current| {
                let changed = *current != ready;
                *current = ready;
                changed
            });
            if stopping {
                if let Some(ack) = shutdown_ack {
                    let _ = ack.send(());
                }
                return;
            }
        }
    }

    async fn perform(&mut self, action: Action) {
        match action {
            Action::Spawn => match self.spawn() {
                Ok(process) => self.process = Some(process),
                Err(e) => self.queue.push_back(Event::Fatal(format!("{e:#}"))),
            },
            Action::Kill => {
                if let Some(process) = self.process.take() {
                    process.kill();
                }
                self.generation += 1;
            }
            Action::Stop => {
                if let Some(process) = self.process.take() {
                    process.stop().await;
                }
                self.generation += 1;
            }
            Action::Send(job) => {
                if let Err(e) = self.send(job) {
                    eprintln!("sstt-daemon: writing to the worker failed: {e:#}");
                    self.queue.push_back(Event::Exited);
                }
            }
            Action::SendCancel(job) => {
                let line = protocol::cancel_line(&request_id(job));
                if let Err(e) = self.write(vec![line]) {
                    eprintln!("sstt-daemon: writing to the worker failed: {e:#}");
                    self.queue.push_back(Event::Exited);
                }
            }
            Action::Reply { job, outcome } => {
                if let Some(entry) = self.jobs.remove(&job) {
                    let _ = entry.reply.send(outcome);
                }
            }
            Action::Arm(timer, delay) => {
                self.deadlines.insert(timer, Instant::now() + delay);
            }
            Action::Disarm(timer) => {
                self.deadlines.remove(&timer);
            }
        }
    }

    fn send(&mut self, job: Job) -> Result<()> {
        let entry = self
            .jobs
            .get_mut(&job)
            .ok_or_else(|| anyhow!("job {job} is not known"))?;
        let samples = entry
            .samples
            .take()
            .ok_or_else(|| anyhow!("job {job} has no audio"))?;
        let hints = std::mem::take(&mut entry.hints);
        let State::Busy { model, .. } = &self.state else {
            bail!("no model is ready");
        };
        let options = protocol::job_options(&self.config.options, model, &hints);
        let lines = protocol::transcribe_lines(&request_id(job), &samples, &options.accepted);
        self.write(lines)
    }

    fn write(&mut self, lines: Vec<String>) -> Result<()> {
        let writer = self
            .process
            .as_ref()
            .and_then(|p| p.writer.as_ref())
            .ok_or_else(|| anyhow!("no worker is running"))?;
        for line in lines {
            writer
                .send(line)
                .map_err(|_| anyhow!("the worker's stdin is closed"))?;
        }
        Ok(())
    }

    fn spawn(&mut self) -> Result<Process> {
        check_model_file(&self.config.model)?;
        self.generation += 1;
        let generation = self.generation;
        let mut command = Command::new(&self.config.command);
        command
            .arg("worker")
            .arg(&self.config.model)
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
            .with_context(|| format!("start {} worker", self.config.command))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("sstt-daemon: worker: {line}");
            }
        });
        let (writer, mut outgoing) = mpsc::unbounded_channel::<String>();
        let failures = self.from_process.clone();
        tokio::spawn(async move {
            while let Some(line) = outgoing.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    let _ = failures.send((generation, Event::Exited));
                    return;
                }
            }
        });
        let events = self.from_process.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                let event = match lines.next_line().await {
                    Ok(Some(line)) => match protocol::parse_message(&line) {
                        Ok(message) => match event_of(message) {
                            Some(event) => event,
                            None => continue,
                        },
                        Err(e) => {
                            eprintln!("sstt-daemon: {e:#}");
                            Event::Exited
                        }
                    },
                    _ => Event::Exited,
                };
                let last = event == Event::Exited;
                if events.send((generation, event)).is_err() || last {
                    return;
                }
            }
        });
        Ok(Process {
            child,
            writer: Some(writer),
        })
    }
}

fn event_of(message: Message) -> Option<Event> {
    Some(match message {
        Message::Ready { protocol, model } => Event::Ready { protocol, model },
        Message::Fatal { error } => Event::Fatal(format!("the worker could not start: {error}")),
        Message::End { id, text } => Event::Finished {
            job: job_of(&id)?,
            outcome: Ok(text),
        },
        Message::Cancelled { id } => Event::Finished {
            job: job_of(&id)?,
            outcome: Err("cancelled".into()),
        },
        Message::Error {
            id: Some(id),
            error,
        } => Event::Finished {
            job: job_of(&id)?,
            outcome: Err(format!("the worker refused the audio: {error}")),
        },
        Message::Error { id: None, error } => {
            eprintln!("sstt-daemon: the worker reported {error}");
            Event::Exited
        }
        Message::Progress { .. } | Message::Other => return None,
    })
}

fn name(state: &State) -> &'static str {
    match state {
        State::Stopped => "stopped",
        State::Starting { .. } => "starting",
        State::Ready { .. } => "ready",
        State::Busy { .. } => "busy",
        State::Backoff { .. } => "backing off before a restart",
    }
}

//! Background commands of a kernel cell (`orcharness.run(command)`, which returns a handle at once): at most eight
//! at once, a day at most each, their output bounded, stopped with SIGTERM then SIGKILL, and
//! kept for the model to read back.
mod diagnostics;

use super::{Harness, HarnessError, Task};
use crate::secret_values::{stream, Hit, SecretValues};
use crate::taint::TaintSource;
use orcharness_kernel_frames::Stream;
use orcharness_kernel_python::{
    Breach, ExecHandler, Interrupter, KernelConfig, KernelError, KernelSupervisor, Outcome,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_JOBS: usize = 8;
/// The longest a background command may run: a day, as `orcharness.run(..., timeout=None)`.
const MAX_TIMEOUT_SECS: u64 = 24 * 60 * 60;
/// What the journal and the card keep of a command line.
const SHOWN_COMMAND_CHARS: usize = 2000;
const RETAINED_JOBS: usize = 32;
const OUTPUT_LIMIT: usize = 1024 * 1024;
/// A stopped command gets SIGTERM and `JOB_STOP_GRACE` (3 s, in the kernel's `_stop_job`)
/// to clean up; past one more second its group is killed.
const JOB_INTERRUPT_GRACE: Duration = Duration::from_secs(4);

#[derive(Default)]
struct Captured {
    text: String,
    truncated: bool,
}

pub(in crate::harness) struct JobReply {
    pub value: Value,
    pub sources: Vec<TaintSource>,
}

impl From<Value> for JobReply {
    fn from(value: Value) -> Self {
        Self {
            value,
            sources: Vec::new(),
        }
    }
}

/// `argv`, or `command`: a shell command line, run as `/bin/sh -c command`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    #[serde(default)]
    argv: Option<Vec<String>>,
    #[serde(default)]
    command: Option<String>,
    timeout: JobTimeout,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JobTimeout {
    Seconds(u64),
    Fractional(f64),
}

impl JobTimeout {
    fn seconds(&self) -> u64 {
        match *self {
            Self::Seconds(n) => n,
            Self::Fractional(n) => n.ceil() as u64,
        }
    }
}

impl Start {
    fn argv(self) -> Result<Vec<String>, String> {
        match (self.argv, self.command) {
            (Some(argv), None) => Ok(argv),
            (None, Some(command)) if !command.trim().is_empty() => {
                Ok(vec!["/bin/sh".into(), "-c".into(), command])
            }
            _ => Err("give either a nonempty command line or an argv list".into()),
        }
    }
}

/// The command as a person reads it: the line given, or the arguments joined.
pub(in crate::harness) fn shown_command(params: &Value) -> String {
    let text = match params["command"].as_str() {
        Some(command) => command.to_owned(),
        None => params["argv"]
            .as_array()
            .map(|argv| {
                argv.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default(),
    };
    text.chars().take(SHOWN_COMMAND_CHARS).collect()
}

/// The first line of the redacted command carried by a completion event.
fn command_preview(command: &Value) -> Option<String> {
    let line = command.as_str()?.trim().lines().next()?;
    let mut chars = line.chars();
    let mut preview: String = chars.by_ref().take(120).collect();
    if chars.next().is_some() {
        preview.pop();
        preview.push('…');
    }
    Some(preview)
}

#[derive(Default)]
pub(in crate::harness) struct Jobs {
    sequence: u64,
    entries: VecDeque<Job>,
}

struct Job {
    id: String,
    command: Option<String>,
    turn: u32,
    output: Arc<Mutex<Captured>>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Completion>>,
    ended: Receiver<()>,
    completion: Option<Completion>,
    journaled: bool,
    status_reported_turn: Option<u32>,
}

/// How a goal's check ended.
pub(in crate::harness) struct CheckRun {
    pub status: &'static str,
    pub exit_code: Option<i64>,
    pub duration_ms: u128,
    pub output: String,
}

struct Completion {
    status: &'static str,
    exit_code: Option<i64>,
    duration_ms: u128,
    /// The kernel cap that stopped it, for `cpu_limit` and `memory_limit`.
    limit: Option<Breach>,
    /// What prevented the job kernel from starting, when it timed out.
    error: Option<&'static str>,
}

impl Completion {
    fn payload(&self, id: &str) -> Value {
        let mut payload = json!({"id": id, "status": self.status, "exitCode": self.exit_code, "durationMs": self.duration_ms});
        if let Some(limit) = self.limit {
            payload["limit"] = json!(limit);
        }
        if let Some(error) = self.error {
            payload["error"] = json!(error);
        }
        payload
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Jobs {
    fn stop(&mut self) {
        self.stop_where(|_| true);
    }

    fn stop_where(&mut self, ends: impl Fn(&Job) -> bool) {
        for job in self.entries.iter().filter(|job| ends(job)) {
            job.cancel.store(true, Ordering::Release);
        }
        for job in self.entries.iter_mut().filter(|job| ends(job)) {
            job.finish();
        }
    }

    pub(in crate::harness) fn start(
        &mut self,
        harness: &Harness,
        config: &KernelConfig,
        scratch: &Path,
        (task, turn): (&str, u32),
        control: &super::super::TurnControl,
        params: &Value,
    ) -> Result<Value, String> {
        if !supported() {
            return Err("background commands are unavailable with this sandbox backend".into());
        }
        let start: Start = serde_json::from_value(params.clone()).map_err(|e| e.to_string())?;
        let timeout = start.timeout.seconds();
        let argv = start.argv()?;
        if argv.first().is_none_or(String::is_empty)
            || argv.len() > 128
            || argv.iter().any(|arg| arg.contains('\0'))
            || argv.iter().map(String::len).sum::<usize>() > 32 * 1024
            || !(1..=MAX_TIMEOUT_SECS).contains(&timeout)
        {
            return Err(format!("use a nonempty command (up to 128 arguments and 32 KiB) and a timeout from 1 to {MAX_TIMEOUT_SECS} seconds"));
        }
        self.collect(harness, task).map_err(|e| e.to_string())?;
        if self
            .entries
            .iter()
            .filter(|job| job.thread.is_some())
            .count()
            >= MAX_JOBS
        {
            return Err(format!(
                "{MAX_JOBS} background commands are already running: wait for one or cancel it"
            ));
        }
        if self.entries.len() == RETAINED_JOBS {
            if let Some(old) = self.entries.iter().position(|job| job.journaled) {
                self.entries.remove(old);
            }
        }
        self.sequence += 1;
        let id = format!("{turn}-{}", self.sequence);
        // The task kernel's own profile (its mode's sandbox, read-only in Plan, protected
        // paths denied): a command can do nothing a cell could not. Its HOME is its own.
        let mut config = config.clone();
        // Its CPU time follows its own timeout as a cell's follows the cell time limit
        // (4 x by default): the cell's cap would stop a long command early. The memory
        // cap stays the kernel's.
        if let Some(cpu) = config
            .limits
            .cell_cpu
            .filter(|_| !config.exec_timeout.is_zero())
        {
            let scale = timeout as f64 / config.exec_timeout.as_secs_f64();
            config.limits.cell_cpu = Duration::try_from_secs_f64(cpu.as_secs_f64() * scale).ok();
        }
        config.task_id = format!("{task}-job-{id}");
        config.scratch_dir = scratch.join("jobs").join(&id);
        config.helpers.clear();
        // A background command's files are the user's, and its arguments were judged when
        // it was started (`rlm.job_start`): its kernel reports nothing.
        config.audit = None;
        config.startup_timeout = config.startup_timeout.min(Duration::from_secs(timeout));
        config.interrupt_grace = JOB_INTERRUPT_GRACE;
        // The runner is part of the kernel image. Only the validated argv is data.
        let encoded =
            serde_json::to_string(&serde_json::to_string(&argv).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        config.helpers.push("job_runner".into());
        // The job's output is read through its handle, never cut for a model.
        config.retained_outputs = None;
        let code = format!("_orcharness_kernel_run_job({encoded})");
        let event = harness
            .record(
                task,
                Some(turn),
                "kernel.job_started",
                json!({"id": id, "command": shown_command(params), "timeout": timeout}),
            )
            .map_err(|e| e.to_string())?;
        let output = Arc::default();
        let cancel = Arc::default();
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout);
        let handler = Capture {
            output: Arc::clone(&output),
            cancel: Arc::clone(&cancel),
            control: control.clone(),
            deadline,
            interrupter: None,
            stop_asked: OnceLock::new(),
            stop_sent: AtomicBool::new(false),
        };
        let (signal, ended) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("orcharness-kernel-job".into())
            .spawn(move || {
                // A disconnected receiver wakes the host on completion or panic.
                let _signal = signal;
                run(config, code, handler, started)
            });
        let (thread, completion) = match thread {
            Ok(thread) => (Some(thread), None),
            Err(_) => (
                None,
                Some(Completion {
                    status: "launch_failed",
                    exit_code: None,
                    duration_ms: 0,
                    limit: None,
                    error: None,
                }),
            ),
        };
        self.entries.push_back(Job {
            id: id.clone(),
            command: command_preview(&event.payload["command"]),
            turn,
            output,
            cancel,
            thread,
            ended,
            completion,
            journaled: false,
            status_reported_turn: None,
        });
        self.collect(harness, task).map_err(|e| e.to_string())?;
        Ok(json!({"id": id}))
    }

    pub(in crate::harness) fn wait(
        &mut self,
        params: &Value,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let id = params["id"].as_str().ok_or("missing job id")?;
        let deadline = match &params["timeout"] {
            Value::Null => None,
            value => {
                let secs = value
                    .as_f64()
                    .ok_or("wait timeout must be seconds or None")?;
                Duration::try_from_secs_f64(secs.max(0.0))
                    .ok()
                    .and_then(|timeout| Instant::now().checked_add(timeout))
            }
        };
        if let Some(job) = self.entries.iter_mut().find(|job| job.id == id) {
            while job.thread.is_some() {
                if interrupted() {
                    return Err("the cell was interrupted while waiting for the command".into());
                }
                let remaining = deadline.map_or(Duration::MAX, |deadline| {
                    deadline.saturating_duration_since(Instant::now())
                });
                // The job itself wakes us immediately. Check the separate cell
                // interrupt, stop and limit signals even when the job is silent.
                match job
                    .ended
                    .recv_timeout(remaining.min(Duration::from_millis(25)))
                {
                    Err(RecvTimeoutError::Disconnected) => job.finish(),
                    _ if remaining.is_zero() => break,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Reuse a status already authorized and reported for this job. A pending
    /// completion takes the regular path, which records it before replying.
    pub(in crate::harness) fn reported_status(&self, turn: u32, params: &Value) -> Option<Value> {
        let id = status_id(params)?;
        self.entries
            .iter()
            .find(|job| {
                job.id == id
                    && job.status_reported_turn == Some(turn)
                    && job
                        .thread
                        .as_ref()
                        .is_none_or(|thread| !thread.is_finished())
            })
            .map(Job::status)
    }

    pub(in crate::harness) fn mark_status_reported(&mut self, turn: u32, params: &Value) {
        if let Some(job) =
            status_id(params).and_then(|id| self.entries.iter_mut().find(|job| job.id == id))
        {
            job.status_reported_turn = Some(turn);
        }
    }

    pub(in crate::harness) fn operation(
        &mut self,
        harness: &Harness,
        task: &str,
        method: &str,
        params: &Value,
        values: &SecretValues,
    ) -> Result<JobReply, String> {
        let id = params["id"].as_str().ok_or("missing job id")?;
        self.collect(harness, task).map_err(|e| e.to_string())?;
        let Some(job) = self.entries.iter().find(|job| job.id == id) else {
            if matches!(method, "rlm.job_status" | "rlm.job_wait") {
                let events = harness
                    .journal()
                    .task_events(task)
                    .map_err(|e| e.to_string())?;
                if let Some(event) = events
                    .iter()
                    .rev()
                    .find(|e| e.kind == "kernel.job_finished" && e.payload["id"] == id)
                {
                    return Ok(event.payload.clone().into());
                }
            }
            return Err("job log is unavailable (closed session or expired retention)".into());
        };
        match method {
            "rlm.job_status" | "rlm.job_wait" => Ok(job.status().into()),
            "rlm.job_cancel" => {
                if job.completion.is_none() {
                    job.cancel.store(true, Ordering::Release);
                }
                Ok(json!({"cancelling": job.completion.is_none()}).into())
            }
            "rlm.job_tail" => {
                let lines = params["lines"]
                    .as_u64()
                    .filter(|n| (1..=200).contains(n))
                    .ok_or("lines must be between 1 and 200")? as usize;
                let output = job.output.lock().unwrap_or_else(|p| p.into_inner());
                let complete = job
                    .completion
                    .as_ref()
                    .is_some_and(|end| end.exit_code.is_some());
                let (redacted, hits, redacted_found) = tail_text(
                    values,
                    &output.text,
                    complete,
                    output.truncated,
                    harness.config.baseline,
                );
                let mut sources: Vec<_> = hits
                    .iter()
                    .map(|hit| TaintSource::masked("job", None, hit))
                    .collect();
                if redacted_found {
                    sources.push(TaintSource::redacted("job", None));
                }
                if params["diagnostics"] == true {
                    let lost = output.truncated;
                    drop(output);
                    let mut status = job.status();
                    status["captureComplete"] = json!(complete);
                    return Ok(JobReply {
                        value: diagnostics::select(&redacted, lines, lost, status),
                        sources,
                    });
                }
                let tail: Vec<_> = redacted.lines().rev().take(lines).collect();
                let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
                let start = (tail.len().saturating_sub(16 * 1024)..=tail.len())
                    .find(|at| tail.is_char_boundary(*at))
                    .unwrap_or(tail.len());
                Ok(JobReply {
                    value: json!({"text": &tail[start..], "truncated": output.truncated || start != 0}),
                    sources,
                })
            }
            _ => Err("unknown job method".into()),
        }
    }

    /// Runs `command` as a background command and waits for its end: a goal's check.
    /// Recorded as noticed, so the model never hears of it as a command of its own.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::harness) fn run_to_end(
        &mut self,
        harness: &Harness,
        config: &KernelConfig,
        scratch: &Path,
        (task, turn): (&str, u32),
        control: &super::super::TurnControl,
        command: &str,
        timeout: Duration,
        values: &SecretValues,
    ) -> Result<CheckRun, String> {
        let params = json!({"command": command, "timeout": timeout.as_secs().max(1)});
        let started = self.start(harness, config, scratch, (task, turn), control, &params)?;
        let id = started["id"].as_str().unwrap_or_default().to_owned();
        if let Some(job) = self.entries.iter_mut().find(|job| job.id == id) {
            job.finish();
        }
        self.collect(harness, task).map_err(|e| e.to_string())?;
        harness
            .record(
                task,
                Some(turn),
                "kernel.jobs_noticed",
                json!({"ids": [&id]}),
            )
            .map_err(|e| e.to_string())?;
        let job = self
            .entries
            .iter()
            .find(|job| job.id == id)
            .ok_or("the check's record is gone")?;
        let completion = job.completion.as_ref().ok_or("the check did not end")?;
        let (status, exit_code, duration_ms) = (
            completion.status,
            completion.exit_code,
            completion.duration_ms,
        );
        let tail = self.operation(
            harness,
            task,
            "rlm.job_tail",
            &json!({"id": id, "lines": 200}),
            values,
        )?;
        Ok(CheckRun {
            status,
            exit_code,
            duration_ms,
            output: tail.value["text"].as_str().unwrap_or_default().to_owned(),
        })
    }

    pub(in crate::harness) fn collect(
        &mut self,
        harness: &Harness,
        task: &str,
    ) -> Result<bool, HarnessError> {
        let mut finished = false;
        for job in &mut self.entries {
            if job.thread.as_ref().is_some_and(JoinHandle::is_finished) {
                job.finish();
            }
            if let Some(completion) = job.completion.as_ref().filter(|_| !job.journaled) {
                let mut payload = completion.payload(&job.id);
                if let Some(command) = &job.command {
                    payload["command"] = json!(command);
                }
                harness.record(task, Some(job.turn), "kernel.job_finished", payload)?;
                job.journaled = true;
                finished = true;
            }
        }
        Ok(finished)
    }

    pub(in crate::harness) fn active(&self) -> bool {
        self.entries.iter().any(|job| !job.journaled)
    }

    pub(in crate::harness) fn launch_sequence(&self) -> u64 {
        self.sequence
    }
}

impl Job {
    fn status(&self) -> Value {
        self.completion.as_ref().map_or_else(
            || json!({"id": self.id, "status": "running"}),
            |finished| finished.payload(&self.id),
        )
    }

    fn finish(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.status_reported_turn = None;
            self.completion = Some(thread.join().unwrap_or(Completion {
                status: "interrupted",
                exit_code: None,
                duration_ms: 0,
                limit: None,
                error: None,
            }));
        }
    }
}

fn status_id(params: &Value) -> Option<&str> {
    let fields = params.as_object().filter(|fields| fields.len() == 1)?;
    fields.get("id")?.as_str()
}

pub(in crate::harness) fn supported() -> bool {
    // Validate process-tree cleanup on each backend before exposing background jobs there.
    // The bench container kills the process group as a kernel does, and is the boundary
    // itself; Windows waits for AppContainer validation, the SSH host fallback for its own.
    matches!(
        orcharness_kernel_sandbox::backend(),
        Some("seatbelt" | "landlock" | orcharness_kernel_sandbox::CONTAINER)
    )
}

struct Capture {
    output: Arc<Mutex<Captured>>,
    cancel: Arc<AtomicBool>,
    control: super::super::TurnControl,
    deadline: Instant,
    /// A stop interrupts the cell, whose runner sends the command SIGTERM (`_stop_job`).
    interrupter: Option<Interrupter>,
    /// When a cancel or a turn stop was first seen, and whether its interrupt went out.
    stop_asked: OnceLock<Instant>,
    stop_sent: AtomicBool,
}

impl Captured {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
        if self.text.len() > OUTPUT_LIMIT {
            // Evict in batches so every new output frame does not move a MiB.
            let cut = self.text.len() - OUTPUT_LIMIT * 3 / 4;
            let cut = self.text.ceil_char_boundary(cut);
            // If a known-format credential crosses the cut, keep enough of
            // its introducer to mask its suffix on this and later rotations.
            let crossing = orcharness_kernel_store::redact::ranges(&self.text)
                .into_iter()
                .find(|range| range.start < cut && cut < range.end);
            let mut start = cut;
            let mut prefix = "";
            if let Some(range) = crossing {
                if range.end < self.text.len() {
                    start = range.end;
                } else if self.text[range.start..].starts_with("-----BEGIN ") {
                    prefix = "-----BEGIN PRIVATE KEY-----\n";
                } else {
                    prefix = "Bearer XXXXXXXXXXXXXXXXXXXX";
                }
            }
            self.text.replace_range(..start, prefix);
            self.truncated = true;
        }
    }
}

impl ExecHandler for Capture {
    fn on_output(&mut self, _: Stream, text: &str) {
        self.output
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(text);
    }

    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        if method == "job.output" {
            let text = params["text"].as_str().ok_or("missing job output")?;
            self.on_output(Stream::Stdout, text);
            Ok(Value::Null)
        } else {
            Err(format!("{method} is unavailable in a job"))
        }
    }

    fn wake_in(&self) -> Option<Duration> {
        Some(Duration::from_millis(25))
    }

    /// A stop interrupts the command first; its kernel is killed only after the grace
    /// the command had to clean up. Past its deadline, the kernel's own wall-time limit
    /// interrupts it the same way (`exec_timeout`, then `interrupt_grace`).
    fn cancelled(&self) -> bool {
        if !self.is_interrupted() {
            return false;
        }
        let asked = *self.stop_asked.get_or_init(Instant::now);
        if !self.stop_sent.load(Ordering::Acquire)
            && self
                .interrupter
                .as_ref()
                .is_some_and(Interrupter::interrupt)
        {
            self.stop_sent.store(true, Ordering::Release);
        }
        asked.elapsed() >= JOB_INTERRUPT_GRACE
    }
}

impl Capture {
    fn is_interrupted(&self) -> bool {
        self.cancel.load(Ordering::Acquire) || self.control.stopped().is_some()
    }
}

fn run(config: KernelConfig, code: String, mut handler: Capture, started: Instant) -> Completion {
    let mut kernel = KernelSupervisor::new(config);
    handler.interrupter = Some(kernel.interrupter());
    let outcome = kernel.ensure_started().and_then(|_| {
        kernel.config.exec_timeout = handler.deadline.saturating_duration_since(Instant::now());
        if handler.is_interrupted() || Instant::now() >= handler.deadline {
            return Ok(None);
        }
        kernel.exec(&code, &mut handler).map(Some)
    });
    kernel.terminate();
    let limit = outcome
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .and_then(|outcome| outcome.limit);
    let startup_timed_out = matches!(outcome, Err(KernelError::StartupTimeout));
    let (status, exit_code) = match outcome {
        Ok(Some(outcome)) if outcome.status == Outcome::Ok => {
            let code = outcome.value.and_then(|value| value.parse().ok());
            (
                if code == Some(0) {
                    "succeeded"
                } else {
                    "failed"
                },
                code,
            )
        }
        Ok(Some(ref outcome)) if outcome.status == Outcome::CpuLimit => ("cpu_limit", None),
        Ok(Some(ref outcome)) if outcome.status == Outcome::MemoryLimit => ("memory_limit", None),
        _ if handler.is_interrupted() => ("interrupted", None),
        Err(KernelError::StartupTimeout) => ("launch_failed", None),
        _ if Instant::now() >= handler.deadline => ("timed_out", None),
        Err(_) => ("launch_failed", None),
        _ => ("failed", None),
    };
    Completion {
        status,
        exit_code,
        duration_ms: started.elapsed().as_millis(),
        limit,
        error: (status == "launch_failed" && startup_timed_out)
            .then_some("The job kernel did not start in time. The command did not run."),
    }
}

impl Harness {
    /// Collects finished job results, journals them and reports whether any became available.
    pub fn collect_rlm_jobs(&self, task: &mut Task) -> Result<bool, HarnessError> {
        task.rlm.jobs.collect(self, &task.id)
    }

    pub(in crate::harness) fn stop_rlm_jobs(&self, task: &mut Task) -> Result<(), HarnessError> {
        task.rlm.jobs.stop();
        self.collect_rlm_jobs(task).map(drop)
    }

    /// A stopped turn takes along the background commands it started (DEV-INS-327); those of
    /// earlier turns go on. Nothing for a turn that ends any other way.
    pub(in crate::harness) fn stop_turn_jobs(&self, task: &mut Task) -> Result<(), HarnessError> {
        if task.turn_control.turn_stopped().is_none() {
            return Ok(());
        }
        let turn = task.turn;
        task.rlm.jobs.stop_where(|job| job.turn == turn);
        self.collect_rlm_jobs(task).map(drop)
    }

    pub(in crate::harness) fn recover_rlm_jobs(
        &self,
        task: &str,
        events: &[orcharness_kernel_store::journal::Event],
    ) -> Result<(), HarnessError> {
        let finished: HashSet<_> = events
            .iter()
            .filter(|e| e.kind == "kernel.job_finished")
            .filter_map(|e| e.payload["id"].as_str())
            .collect();
        for started in events.iter().filter(|e| e.kind == "kernel.job_started") {
            if let Some(id) = started.payload["id"]
                .as_str()
                .filter(|id| !finished.contains(id))
            {
                let mut payload = json!({"id": id, "status": "interrupted", "durationMs": null});
                if let Some(command) = command_preview(&started.payload["command"]) {
                    payload["command"] = json!(command);
                }
                self.record(task, started.turn, "kernel.job_finished", payload)?;
            }
        }
        Ok(())
    }
}

/// What `rlm.job_tail` may show of a command's log, masked and redacted in one
/// pass over the log as it is ([`SecretValues::sanitize`]), and what was found.
/// A log still growing stops before a value that may not be complete yet
/// ([`stream::ready_end`]), then at its last full line: the final partial line
/// may hold the start of a credential.
fn tail_text(
    values: &SecretValues,
    log: &str,
    complete: bool,
    truncated: bool,
    baseline: bool,
) -> (String, Vec<Hit>, bool) {
    let ready = match complete {
        true => log,
        false => &log[..stream::ready_end(values, log)],
    };
    let sanitized = if truncated {
        values.sanitize_window(ready, values.longest().saturating_sub(1))
    } else {
        values.sanitize(ready)
    };
    let mut text = sanitized.text;
    if !complete {
        text.truncate(text.rfind('\n').map_or(0, |at| at + 1));
    }
    (text, sanitized.hits, crate::taint::tells(ready, baseline))
}

#[cfg(test)]
mod capture_tests {
    #[test]
    fn completion_command_is_the_first_line_capped_in_characters() {
        assert_eq!(
            command_preview(&json!("bun test\nls")).as_deref(),
            Some("bun test")
        );
        let line = format!("{}\nls", "é".repeat(121));
        let preview = command_preview(&json!(line)).unwrap();
        assert_eq!(preview, format!("{}…", "é".repeat(119)));
        assert_eq!(command_preview(&Value::Null), None);
    }

    use super::*;

    #[test]
    fn rolling_output_keeps_the_final_line_and_masks_a_credential_across_eviction() {
        let values = SecretValues::new(&[("test".into(), vec!["local-fixture-value".into()])]);
        let mut captured = Captured::default();
        captured.push(&"data\n".repeat(220_000));
        captured.push("final local-fixture-");
        captured.push("value\npartial");
        assert!(captured.truncated);
        assert!(captured.text.len() <= OUTPUT_LIMIT);
        let (live, hits, _) = tail_text(&values, &captured.text, false, captured.truncated, false);
        assert!(!hits.is_empty());
        assert!(!live.contains("local-fixture"));
        assert!(!live.contains("partial"));
        assert!(live.contains("final "));
        let (finished, _, _) = tail_text(&values, &captured.text, true, captured.truncated, false);
        assert!(finished.ends_with("partial"));
        let mut private = Captured::default();
        private.push("-----BEGIN PRIVATE KEY-----\n");
        for _ in 0..200 {
            private.push(&"fixture-data\n".repeat(800));
        }
        private.push("-----END PRIVATE KEY-----\nlast error\n");
        let (log, _, redacted) = tail_text(&values, &private.text, true, private.truncated, false);
        assert!(redacted);
        assert!(log.ends_with("last error\n"));
        assert!(!log.contains("fixture-data"));
    }
}

use super::{Harness, HarnessError, Task};
use crate::secret_values::{SecretValues, StreamMasker};
use crate::taint::TaintSource;
use escape_kernel::{ExecHandler, KernelConfig, KernelSupervisor, Outcome};
use escape_protocol::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_JOBS: usize = 4;
const RETAINED_JOBS: usize = 32;
const OUTPUT_LIMIT: usize = 1024 * 1024;
const KERNEL_TRUNCATION: &str = "\n[output truncated at 1 MiB]\n";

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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    argv: Vec<String>,
    timeout: u64,
}

#[derive(Default)]
pub(in crate::harness) struct Jobs {
    sequence: u64,
    entries: VecDeque<Job>,
}

struct Job {
    id: String,
    turn: u32,
    output: Arc<Mutex<Captured>>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Completion>>,
    completion: Option<Completion>,
    journaled: bool,
}

struct Completion {
    status: &'static str,
    exit_code: Option<i64>,
    duration_ms: u128,
}

impl Completion {
    fn payload(&self, id: &str) -> Value {
        json!({"id": id, "status": self.status, "exitCode": self.exit_code, "durationMs": self.duration_ms})
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Jobs {
    fn stop(&mut self) {
        for job in &self.entries {
            job.cancel.store(true, Ordering::Release);
        }
        for job in &mut self.entries {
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
            return Err("background jobs require a validated read-only sandbox backend".into());
        }
        let start: Start = serde_json::from_value(params.clone()).map_err(|e| e.to_string())?;
        if start.argv.first().is_none_or(String::is_empty)
            || start.argv.len() > 128
            || start.argv.iter().any(|arg| arg.contains('\0'))
            || start.argv.iter().map(String::len).sum::<usize>() > 32 * 1024
            || !(1..=3600).contains(&start.timeout)
        {
            return Err("use a nonempty argv (up to 128 arguments and 32 KiB) and a timeout from 1 to 3600 seconds".into());
        }
        self.collect(harness, task).map_err(|e| e.to_string())?;
        if self
            .entries
            .iter()
            .filter(|job| job.thread.is_some())
            .count()
            >= MAX_JOBS
        {
            return Err("four background jobs are already active".into());
        }
        if self.entries.len() == RETAINED_JOBS {
            if let Some(old) = self.entries.iter().position(|job| job.journaled) {
                self.entries.remove(old);
            }
        }
        self.sequence += 1;
        let id = format!("{turn}-{}", self.sequence);
        let mut config = config.clone();
        config.task_id = format!("{task}-job-{id}");
        config.sandboxed = true;
        config.read_only = true;
        config.scratch_dir = scratch.join("jobs").join(&id);
        config.helpers.clear();
        config.startup_timeout = Duration::from_secs(start.timeout.min(5));
        config.interrupt_grace = Duration::from_millis(250);
        // The runner is part of the kernel image. Only the validated argv is data.
        let encoded =
            serde_json::to_string(&serde_json::to_string(&start.argv).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        config.helpers.push("job_runner".into());
        let code = format!("_escape_run_job({encoded})");
        harness
            .record(task, Some(turn), "kernel.job_started", json!({"id": id}))
            .map_err(|e| e.to_string())?;
        let output = Arc::default();
        let cancel = Arc::default();
        let started = Instant::now();
        let deadline = started + Duration::from_secs(start.timeout);
        let handler = Capture {
            output: Arc::clone(&output),
            cancel: Arc::clone(&cancel),
            control: control.clone(),
            deadline,
        };
        let thread = std::thread::Builder::new()
            .name("escape-kernel-job".into())
            .spawn(move || run(config, code, handler, started));
        let (thread, completion) = match thread {
            Ok(thread) => (Some(thread), None),
            Err(_) => (
                None,
                Some(Completion {
                    status: "launch_failed",
                    exit_code: None,
                    duration_ms: 0,
                }),
            ),
        };
        self.entries.push_back(Job {
            id: id.clone(),
            turn,
            output,
            cancel,
            thread,
            completion,
            journaled: false,
        });
        self.collect(harness, task).map_err(|e| e.to_string())?;
        Ok(json!({"id": id}))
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
            if method == "rlm.job_status" {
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
            "rlm.job_status" => Ok(job
                .completion
                .as_ref()
                .map_or_else(
                    || json!({"id": id, "status": "running"}),
                    |finished| finished.payload(id),
                )
                .into()),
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
                let mut masker = StreamMasker::default();
                let (mut text, mut hits) = masker.push(values, 0, &output.text);
                let complete = job
                    .completion
                    .as_ref()
                    .is_some_and(|end| end.exit_code.is_some())
                    && !output.truncated;
                if complete {
                    for (_, last, found) in masker.finish(values) {
                        text.push_str(&last);
                        hits.extend(found);
                    }
                } else {
                    // The final partial line may contain the start of a credential.
                    text.truncate(text.rfind('\n').map_or(0, |at| at + 1));
                }
                let mut sources: Vec<_> = hits
                    .iter()
                    .map(|hit| TaintSource::masked("job", None, hit))
                    .collect();
                let redacted = escape_store::redact::redact(&text);
                if text != redacted {
                    sources.push(TaintSource::redacted("job", None));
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
                harness.record(
                    task,
                    Some(job.turn),
                    "kernel.job_finished",
                    completion.payload(&job.id),
                )?;
                job.journaled = true;
                finished = true;
            }
        }
        Ok(finished)
    }

    pub(in crate::harness) fn active(&self) -> bool {
        self.entries.iter().any(|job| !job.journaled)
    }
}

impl Job {
    fn finish(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.completion = Some(thread.join().unwrap_or(Completion {
                status: "interrupted",
                exit_code: None,
                duration_ms: 0,
            }));
        }
    }
}

pub(in crate::harness) fn supported() -> bool {
    // Validate process-tree cleanup on each backend before exposing background jobs there.
    matches!(escape_sandbox::backend(), Some("seatbelt" | "landlock"))
}

struct Capture {
    output: Arc<Mutex<Captured>>,
    cancel: Arc<AtomicBool>,
    control: super::super::TurnControl,
    deadline: Instant,
}

impl ExecHandler for Capture {
    fn on_output(&mut self, _: Stream, text: &str) {
        let mut output = self.output.lock().unwrap_or_else(|p| p.into_inner());
        let raw = text;
        let text = raw.strip_suffix(KERNEL_TRUNCATION).unwrap_or(raw);
        let remaining = OUTPUT_LIMIT.saturating_sub(output.text.len());
        let end = (0..=remaining.min(text.len()))
            .rev()
            .find(|at| text.is_char_boundary(*at))
            .unwrap_or_default();
        output.text.push_str(&text[..end]);
        output.truncated |= end < text.len() || raw.len() != text.len();
    }

    fn on_host_call(&mut self, method: &str, _: &Value) -> Result<Value, String> {
        Err(format!("{method} is unavailable in a job"))
    }

    fn wake_in(&self) -> Option<Duration> {
        Some(Duration::from_millis(25))
    }

    fn cancelled(&self) -> bool {
        self.is_interrupted() || Instant::now() >= self.deadline
    }
}

impl Capture {
    fn is_interrupted(&self) -> bool {
        self.cancel.load(Ordering::Acquire) || self.control.stopped().is_some()
    }
}

fn run(config: KernelConfig, code: String, mut handler: Capture, started: Instant) -> Completion {
    let mut kernel = KernelSupervisor::new(config);
    let outcome = kernel.ensure_started().and_then(|_| {
        kernel.config.exec_timeout = handler.deadline.saturating_duration_since(Instant::now());
        if handler.cancelled() {
            return Ok(None);
        }
        kernel.exec(&code, &mut handler).map(Some)
    });
    kernel.terminate();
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
        _ if handler.is_interrupted() => ("interrupted", None),
        _ if Instant::now() >= handler.deadline => ("timed_out", None),
        Err(_) => ("launch_failed", None),
        _ => ("failed", None),
    };
    Completion {
        status,
        exit_code,
        duration_ms: started.elapsed().as_millis(),
    }
}

impl Harness {
    pub fn collect_rlm_jobs(&self, task: &mut Task) -> Result<bool, HarnessError> {
        task.rlm.jobs.collect(self, &task.id)
    }

    pub(in crate::harness) fn stop_rlm_jobs(&self, task: &mut Task) -> Result<(), HarnessError> {
        task.rlm.jobs.stop();
        self.collect_rlm_jobs(task).map(drop)
    }

    pub(in crate::harness) fn recover_rlm_jobs(
        &self,
        task: &str,
        events: &[escape_store::journal::Event],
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
                self.record(
                    task,
                    started.turn,
                    "kernel.job_finished",
                    json!({"id": id, "status": "interrupted", "durationMs": null}),
                )?;
            }
        }
        Ok(())
    }
}

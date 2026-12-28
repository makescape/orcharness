//! Executing a cell: timeout, interrupt, host calls, shutdown.

use crate::limits::After;
use crate::{
    cell_commands, Breach, Event, ExecHandler, ExecOutcome, InterruptHandle, Kernel, KernelConfig,
    KernelError, KillDiagnostic, LimitsReport, Outcome, AUDIT_PREFIX, CELL_OUTPUT_LIMIT,
};
use orcharness_kernel_frames::{
    self as protocol, ExecStatus, FrameError, FromKernel, Stream, ToKernel,
};
use orcharness_kernel_sandbox as sandbox;
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl InterruptHandle {
    /// Returns false when no cell is running or the kernel is gone.
    pub fn interrupt(&self) -> bool {
        let id = self.current.load(Ordering::SeqCst);
        if id == 0 {
            return false;
        }
        let Ok(mut writer) = self.writer.lock() else {
            return false;
        };
        if self.current.load(Ordering::SeqCst) != id {
            return false;
        }
        let sent = protocol::write_frame(&mut *writer, &ToKernel::Interrupt { id }).is_ok();
        self.interrupted.fetch_max(id, Ordering::SeqCst);
        sent
    }
}

impl ExecOutcome {
    fn interrupted(duration_ms: u64) -> Self {
        Self {
            status: Outcome::Interrupted,
            value: None,
            error: None,
            duration_ms,
            limit: None,
            killed: None,
        }
    }
}

impl Kernel {
    fn frame_writer(&self) -> Result<std::sync::MutexGuard<'_, std::io::PipeWriter>, FrameError> {
        self.writer
            .lock()
            .map_err(|_| FrameError::Io(std::io::Error::other("channel lock poisoned")))
    }

    pub(crate) fn send(&self, message: &ToKernel) -> Result<(), FrameError> {
        protocol::write_frame(&mut *self.frame_writer()?, message)
    }

    fn send_cell(
        &self,
        id: u64,
        code: &str,
        handler: &dyn ExecHandler,
    ) -> Result<bool, FrameError> {
        let frame = ToKernel::Exec {
            id,
            code: code.to_owned(),
        };
        let mut writer = self.frame_writer()?;
        // Publish the interrupt target before the last check for a stop. A later
        // interrupt must wait for this lock, so it cannot overtake the exec frame.
        self.current.store(id, Ordering::SeqCst);
        if handler.skip_cell() {
            self.current.store(0, Ordering::SeqCst);
            return Ok(false);
        }
        let sent = protocol::write_frame(&mut *writer, &frame);
        if sent.is_err() {
            self.current.store(0, Ordering::SeqCst);
        }
        sent.map(|_| true)
    }

    /// Current trimmed tail of the kernel process's diagnostic output.
    pub fn stderr(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|t| t.trim().to_owned())
            .unwrap_or_default()
    }

    /// False once killed, its channel closes, or it is stopped for a cap.
    pub fn is_alive(&self) -> bool {
        self.alive
            && self.open.load(Ordering::SeqCst)
            && self
                .watch
                .as_ref()
                .is_none_or(|watch| !watch.stop_observed())
    }

    /// Started and not killed by orcharness, whatever happened since.
    pub(crate) fn started(&self) -> bool {
        self.alive
    }

    /// How the caps are held, for `kernel.started`.
    pub fn limits(&self) -> &LimitsReport {
        &self.limits
    }

    /// What the next cell's model reads when this kernel was stopped between
    /// cells, where no cell's result said so.
    pub(crate) fn unreported(&self) -> Option<String> {
        if self.stopped_for.is_some() {
            return None;
        }
        let (_, breach) = self.watch.as_ref()?.stopped()?;
        Some(breach.message(After::Between))
    }

    /// The cap this kernel was stopped for, whenever it was.
    pub fn stopped_for(&self) -> Option<Breach> {
        self.stopped_for
            .or_else(|| self.watch.as_ref()?.stopped().map(|(_, breach)| breach))
    }

    /// What it was given of the network, for `kernel.started`.
    pub(crate) fn network(&self) -> Option<crate::NetworkReport> {
        self.network.as_ref().map(crate::network::Access::report)
    }

    /// Shares the current kernel's interrupt controls with another thread.
    pub fn interrupt_handle(&self) -> InterruptHandle {
        InterruptHandle {
            writer: Arc::clone(&self.writer),
            current: Arc::clone(&self.current),
            interrupted: Arc::clone(&self.interrupted),
            open: Arc::clone(&self.open),
        }
    }

    /// Runs one cell and dispatches its output and host calls until a result or terminal failure.
    pub fn exec(
        &mut self,
        code: &str,
        config: &KernelConfig,
        handler: &mut dyn ExecHandler,
    ) -> Result<ExecOutcome, KernelError> {
        self.next_exec += 1;
        let id = self.next_exec;
        let started = Instant::now();
        if handler.cancelled() {
            self.kill();
            return Ok(ExecOutcome::interrupted(0));
        }
        // Ready before the cell's first line: a fast first request finds its way out open.
        if let Some(network) = &self.network {
            network.cell(true);
        }
        let since = cell_commands::after(self.cell_ended);
        let sent = self.send_cell(id, code, handler);
        if !matches!(sent, Ok(true)) {
            if let Some(network) = &self.network {
                network.cell(false);
            }
            let Err(error) = sent else {
                return Ok(ExecOutcome::interrupted(0));
            };
            // Stopped for a cap since `ensure_started`: the cell did not run.
            if let Some((_, breach)) = self.watch.as_ref().and_then(|w| w.stopped()) {
                return Ok(self.over(breach, After::StoppedBefore, started));
            }
            if matches!(error, FrameError::Io(_)) {
                self.kill();
            }
            return Err(error.into());
        }
        if let Some(watch) = &self.watch {
            watch.cell_started(id);
        }
        let result = self.wait_result(id, started, config, handler);
        // A killed kernel took them along.
        if self.alive && (self.overran == id || self.interrupted.load(Ordering::SeqCst) == id) {
            if let Some(commands) = &self.commands {
                commands.stop(since);
            }
        }
        self.cell_ended = cell_commands::now();
        if let Some(network) = &mut self.network {
            network.cell(false);
            // With the output of the cell or command concerned: a program that a proxy
            // refuses says `403` at best, never why.
            for notice in network.notices() {
                handler.on_output(Stream::Stderr, &format!("[orcharness] {notice}\n"));
            }
        }
        if let Some(watch) = &self.watch {
            watch.cell_finished();
        }
        self.current.store(0, Ordering::SeqCst);
        result
    }

    /// The outcome of a cell that went over `breach`, and kills the kernel
    /// unless the cell's processes survived it.
    fn over(&mut self, breach: Breach, after: After, started: Instant) -> ExecOutcome {
        if after != After::Kept {
            self.kill();
            self.stopped_for = Some(breach);
        }
        ExecOutcome {
            status: match breach {
                Breach::Memory { .. } => Outcome::MemoryLimit,
                Breach::Cpu { .. } => Outcome::CpuLimit,
            },
            value: None,
            error: Some(breach.message(after)),
            duration_ms: started.elapsed().as_millis() as u64,
            limit: Some(breach),
            killed: None,
        }
    }

    fn wait_result(
        &mut self,
        id: u64,
        started: Instant,
        config: &KernelConfig,
        handler: &mut dyn ExecHandler,
    ) -> Result<ExecOutcome, KernelError> {
        let mut deadline = started + config.exec_timeout;
        // A connection that waits for a person's answer pauses the wall clock as a host
        // call does, though the kernel runs on meanwhile.
        let waited = |kernel: &Self| {
            kernel
                .network
                .as_ref()
                .map_or(Duration::ZERO, crate::network::Access::waited)
        };
        let mut credited = waited(self);
        let mut interrupted = false;
        let mut user_interrupt = false;
        // The CPU cap the cell went over, once interrupted for it.
        let mut over_cpu: Option<Breach> = None;
        let elapsed = || started.elapsed().as_millis() as u64;
        let mut output_remaining = Some(CELL_OUTPUT_LIMIT);
        loop {
            if handler.cancelled() {
                self.kill();
                return Ok(ExecOutcome::interrupted(elapsed()));
            }
            if !interrupted {
                let now = waited(self);
                deadline += now.saturating_sub(credited);
                credited = now;
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            let wake = handler.wake_in().filter(|wake| *wake < wait);
            let event = if wait.is_zero() {
                Err(RecvTimeoutError::Timeout)
            } else {
                self.events.recv_timeout(wake.unwrap_or(wait))
            };
            match event {
                Ok(Event::Frame(FromKernel::Output {
                    exec_id,
                    stream,
                    text,
                })) if exec_id == id => {
                    forward_output(&mut output_remaining, handler, stream, &text);
                }
                // What the audit hook saw: judged at once, the kernel waits for this answer.
                Ok(Event::Frame(FromKernel::HostCall {
                    id: call,
                    exec_id,
                    method,
                    params,
                })) if exec_id == id && method.starts_with(AUDIT_PREFIX) => {
                    handler.on_audit(&method, &params);
                    self.send(&ToKernel::HostReply {
                        id: call,
                        ok: true,
                        result: Some(Value::Null),
                        error: None,
                    })?;
                }
                Ok(Event::Frame(FromKernel::HostCall {
                    id: call,
                    exec_id,
                    method,
                    params,
                })) if exec_id == id => {
                    // A blocked host call pauses the wall clock, including permission cards
                    // and background command waits. CPU and memory caps still apply.
                    let paused = Instant::now();
                    let cancelled = || {
                        interrupted
                            || self.interrupted.load(Ordering::SeqCst) == id
                            || !self.open.load(Ordering::SeqCst)
                            || self.watch.as_ref().is_some_and(|w| w.limit_reached(id))
                    };
                    let Some(result) =
                        handler.on_interruptible_host_call(&method, &params, &cancelled)
                    else {
                        if !interrupted && self.interrupted.load(Ordering::SeqCst) == id {
                            user_interrupt = true;
                            interrupted = true;
                            deadline = Instant::now() + config.interrupt_grace;
                        } else if !interrupted {
                            deadline += paused.elapsed();
                        }
                        continue;
                    };
                    let reply = match result {
                        Ok(result) => ToKernel::HostReply {
                            id: call,
                            ok: true,
                            result: Some(result),
                            error: None,
                        },
                        Err(error) => ToKernel::HostReply {
                            id: call,
                            ok: false,
                            result: None,
                            error: Some(error),
                        },
                    };
                    if !interrupted {
                        deadline += paused.elapsed();
                    }
                    self.send(&reply)?;
                }
                Ok(Event::Frame(FromKernel::Result {
                    exec_id,
                    status,
                    value,
                    error,
                    duration_ms,
                })) if exec_id == id => {
                    let status = match status {
                        ExecStatus::Ok => Outcome::Ok,
                        ExecStatus::Error => Outcome::Error,
                        ExecStatus::Interrupted => Outcome::Interrupted,
                    };
                    if let (Outcome::Interrupted, Some(breach)) = (status, over_cpu) {
                        return Ok(self.over(breach, After::Kept, started));
                    }
                    // Under a job, an allocation beyond the cap fails in Python.
                    let refused = (status == Outcome::Error
                        && error.as_deref().is_some_and(|e| e.contains("MemoryError")))
                    .then(|| self.watch.as_ref()?.refused_allocation())
                    .flatten();
                    if let Some(breach) = refused {
                        let mut outcome = self.over(breach, After::Kept, started);
                        outcome.error = Some(format!(
                            "{}\n{}",
                            error.unwrap_or_default().trim_end(),
                            outcome.error.unwrap_or_default()
                        ));
                        return Ok(outcome);
                    }
                    // Interrupted for the wall time limit, not by a person or a cap.
                    let error =
                        match status == Outcome::Interrupted && interrupted && !user_interrupt {
                            true => Some(time_limit(config, false)),
                            false => error,
                        };
                    return Ok(ExecOutcome {
                        status,
                        value,
                        error,
                        duration_ms,
                        limit: None,
                        killed: None,
                    });
                }
                Ok(Event::Limit { exec_id, breach }) => match breach {
                    // The watcher stopped the kernel already, during this cell or before it.
                    Breach::Memory { .. } => {
                        let after = match exec_id == id {
                            true => After::Stopped,
                            false => After::StoppedBefore,
                        };
                        return Ok(self.over(breach, after, started));
                    }
                    Breach::Cpu { .. } if exec_id == id && over_cpu.is_none() => {
                        over_cpu = Some(breach);
                        if !interrupted {
                            interrupted = true;
                            self.overran = id;
                            self.send(&ToKernel::Interrupt { id })?;
                            deadline = Instant::now() + config.interrupt_grace;
                        }
                    }
                    // Flagged for an earlier cell, just as it ended.
                    Breach::Cpu { .. } => {}
                },
                // Stale frames of an earlier, abandoned cell.
                Ok(Event::Frame(_)) => {}
                Ok(Event::Closed(reason)) => {
                    // Stopped by the watcher or the system for a cap: say which.
                    let watch = self.watch.as_ref();
                    let stopped = watch.and_then(|w| w.stopped()).map(|(exec_id, breach)| {
                        let after = match exec_id == id {
                            true => After::Stopped,
                            false => After::StoppedBefore,
                        };
                        (breach, after)
                    });
                    let stopped =
                        stopped.or_else(|| over_cpu.map(|breach| (breach, After::Stopped)));
                    if let Some((breach, after)) = stopped {
                        return Ok(self.over(breach, after, started));
                    }
                    self.kill();
                    let detail = [reason.unwrap_or_default(), self.stderr()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(ExecOutcome {
                        status: Outcome::Crashed,
                        value: None,
                        error: Some(
                            format!("The kernel stopped during the cell. {detail}")
                                .trim()
                                .to_owned(),
                        ),
                        duration_ms: elapsed(),
                        limit: None,
                        killed: None,
                    });
                }
                // Before the cell's deadline: the handler asked to be woken.
                Err(RecvTimeoutError::Timeout) if wake.is_some() => handler.on_wake(),
                // A card came up while nothing else did: the time it took is still to credit.
                Err(RecvTimeoutError::Timeout) if !interrupted && waited(self) > credited => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(RecvTimeoutError::Timeout) if !interrupted => {
                    interrupted = true;
                    self.overran = id;
                    self.send(&ToKernel::Interrupt { id })?;
                    deadline = Instant::now() + config.interrupt_grace;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(breach) = over_cpu {
                        return Ok(self.over(breach, After::Stopped, started));
                    }
                    // Read before the kill: whether the kernel raised the interrupt in
                    // this cell, and what it last wrote on its stderr.
                    let stderr_tail = self.stderr();
                    let killed = KillDiagnostic {
                        interrupt_raised: stderr_tail.contains(&interrupt_mark(id)),
                        stderr_tail,
                    };
                    self.kill();
                    return Ok(ExecOutcome {
                        status: if user_interrupt {
                            Outcome::Interrupted
                        } else {
                            Outcome::TimedOut
                        },
                        value: None,
                        error: Some(if user_interrupt {
                            "Cell ignored the interrupt: kernel killed.".into()
                        } else {
                            time_limit(config, true)
                        }),
                        duration_ms: elapsed(),
                        limit: None,
                        killed: Some(killed),
                    });
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.kill();
                    return Err(KernelError::Handshake("channel reader gone".into()));
                }
            }
        }
    }

    /// Requests a graceful process exit and reaps the kernel, stopping it if necessary.
    pub fn shutdown(mut self) {
        // No kill of the watcher's own once the child may be reaped below.
        if let Some(watch) = &mut self.watch {
            watch.stop();
        }
        let _ = self.send(&ToKernel::Shutdown);
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                self.alive = false;
                // Closes a Windows job's last handle, removes a Linux cgroup.
                drop(self.watch.take());
                sandbox::release(&self.profile);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.kill();
    }

    pub(crate) fn kill(&mut self) {
        if !self.alive {
            return;
        }
        self.alive = false;
        self.open.store(false, Ordering::SeqCst);
        // The watcher first: no kill of its own once the child may be reaped.
        let watch = self.watch.take().map(|mut watch| {
            watch.stop();
            watch.kill();
            watch
        });
        // SAFETY: plain syscall; the group was created in pre_exec.
        #[cfg(unix)]
        unsafe {
            libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL);
        }
        // On Windows, killing the launcher closes the job and with it the tree.
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Then its cgroup is empty and removed, its job handle closed.
        drop(watch);
        sandbox::release(&self.profile);
    }
}

fn forward_output(
    remaining: &mut Option<usize>,
    handler: &mut dyn ExecHandler,
    stream: Stream,
    text: &str,
) {
    if let Some(room) = remaining {
        if text.len() <= *room {
            *room -= text.len();
            handler.on_output(stream, text);
        } else {
            *remaining = None;
            handler.on_output_truncated();
        }
    }
}

#[cfg(test)]
#[test]
fn host_output_uses_one_byte_budget_for_both_streams() {
    #[derive(Default)]
    struct Output(Vec<(Stream, String)>, usize);
    impl ExecHandler for Output {
        fn on_output(&mut self, stream: Stream, text: &str) {
            self.0.push((stream, text.into()));
        }
        fn on_output_truncated(&mut self) {
            self.1 += 1;
        }
        fn on_host_call(
            &mut self,
            _: &str,
            _: &serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            unreachable!()
        }
    }
    let mut handler = Output::default();
    let mut remaining = Some(6);
    for (stream, text) in [
        (Stream::Stdout, "été"),
        (Stream::Stderr, "\n"),
        (Stream::Stdout, "x"),
        (Stream::Stderr, "y"),
    ] {
        forward_output(&mut remaining, &mut handler, stream, text);
    }
    assert_eq!(
        handler.0,
        [
            (Stream::Stdout, "été".into()),
            (Stream::Stderr, "\n".into())
        ]
    );
    assert_eq!(handler.1, 1);
}

impl Drop for Kernel {
    fn drop(&mut self) {
        self.kill();
    }
}

/// What the model reads of a cell stopped by the wall time limit: the limit, what was
/// lost and what survived, and how to run longer work. Model-facing, so in English.
/// What the kernel writes on its stderr as it raises the interrupt in cell `id`
/// (`_on_sigint`).
fn interrupt_mark(id: u64) -> String {
    format!("[orcharness kernel] KeyboardInterrupt raised in cell {id}")
}

fn time_limit(config: &KernelConfig, killed: bool) -> String {
    let secs = config.exec_timeout.as_secs();
    let what = match killed {
        true => format!(
            "Cell exceeded {secs} s and ignored the interrupt: kernel killed. Variables and \
             imports of earlier cells are gone; files on disk, including those this cell already \
             wrote, are kept. The next cell runs on a new kernel."
        ),
        false => format!(
            "Cell interrupted: it ran past the {secs} s a cell may run. The kernel kept its \
             state, and files this cell already wrote are kept."
        ),
    };
    let longer = match config.helpers.iter().any(|helper| helper == "rlm_jobs") {
        true => {
            "For work that takes longer, run it as a background command with its own \
             timeout: `h = orcharness.run(command, timeout=600)`, then `h.wait()`."
        }
        false => "Split longer work into cells that each end within that limit.",
    };
    format!("{what} {longer}")
}

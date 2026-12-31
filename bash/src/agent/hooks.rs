//! The hooks of the extensions around each command of a turn (`docs/agents/extensions.md`): the
//! daemon is asked before it runs and told once it ended, on a socket of its own that no command
//! of the sandbox reaches. The Kernel beside this harness runs them; without the daemon's socket,
//! as for `orcharness-bash run` alone, there is none.

use super::Harness;
use crate::os::Stream;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

/// Longer than the daemon waits for the Kernel: it always answers first, or it is gone.
const WAIT: Duration = Duration::from_secs(20);

/// The turn's line to the daemon, opened at its first command.
pub(crate) type Line = BufReader<Stream>;

fn open(socket: &Path) -> std::io::Result<Line> {
    let stream = crate::proxy::at_approval_socket(socket, |path| Stream::connect(path))?;
    stream.set_read_timeout(Some(WAIT))?;
    stream.set_write_timeout(Some(WAIT))?;
    Ok(BufReader::new(stream))
}

fn ask(line: &mut Line, asked: &Value) -> std::io::Result<Value> {
    line.get_mut().write_all(format!("{asked}\n").as_bytes())?;
    let mut answer = String::new();
    match line.read_line(&mut answer)? {
        0 => Err(std::io::ErrorKind::UnexpectedEof.into()),
        _ => Ok(serde_json::from_str(&answer)?),
    }
}

/// Why a command does not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Held {
    /// A guard refuses it, with its reason.
    Refused(String),
    /// The turn was stopped while a guard was asked: nobody refused it.
    Stopped,
}

/// A command the tool would run: what else it is given, it refuses by itself.
fn runs(input: &Value) -> bool {
    let said = |name: &str| {
        input[name]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
    };
    input["command"].is_string() && said("description")
}

impl Harness<'_> {
    /// What tells the command from the others of its turn, as the thread does.
    fn call_name(&self) -> String {
        let call = self.totals.tool_calls;
        match &self.stamp {
            Some(agent) => format!("{}-{}-{call}", agent["batch"], agent["n"]),
            None => call.to_string(),
        }
    }

    /// The daemon's answer to `event`. One that does not come ends the run: the harness that
    /// started it is gone, and no command runs that nobody follows.
    fn tell_hooks(&mut self, event: Value) -> Result<Value, String> {
        let Some(socket) = self.cfg.hook_socket.as_deref() else {
            return Ok(Value::Null);
        };
        let asked = json!({"cwd": self.cfg.workdir, "event": event});
        let line = match self.hooks.take() {
            Some(line) => Ok(line),
            None => open(socket),
        };
        let answered = line.and_then(|mut line| {
            let answer = ask(&mut line, &asked)?;
            Ok((line, answer))
        });
        match answered {
            Ok((line, answer)) => {
                self.hooks = Some(line);
                Ok(answer)
            }
            Err(_) if self.cfg.stopping() => Ok(json!({"stopped": true})),
            Err(error) => Err(format!("the harness no longer answers this turn: {error}")),
        }
    }

    /// Why the command of `input` does not run: a guard refuses it, or the turn was stopped while
    /// one was asked.
    pub(super) fn guard(&mut self, input: &Value) -> Result<Option<Held>, String> {
        if self.cfg.hook_socket.is_none() || !runs(input) {
            return Ok(None);
        }
        let said = |name: &str| {
            let text = input[name].as_str().unwrap_or_default();
            self.redactor.apply(text)
        };
        let answer = self.tell_hooks(json!({"kind": "before", "id": self.call_name(),
            "command": said("command"), "description": said("description")}))?;
        // The Stop may have come with the answer: nothing starts after it.
        let cut = self.sandbox.closing.as_ref();
        if answer["stopped"] == true
            || self.cfg.stopping()
            || cut.is_some_and(|cut| cut.load(std::sync::atomic::Ordering::Acquire))
        {
            return Ok(Some(Held::Stopped));
        }
        let reason = answer["refused"].as_str();
        Ok(reason.map(|reason| Held::Refused(reason.to_owned())))
    }

    /// Tells how the command of `input`, which ran, ended: `completed`, `failed`, or `background`
    /// for one that still runs.
    pub(super) fn observe(&mut self, input: &Value, ended: &str) -> Result<(), String> {
        if self.cfg.hook_socket.is_none() || !runs(input) {
            return Ok(());
        }
        self.tell_hooks(json!({"kind": "after", "id": self.call_name(), "ended": ended}))
            .map(drop)
    }
}

/// What the model reads of a refusal, as from the Kernel.
pub(super) fn refusal(reason: &str) -> String {
    let reason = reason.trim_end();
    let stop = match reason.ends_with(['.', '!', '?', '…']) {
        true => "",
        false => ".",
    };
    format!("REFUSED by the harness: {reason}{stop} Nothing was run.")
}

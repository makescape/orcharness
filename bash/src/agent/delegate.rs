//! `delegate` (`--delegate`): sub-agents of the run on any engine of this machine (`engines`),
//! whatever engine the run is on. Each is a whole engine whose only way to act is `bash`, on the
//! run's sandbox, proxy, approvals and journal. Its rows carry `agent`, as those of an engine's
//! own sub-agents (`children`): the thread shows both the same way.

use super::children::{CUT_SHORT, MOST};
use super::*;
use crate::engines::Engine;

/// Bytes of the reports together, at most: Claude Code keeps no longer tool result in its context.
const REPORTS: usize = 60_000;
/// After the harness's prompt, for a sub-agent.
const ROLE: &str = "\n# Your role\n\nYou are a sub-agent: another agent wrote the request below, and \
no user reads you. It works in the same directory, sometimes with other sub-agents at the same \
time: change only what the request names, and nothing when it asks for none. What you leave running \
ends with you. End without a tool call on your report, the only thing the other agent receives: what \
you found or did, the files and lines that show it, and what failed.\n";

/// The name, description and input schema of the tool.
pub(crate) fn definition(cfg: &Config) -> Option<(&'static str, String, Value)> {
    if cfg.delegates.is_empty() {
        return None;
    }
    let ids: Vec<&str> = cfg.delegates.iter().map(|engine| &*engine.id).collect();
    let names: Vec<&str> = cfg.delegates.iter().map(|engine| &*engine.name).collect();
    let description = format!(
        "Hand work to sub-agents run by another engine: {}. When the user names one of them or \
         one of its models, or wants a second opinion from another model. For anything else, work \
         yourself or use your own sub-agents. Up to {MOST} in one call, at the same time, on one \
         engine or several. Each has bash in this same working directory with your permissions, \
         and sees nothing of this conversation. The call returns their reports once all have \
         ended. Never give two of them the same file to change.",
        names.join(", ")
    );
    let schema = json!({
        "type": "object",
        "properties": {"agents": {
            "type": "array", "minItems": 1, "maxItems": MOST,
            "items": {
                "type": "object",
                "properties": {
                    "engine": {"type": "string", "enum": ids},
                    "title": {"type": "string", "description": "A few words shown to the user."},
                    "prompt": {"type": "string", "description": "The whole request: the goal, where \
                        to look, whether to change files, and what the report must hold."},
                    "model": {"type": "string", "description": "Model of that engine, when the user \
                        names one: a wrong name fails with the list. Omit for its default."},
                    "effort": {"type": "string", "enum": ["low", "medium", "high", "xhigh"],
                        "description": "Omit for its default."}
                },
                "required": ["engine", "title", "prompt"],
                "additionalProperties": false
            }
        }},
        "required": ["agents"],
        "additionalProperties": false
    });
    Some(("delegate", description, schema))
}

/// What a sub-agent's engine tells of its end, read from its rows.
#[derive(Default)]
pub(super) struct Report {
    model: Option<String>,
    answer: String,
    /// The words of its last request: its answer when the engine's result repeats none.
    last: String,
    /// Why it has none: its subscription's limit, or what broke.
    error: Option<String>,
}

impl Report {
    /// Reads `row`; `false`: it is not for the journal. A preview of a sub-agent's words would
    /// be shown as the run's own.
    pub(super) fn read(&mut self, row: &Value) -> bool {
        let text = |key: &str| row[key].as_str().filter(|text| !text.trim().is_empty());
        match row["role"].as_str() {
            Some("text_delta" | "thinking_delta") => return false,
            Some("start") => self.model = text("model").map(str::to_owned),
            Some("result") if row["is_error"] == true => {
                self.error = self.error.take().or(text("text").map(str::to_owned));
            }
            Some("assistant") => self.last = text("text").unwrap_or_default().to_owned(),
            Some("result") => {
                let last = std::mem::take(&mut self.last);
                self.answer = text("text").map_or(last, str::to_owned);
            }
            // The subscription's limit says more than the failure it causes.
            Some("refusal") => {
                self.error = text("text").map(str::to_owned).or(self.error.take());
            }
            Some("error") => self.error = self.error.take().or(text("error").map(str::to_owned)),
            _ => {}
        }
        true
    }
}

struct Ended {
    ok: bool,
    model: Option<String>,
    text: String,
    totals: Totals,
}

struct Asked<'v> {
    engine: &'v Engine,
    title: &'v str,
    prompt: &'v str,
    model: Option<&'v str>,
    effort: Option<&'v str>,
}

fn asked<'v>(input: &'v Value, engines: &'v [Engine]) -> Result<Vec<Asked<'v>>, String> {
    let agents = input["agents"].as_array().map_or(&[][..], Vec::as_slice);
    if agents.is_empty() || agents.len() > MOST {
        return Err(format!("`agents` holds 1 to {MOST} sub-agents"));
    }
    let text = |agent: &'_ Value, key: &str| {
        let text = agent[key].as_str().map(str::trim);
        text.is_some_and(|text| !text.is_empty())
    };
    agents
        .iter()
        .enumerate()
        .map(|(at, agent)| {
            for key in ["title", "prompt"] {
                if !text(agent, key) {
                    return Err(format!("sub-agent {} has no `{key}`", at + 1));
                }
            }
            let engine = engines.iter().find(|engine| agent["engine"] == *engine.id);
            let engine = engine.ok_or_else(|| {
                let ids: Vec<&str> = engines.iter().map(|engine| &*engine.id).collect();
                format!(
                    "sub-agent {}: `engine` is one of {}",
                    at + 1,
                    ids.join(", ")
                )
            })?;
            Ok(Asked {
                engine,
                title: agent["title"].as_str().unwrap_or_default().trim(),
                prompt: agent["prompt"].as_str().unwrap_or_default(),
                model: agent["model"].as_str().filter(|_| text(agent, "model")),
                effort: agent["effort"].as_str().filter(|_| text(agent, "effort")),
            })
        })
        .collect()
}

/// How much of each text is kept so that all hold in `room`: the short ones leave theirs.
fn shares(lengths: &[usize], mut room: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|&at| lengths[at]);
    let mut shares = vec![0; lengths.len()];
    for (done, at) in order.into_iter().enumerate() {
        shares[at] = lengths[at].min(room / (lengths.len() - done));
        room -= shares[at];
    }
    shares
}

impl<'a> Harness<'a> {
    /// One `delegate` call: its text for the model, and whether it is an error.
    pub(crate) fn delegate(&mut self, input: &Value) -> Result<(String, bool), String> {
        let refused = |why: &str| Ok((format!("error: {why}"), true));
        if self.stamp.is_some() {
            return refused("a sub-agent cannot delegate");
        }
        let run = self.cfg;
        let asked = match asked(input, &run.delegates) {
            Ok(asked) => asked,
            Err(why) => return refused(&why),
        };
        let batch = self.batches.fetch_add(1, Relaxed) + 1;
        let dirs: Vec<PathBuf> = (1..=asked.len())
            .map(|n| self.run_dir.join(format!("agent-{batch}-{n}")))
            .collect();
        for dir in &dirs {
            crate::os::private_dir(&mut std::fs::DirBuilder::new())
                .create(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let configs: Vec<Config> = asked
            .iter()
            .zip(&dirs)
            .map(|(asked, dir)| Config {
                task: asked.prompt.to_owned(),
                backend: asked.engine.kind,
                agent: asked.engine.agent.clone(),
                model: asked
                    .model
                    .unwrap_or(asked.engine.default_model())
                    .to_owned(),
                effort: asked.effort.map(str::to_owned),
                fast: None,
                account_home: None,
                session: None,
                resume: false,
                then: None,
                // Its own: Claude Code consumes the file it reads.
                stop_file: Some(dir.join("stop")),
                // The cards stay ours: no classifier judges the commands of a sub-agent.
                attended: false,
                subagents: false,
                delegates: Vec::new(),
                meter: false,
                // What its engine cannot carry, whatever the run's does.
                view_media: self.cfg.view_media && asked.engine.native(),
                web_search: self.cfg.web_search && asked.engine.native(),
                ..self.cfg.clone()
            })
            .collect();
        let mut lanes = Vec::new();
        for (n, (cfg, dir)) in configs.iter().zip(&dirs).enumerate() {
            let mut lane: Harness<'_> = self.lane(json!({"batch": batch, "n": n + 1}))?;
            lane.cfg = cfg;
            lane.engine_dir.clone_from(dir);
            lane.environment.clone_from(&self.environment);
            lane.sandbox.stop_file.clone_from(&cfg.stop_file);
            lane.report = Some(Arc::default());
            lanes.push(lane);
        }
        // The whole call goes with its first row, as in the Kernel's transcript: a client reads
        // there the model asked for each sub-agent.
        let call: Vec<Value> = (asked.iter())
            .map(|asked| {
                json!({"engine": asked.engine.id, "title": asked.title, "model": asked.model})
            })
            .collect();
        for (n, (lane, asked)) in lanes.iter().zip(&asked).enumerate() {
            let mut row = json!({"role": "agent", "step": "started", "opens": n == 0,
                "engine": asked.engine.id,
                "title": asked.title, "model": asked.model, "effort": asked.effort});
            if n == 0 {
                row["agents"] = json!(call);
            }
            lane.write(row)?;
        }
        // What Claude Code's classifier lets through is the run's own commands, not theirs.
        let judged = (self.approvals.as_ref()).is_some_and(|approvals| approvals.judged(false));
        let stop = self.cfg.stop_file.clone();
        let ended: Vec<Ended> = std::thread::scope(|scope| {
            let working: Vec<_> = lanes
                .into_iter()
                .zip(&asked)
                .map(|(lane, asked)| scope.spawn(move || lane.work(asked)))
                .collect();
            let mut told = false;
            while working.iter().any(|agent| !agent.is_finished()) {
                if !told && stop.as_ref().is_some_and(|file| file.exists()) {
                    let files = configs.iter().filter_map(|cfg| cfg.stop_file.as_ref());
                    told = files.fold(true, |all, file| all & File::create(file).is_ok());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let lost = |_| Ended {
                ok: false,
                model: None,
                text: "error: this sub-agent broke down".into(),
                totals: Totals::default(),
            };
            let ended = working.into_iter().map(|agent| agent.join());
            ended.map(|ended| ended.unwrap_or_else(lost)).collect()
        });
        if judged && let Some(approvals) = &self.approvals {
            approvals.judged(true);
        }
        self.write(
            json!({"role": "agent", "step": "closed", "turn": self.totals.turns,
            "agent": {"batch": batch}}),
        )?;
        let lengths: Vec<usize> = ended.iter().map(|agent| agent.text.len()).collect();
        let mut text = String::new();
        for (n, (agent, share)) in ended.iter().zip(shares(&lengths, REPORTS)).enumerate() {
            let model = agent.model.as_deref().map(|model| format!(", {model}"));
            text.push_str(&format!(
                "{}## {}. {} ({}{}){}\n\n{}\n",
                if n == 0 { "" } else { "\n" },
                n + 1,
                asked[n].title,
                asked[n].engine.name,
                model.unwrap_or_default(),
                if agent.ok { "" } else { ": no report" },
                crate::bash::truncate(&agent.text, 0, share),
            ));
        }
        let failed = ended.iter().all(|agent| !agent.ok);
        for (agent, asked) in ended.into_iter().zip(&asked) {
            self.totals.delegated(agent, &asked.engine.id);
        }
        Ok((self.redactor.apply(&text), failed))
    }

    /// The whole work of a sub-agent, in its own harness.
    fn work(mut self, asked: &Asked) -> Ended {
        let failed = self.sandbox.loopback.as_ref().err().cloned();
        let system = system_prompt(self.cfg, &mut self.sandbox, failed.as_deref());
        let stop = system.and_then(|(system, _)| {
            let system = system + ROLE;
            let mut engine = asked.engine.backend(&self.token);
            engine.run(&mut self, &system)
        });
        let report = self.report.take().unwrap_or_default();
        let Report {
            model,
            answer,
            error,
            ..
        } = std::mem::take(&mut *report.lock().unwrap());
        // An error names what broke, a stop only which kind of end it is.
        let stop = stop.unwrap_or_else(|why| why);
        let (ok, text) = match stop.as_str() {
            "end_turn" if !answer.is_empty() => (true, answer),
            "end_turn" => (false, "It ended without a report.".into()),
            "stopped" => (false, CUT_SHORT.into()),
            _ => (false, format!("error: {}", error.unwrap_or(stop))),
        };
        // A name it does not have: the main agent reads those it has.
        let text = match asked.model.filter(|_| !ok && text.contains("model")) {
            Some(model) => match asked.engine.models() {
                Ok(models) if models.iter().all(|known| known["id"] != model) => {
                    let ids: Vec<&str> = models.iter().filter_map(|m| m["id"].as_str()).collect();
                    format!(
                        "{text}\nThe models of {}: {}",
                        asked.engine.name,
                        ids.join(", ")
                    )
                }
                _ => text,
            },
            None => text,
        };
        let row = json!({"role": "agent", "step": "finished", "ok": ok, "text": text});
        // The run itself says when its journal cannot be written.
        let _ = self.write(row);
        Ended {
            ok,
            model,
            text,
            totals: std::mem::take(&mut self.totals),
        }
    }
}

impl Totals {
    /// Counts `agent` with the run. Its tokens stay apart until the end: the engine's own
    /// totals, which correct the run's, know nothing of them.
    /// `engine` names a model it did not tell.
    fn delegated(&mut self, agent: Ended, engine: &str) {
        let totals = agent.totals;
        self.agent_requests += totals.turns;
        self.tool_calls += totals.tool_calls;
        self.tool_errors += totals.tool_errors;
        let mut add = |model: &str, tokens: [u64; 4]| {
            if tokens == [0; 4] {
                return;
            }
            let sums = self.elsewhere.entry(model.to_owned()).or_default();
            sums.iter_mut().zip(tokens).for_each(|(sum, n)| *sum += n);
        };
        match totals
            .models
            .as_object()
            .filter(|models| !models.is_empty())
        {
            Some(models) => {
                for (model, tokens) in models {
                    add(model, TOKENS.map(|key| tokens[key].as_u64().unwrap_or(0)));
                }
            }
            None => add(
                agent.model.as_deref().unwrap_or(engine),
                [
                    totals.input_tokens,
                    totals.output_tokens,
                    totals.cache_read_tokens,
                    totals.cache_write_tokens,
                ],
            ),
        }
    }

    /// The run is over: the tokens of its sub-agents join its own.
    pub(super) fn settle(&mut self) {
        for (model, tokens) in std::mem::take(&mut self.elsewhere) {
            let sums = [
                &mut self.input_tokens,
                &mut self.output_tokens,
                &mut self.cache_read_tokens,
                &mut self.cache_write_tokens,
            ];
            sums.into_iter().zip(tokens).for_each(|(sum, n)| *sum += n);
            // Without it, a reader adds the requests of the journal up, theirs among them.
            if let Value::Object(models) = &mut self.models {
                let known = models.entry(model).or_insert(json!({}));
                for (key, n) in TOKENS.iter().zip(tokens) {
                    known[*key] = json!(known[*key].as_u64().unwrap_or(0) + n);
                }
            }
        }
    }
}

const TOKENS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_share_the_room_and_the_short_ones_leave_theirs() {
        assert_eq!(shares(&[10, 20], 100), [10, 20]);
        assert_eq!(shares(&[500, 10, 500], 210), [100, 10, 100]);
        assert_eq!(shares(&[], 10), [0usize; 0]);
    }

    #[test]
    fn a_call_names_what_it_lacks() {
        let engines = [Engine {
            id: "codex".into(),
            name: "Codex".into(),
            provider: Default::default(),
            kind: BackendKind::Codex,
            agent: None,
        }];
        let agent = |title: &str, prompt: &str| json!({"engine": "codex", "title": title, "prompt": prompt});
        let why = |input: Value| asked(&input, &engines).err().unwrap_or_default();
        assert!(why(json!({})).contains("1 to 10"));
        assert!(why(json!({"agents": vec![agent("t", "p"); 11]})).contains("1 to 10"));
        assert_eq!(
            why(json!({"agents": [agent("t", "p"), agent("t", " ")]})),
            "sub-agent 2 has no `prompt`"
        );
        assert_eq!(why(json!({"agents": [agent("t", "p")]})), "");
        let other = json!({"engine": "gpt", "title": "t", "prompt": "p"});
        assert_eq!(
            why(json!({"agents": [other]})),
            "sub-agent 1: `engine` is one of codex"
        );
    }

    /// The subscription's limit is the reason told, whichever row comes first, and a preview of
    /// its words is not journaled: the app would show it as the run's.
    #[test]
    fn a_report_keeps_the_reason_that_helps() {
        let mut report = Report::default();
        assert!(!report.read(&json!({"role": "text_delta", "text": "H"})));
        for row in [
            json!({"role": "start", "model": "gpt"}),
            json!({"role": "error", "error": "exited"}),
            json!({"role": "refusal", "text": "Weekly limit reached"}),
            json!({"role": "result", "is_error": true, "text": "failed"}),
        ] {
            assert!(report.read(&row));
        }
        assert_eq!(report.error.as_deref(), Some("Weekly limit reached"));
        assert_eq!(report.model.as_deref(), Some("gpt"));
        assert!(report.answer.is_empty());
        let mut report = Report::default();
        report.read(&json!({"role": "assistant", "text": "First, a look."}));
        report.read(&json!({"role": "assistant", "text": "All good."}));
        report.read(&json!({"role": "result", "is_error": false}));
        assert_eq!(report.answer, "All good.");
    }

    /// Claude Code's totals name its models alone: those of its sub-agents join them at the end.
    #[test]
    fn the_tokens_of_the_sub_agents_join_the_run_s_at_its_end() {
        let mut totals = Totals {
            input_tokens: 5,
            models: json!({"opus": {"input_tokens": 5, "output_tokens": 0}}),
            ..Default::default()
        };
        totals.delegated(
            Ended {
                ok: true,
                model: Some("gpt".into()),
                text: String::new(),
                totals: Totals {
                    turns: 2,
                    input_tokens: 7,
                    output_tokens: 3,
                    ..Default::default()
                },
            },
            "codex",
        );
        assert_eq!(totals.input_tokens, 5);
        totals.settle();
        assert_eq!((totals.input_tokens, totals.output_tokens), (12, 3));
        assert_eq!(totals.models["gpt"]["input_tokens"], 7);
        assert_eq!(totals.models["opus"]["input_tokens"], 5);
        assert_eq!(totals.agent_requests, 2);
    }
}

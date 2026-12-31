//! Claude titles use the daemon's session and usage journal, independently of its runner.

use super::*;
use crate::{claude, claude_title};

pub(super) struct Job {
    stop: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
}

impl Job {
    pub(super) fn pending(&self) -> bool {
        !self.worker.is_finished()
    }

    pub(super) fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Daemon {
    pub(super) fn start_title(self: &Arc<Self>, state: &mut State, id: &str, text: &str) {
        state.titles.retain(|_, job| !job.worker.is_finished());
        let session = &state.sessions[id];
        let login = session.login.clone();
        let protected = session.history.protected();
        let turn_stopping = Arc::clone(&session.stopping);
        let prompt = claude_title::prompt_prefix(text).to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&stop);
        let daemon = Arc::downgrade(self);
        let task = id.to_owned();
        match thread::Builder::new()
            .name("session title".into())
            .spawn(move || {
                let reply = claude_title::request(
                    &prompt,
                    &|| cancelled.load(Ordering::Acquire) || turn_stopping.load(Ordering::Acquire),
                    |_| {
                        let mut command = claude::base_command(login.home.as_deref())?;
                        if protected {
                            claude::explicit_rules(&mut command);
                        }
                        os::detach(&mut command);
                        Ok(command)
                    },
                    |child| os::kill_group(child.id()),
                );
                if let Some(daemon) = daemon.upgrade() {
                    let mut state = daemon.state.lock().unwrap();
                    record(&mut state, &task, reply, cancelled.load(Ordering::Acquire));
                }
            }) {
            Ok(worker) => {
                state.titles.insert(id.to_owned(), Job { stop, worker });
            }
            Err(_) => record(
                state,
                id,
                claude_title::Reply {
                    title: Err("Cannot start title worker".into()),
                    usage: None,
                },
                false,
            ),
        }
    }

    pub(super) fn stop_titles(&self) {
        let jobs = {
            let mut state = self.state.lock().unwrap();
            state.shutdown = true;
            std::mem::take(&mut state.titles)
        };
        for job in jobs.values() {
            job.cancel();
        }
        for job in jobs.into_values() {
            let _ = job.worker.join();
        }
    }
}

fn record(state: &mut State, id: &str, reply: claude_title::Reply, stopped: bool) {
    let Some(session) = state.sessions.get_mut(id) else {
        return;
    };
    let now = now_millis();
    let mut seq = state.sequence;
    let previous_usage = session.usage.len();
    let previous_events = session.turn_events.len();
    let mut changed = false;
    if let Some(usage) = reply.usage {
        seq += 1;
        session.add_usage(json!({
            "taskId": id, "kind": "budget.usage", "seq": seq, "turn": 1, "tsMs": now,
            "payload": {
                "source": "session_title", "engine": ENGINE, "usd": usage.usd,
                "models": [{
                    "model": claude_title::MODEL, "input": usage.input, "output": usage.output,
                    "cacheRead": usage.cache_read, "cacheWrite": usage.cache_write + usage.cache_write_long,
                    "usd": usage.usd,
                }],
            },
        }));
    }
    let title = if stopped {
        Err("Title request stopped".into())
    } else {
        reply.title
    };
    let event = match title {
        _ if session.state == "closed" => None,
        Ok(title) if session.title.is_none() => {
            changed = true;
            session.title = Some(title.clone());
            Some(("task.title_set", json!({"title": title, "automatic": true})))
        }
        Err(error) => Some(("task.title_generation_failed", json!({"error": error}))),
        _ => None,
    };
    if let Some((kind, payload)) = event {
        seq += 1;
        session.turn_events.push(json!({
            "taskId": id, "kind": kind, "seq": seq, "turn": 1, "tsMs": now, "payload": payload,
        }));
    }
    if seq == state.sequence {
        return;
    }
    if session.save(id).is_err() {
        session.usage.truncate(previous_usage);
        session.turn_events.truncate(previous_events);
        if changed {
            session.title = None;
        }
        return;
    }
    state.sequence = seq;
    if changed {
        emit(
            state,
            json!({
                "type": "sessionMetadataChanged", "taskId": id, "seq": seq,
                "title": state.sessions[id].title,
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_an_idle_session_cancels_the_worker_and_rejects_a_late_title() {
        let (session, _fixture) = fixture_session("closed-title");
        let data = session.runs.clone();
        let daemon = Arc::new(Daemon {
            org: Default::default(),
            data: data.clone(),
            state: Mutex::new(State::default()),
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        });
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut state = daemon.state.lock().unwrap();
            state.sessions.insert("closed".into(), session);
            state.titles.insert(
                "closed".into(),
                Job {
                    stop: Arc::clone(&stop),
                    worker: thread::spawn(|| {}),
                },
            );
        }
        let output = Arc::new(Writer::new(Output::Stdio(
            File::create(data.join("rpc")).unwrap(),
        )));
        daemon
            .request("harness_close", &json!({"taskId":"closed"}), &output)
            .unwrap();
        assert!(stop.load(Ordering::Acquire));

        let mut state = daemon.state.lock().unwrap();
        record(
            &mut state,
            "closed",
            claude_title::Reply {
                title: Ok("Late title".into()),
                usage: None,
            },
            false,
        );
        assert_eq!(state.sessions["closed"].state, "closed");
        assert!(state.sessions["closed"].title.is_none());
        assert!(state.sessions["closed"].turn_events.is_empty());
    }

    #[test]
    fn old_session_files_load_and_an_existing_title_wins() {
        let (session, _fixture) = fixture_session("title-metadata");
        let data = tempfile::tempdir().unwrap();
        let runs = data.path().join("desk-title");
        fs::create_dir(&runs).unwrap();
        fs::write(
            runs.join("session.json"),
            json!({
                "taskId": "desk-title", "folder": session.folder, "created": 4,
            })
            .to_string(),
        )
        .unwrap();

        let mut state = read_sessions(data.path()).unwrap();
        assert!(state.sessions["desk-title"].view("desk-title")["title"].is_null());
        state.sessions.get_mut("desk-title").unwrap().title = Some("Manual title".into());
        record(
            &mut state,
            "desk-title",
            claude_title::Reply {
                title: Ok("Automatic title".into()),
                usage: Some(claude_title::Usage {
                    input: 20,
                    output: 5,
                    cache_read: 0,
                    cache_write: 0,
                    cache_write_long: 0,
                    usd: Some(0.001),
                }),
            },
            false,
        );
        assert_eq!(state.sequence, 5);
        let reopened = read_sessions(data.path()).unwrap();
        let session = &reopened.sessions["desk-title"];
        assert_eq!(session.view("desk-title")["title"], "Manual title");
        assert!(session.turn_events.is_empty());
        assert_eq!(session.usage[0]["payload"]["added"]["usd"], 0.001);
    }
}

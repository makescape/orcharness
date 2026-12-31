//! The notes kept between sessions as a window reads and changes them (`harness_memory*`). Their
//! rules are the core's (`harness::memory`); here are the calls and their answers. They work
//! with the flag `memory.notes` off, which gives nothing and keeps nothing new.
use crate::api::{dir_path, project_path};
use crate::HarnessHost;
use orcharness_kernel_core::harness::memory::{
    Decision, NoteState, NoteView, Origin, Recipient, ScopeView, Verdict, Why,
};
use orcharness_kernel_core::harness::HarnessError;
use orcharness_rpc::memory::{
    MemoryAdd, MemoryCapabilities, MemoryDecide, MemoryDecided, MemoryDecision, MemoryForget,
    MemoryForgotten, MemoryNote, MemoryOrigin, MemoryQuery, MemoryRecipient, MemoryReplaced,
    MemoryResume, MemoryScope, MemoryScopeName, MemoryState, MemorySuspended, MemoryView,
};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// `memoryProtocol` of `harness_status`.
pub(crate) fn capabilities(enabled: bool) -> MemoryCapabilities {
    MemoryCapabilities {
        memory_protocol: Some(1),
        memory_notes: Some(enabled),
    }
}

fn said(error: HarnessError) -> String {
    error.to_string()
}

fn json(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn args<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, String> {
    T::deserialize(params).map_err(crate::rpc::invalid_params)
}

fn folder(path: Option<&str>) -> Result<Option<PathBuf>, String> {
    path.map(|path| dir_path(path).map(PathBuf::from))
        .transpose()
}

pub(crate) fn rpc(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    let harness = &host.ready_ref()?.harness;
    match method {
        "harness_memory" => {
            let call: MemoryQuery = match params.is_null() {
                true => MemoryQuery::default(),
                false => args(params)?,
            };
            let folder = folder(call.folder.as_deref())?;
            let view = harness.memory(folder.as_deref()).map_err(said)?;
            json(MemoryView {
                enabled: view.enabled,
                project: view.project.as_deref().map(shown),
                scopes: view.scopes.into_iter().map(scope).collect(),
                unreadable: view.unreadable,
            })
        }
        "harness_memory_add" => {
            let call: MemoryAdd = args(params)?;
            let user = call.scope == MemoryScopeName::User;
            let folder = folder(call.folder.as_deref())?;
            harness
                .memory_add(&call.key, user, folder.as_deref(), &call.text)
                .map_err(said)
                .and_then(|added| json(note(added)))
        }
        "harness_memory_decide" => {
            let call: MemoryDecide = args(params)?;
            let folder = folder(call.folder.as_deref())?;
            let decided = harness.memory_decide(Decision {
                id: &call.id,
                version: call.version,
                verdict: match call.decision {
                    MemoryDecision::Approve | MemoryDecision::Confirm => Verdict::Approve,
                    MemoryDecision::Refuse => Verdict::Refuse,
                },
                text: call.text.as_deref(),
                user: call.scope.map(|scope| scope == MemoryScopeName::User),
                folder: folder.as_deref(),
            });
            let note = decided.map_err(said)?.map(note);
            json(MemoryDecided {
                refused: note.is_none(),
                note,
            })
        }
        "harness_memory_forget" => {
            let call: MemoryForget = args(params)?;
            let done = harness.memory_forget(&call.ids).map_err(said)?;
            json(MemoryForgotten {
                forgotten: done.forgotten as u32,
                sessions: done.sessions.into_iter().map(recipient).collect(),
                unreadable: done.unreadable as u32,
            })
        }
        "harness_memory_resume" => {
            let call: MemoryResume = args(params)?;
            // As listed: nothing is at that path any more, so it is not resolved.
            let from = project_path(&call.project)?;
            let to = PathBuf::from(dir_path(&call.folder)?);
            let there = harness.memory_resume(&from, &to).map_err(said)?;
            json(scope(there))
        }
        _ => Err("unknown method".into()),
    }
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn scope(view: ScopeView) -> MemoryScope {
    MemoryScope {
        scope: match view.project {
            Some(_) => MemoryScopeName::Project,
            None => MemoryScopeName::User,
        },
        project: view.project.as_deref().map(shown),
        present: view.present,
        used: view.used as u64,
        limit: view.limit as u64,
        notes: view.notes.into_iter().map(note).collect(),
    }
}

fn note(view: NoteView) -> MemoryNote {
    let (state, why) = match view.state {
        NoteState::Proposed => (MemoryState::Proposed, None),
        NoteState::Active => (MemoryState::Active, None),
        NoteState::Stale => (MemoryState::Stale, None),
        NoteState::Suspended(why) => (
            MemoryState::Suspended,
            Some(match why {
                Why::File => MemorySuspended::File,
                Why::Folder => MemorySuspended::Folder,
                Why::Launch => MemorySuspended::Launch,
                Why::Moved => MemorySuspended::Moved,
            }),
        ),
    };
    MemoryNote {
        id: view.id,
        version: view.version,
        text: view.text,
        state,
        why,
        origin: origin(view.origin),
        created_ms: view.created_ms,
        confirmed_ms: view.confirmed_ms,
        until_ms: view.until_ms,
        replaces: view.replaces.map(|(id, text)| MemoryReplaced { id, text }),
    }
}

fn origin(origin: Origin) -> MemoryOrigin {
    MemoryOrigin {
        agent: origin.agent,
        session: origin.session.map(|task_id| MemoryRecipient {
            harness: origin.harness.unwrap_or_else(|| "kernel".into()),
            task_id,
        }),
        engine: origin.engine,
        turn: origin.turn,
        sources: origin.sources,
        sources_known: origin.sources_known,
    }
}

fn recipient(recipient: Recipient) -> MemoryRecipient {
    MemoryRecipient {
        harness: recipient.harness,
        task_id: recipient.task_id,
    }
}

#[cfg(test)]
mod tests {
    use crate::rpc::dispatch;
    use crate::HarnessHost;
    use serde_json::{json, Value};
    use std::path::{Path, PathBuf};

    struct Place {
        _dir: tempfile::TempDir,
        data: PathBuf,
        project: PathBuf,
    }

    fn place() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let (data, project) = (root.join("data"), root.join("project"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir(&project).unwrap();
        Place {
            _dir: dir,
            data,
            project,
        }
    }

    fn host(data: &Path, on: bool) -> HarnessHost {
        std::fs::write(
            data.join("flags.json"),
            json!({ "memory.notes": on }).to_string(),
        )
        .unwrap();
        HarnessHost::open(data.to_owned())
    }

    fn add(host: &HarnessHost, key: &str, project: &Path, text: &str) -> Result<Value, String> {
        let call = json!({ "key": key, "scope": "project", "folder": project, "text": text });
        dispatch(host, "harness_memory_add", call)
    }

    #[test]
    fn a_note_is_written_read_corrected_and_forgotten_by_the_calls() {
        let place = place();
        let host = host(&place.data, true);
        let status = serde_json::to_value(host.status()).unwrap();
        assert_eq!(status["memoryProtocol"], 1);
        assert_eq!(status["memoryNotes"], true);
        // Nothing was kept yet: no folder is made for a reading.
        let empty = dispatch(&host, "harness_memory", Value::Null).unwrap();
        let user =
            json!({ "scope": "user", "present": true, "used": 0, "limit": 2048, "notes": [] });
        let nothing = json!({ "enabled": true, "scopes": [user], "unreadable": [] });
        assert_eq!(empty, nothing);
        assert!(!place.data.join("memory").exists());

        let first = add(&host, "client-key-1", &place.project, "tests need Docker").unwrap();
        assert_eq!(first["state"], "active");
        assert_eq!(first["version"], 1);
        assert_eq!(
            first["origin"],
            json!({ "agent": false, "sources": [], "sourcesKnown": true })
        );
        // The answer was lost: the same request gives the same note.
        let again = add(&host, "client-key-1", &place.project, "tests need Docker").unwrap();
        assert_eq!(again, first);
        let listed = dispatch(&host, "harness_memory", json!({ "folder": place.project })).unwrap();
        assert_eq!(listed["project"], place.project.display().to_string());
        assert_eq!(listed["scopes"][1]["notes"], json!([first]));
        assert_eq!(listed["scopes"][1]["limit"], 6144);

        let decide = |version: u64, decision: &str, text: Option<&str>| {
            let mut call = json!({ "id": first["id"], "version": version, "decision": decision });
            if let Some(text) = text {
                call["text"] = json!(text);
            }
            dispatch(&host, "harness_memory_decide", call)
        };
        let corrected = decide(1, "confirm", Some("tests need Podman")).unwrap();
        assert_eq!(corrected["refused"], false);
        assert_eq!(corrected["note"]["version"], 2);
        let old = decide(1, "approve", None).unwrap_err();
        assert!(old.starts_with("memory_version: "), "{old}");
        let forget = json!({ "ids": [first["id"]] });
        let done = dispatch(&host, "harness_memory_forget", forget.clone()).unwrap();
        assert_eq!(
            done,
            json!({ "forgotten": 1, "sessions": [], "unreadable": 0 })
        );
        let done = dispatch(&host, "harness_memory_forget", forget).unwrap();
        assert_eq!(done["forgotten"], 0);
        assert_eq!(
            decide(2, "refuse", None).unwrap(),
            json!({ "refused": true })
        );
    }

    /// Nobody chose: on, for this harness and for Bash, which asks here. Turned off in a window,
    /// off for both once the harness opens again, and it stays so.
    #[test]
    fn the_notes_are_on_by_default_for_both_harnesses_and_a_choice_is_kept() {
        let place = place();
        let bash = |host: &HarnessHost| {
            let asked = json!({
                "op": "memory", "session": "s", "engine": "codex", "folder": place.project,
                "whole": true,
            });
            dispatch(host, "harness_mcp_gateway", asked).unwrap()
        };
        let flag = |views: Value| {
            let views = views.as_array().unwrap().clone();
            let of = |view: &Value| view["name"] == "memory.notes";
            let view = views.into_iter().find(of).unwrap();
            assert_eq!(view["settable"], true);
            (
                view["on"].clone(),
                view["next"].clone(),
                view["source"].clone(),
            )
        };
        let host = HarnessHost::open(place.data.clone());
        assert_eq!(
            serde_json::to_value(host.status()).unwrap()["memoryNotes"],
            true
        );
        assert_eq!(
            dispatch(&host, "harness_memory", Value::Null).unwrap()["enabled"],
            true
        );
        let shown = flag(dispatch(&host, "harness_flags", Value::Null).unwrap());
        assert_eq!(shown, (json!(true), json!(true), json!("default")));
        let served = bash(&host);
        assert_eq!(
            (&served["enabled"], &served["block"]),
            (&json!(true), &Value::Null)
        );
        // Asked, and still without a note: nothing is made for it.
        assert!(!place.data.join("memory").exists());

        let off = json!({ "name": "memory.notes", "on": false });
        let shown = flag(dispatch(&host, "harness_flag_set", off).unwrap());
        assert_eq!(shown, (json!(true), json!(false), json!("default")));
        drop(host);
        for _ in 0..2 {
            let host = HarnessHost::open(place.data.clone());
            assert_eq!(
                serde_json::to_value(host.status()).unwrap()["memoryNotes"],
                false
            );
            let shown = flag(dispatch(&host, "harness_flags", Value::Null).unwrap());
            assert_eq!(shown, (json!(false), json!(false), json!("file")));
            assert_eq!(bash(&host), json!({ "enabled": false }));
        }
    }

    #[test]
    fn a_refusal_gives_its_code_and_never_the_text() {
        let place = place();
        let host = host(&place.data, true);
        let long = "zebra ".repeat(200);
        let token = format!("zebra {}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
        for (text, code) in [
            (long.as_str(), "memory_full"),
            (token.as_str(), "memory_secret"),
            ("zebra\nzebra", "memory_text"),
        ] {
            let said = add(&host, "client-key-1", &place.project, text).unwrap_err();
            assert!(said.starts_with(&format!("{code}: ")), "{said}");
            assert!(!said.contains("zebra"), "{said}");
        }
        // Each takes its text and the sixteen bytes a session reads around it.
        for (text, bytes) in [
            ("a", 1024),
            ("b", 1024),
            ("c", 1024),
            ("d", 1024),
            ("e", 1024),
            ("f", 928),
        ] {
            add(
                &host,
                &format!("client-key-{text}"),
                &place.project,
                &text.repeat(bytes),
            )
            .unwrap();
        }
        let said = add(&host, "client-key-1", &place.project, "one more").unwrap_err();
        assert!(
            said.starts_with("memory_full: 6144 of 6144 bytes"),
            "{said}"
        );
        // A field of another version of the contract is refused, never ignored.
        let wrong = json!({ "key": "client-key-9", "scope": "user", "text": "zebra", "zebra": 1 });
        let said = dispatch(&host, "harness_memory_add", wrong).unwrap_err();
        assert!(!said.contains("zebra"), "{said}");
        let relative = json!({ "folder": "project" });
        let said = dispatch(&host, "harness_memory", relative).unwrap_err();
        assert!(said.starts_with("memory_invalid: "), "{said}");
    }

    #[test]
    fn the_flag_off_gives_nothing_and_still_forgets() {
        let place = place();
        let on = host(&place.data, true);
        let note = add(&on, "client-key-1", &place.project, "tests need Docker").unwrap();
        drop(on);
        let off = host(&place.data, false);
        let status = serde_json::to_value(off.status()).unwrap();
        assert_eq!(status["memoryProtocol"], 1);
        assert_eq!(status["memoryNotes"], false);
        let said = add(&off, "client-key-2", &place.project, "x").unwrap_err();
        assert!(said.starts_with("memory_off: "), "{said}");
        let asked = json!({
            "op": "memory", "session": "s", "engine": "codex", "folder": place.project,
            "whole": true,
        });
        let served = dispatch(&off, "harness_mcp_gateway", asked).unwrap();
        assert_eq!(served, json!({ "enabled": false }));
        let forget = json!({ "ids": [note["id"]] });
        let done = dispatch(&off, "harness_memory_forget", forget).unwrap();
        assert_eq!(done["forgotten"], 1);
    }

    /// The gateway as orcharness-bash calls it: a project's folder or none, what its
    /// conversation holds, then what changed.
    #[test]
    fn another_harness_gets_what_its_conversation_lacks() {
        let place = place();
        let host = host(&place.data, true);
        let note = add(&host, "client-key-1", &place.project, "tests need Docker").unwrap();
        let ask = |session: &str, folder: Option<&Path>, held: Value| {
            let whole = held.as_array().is_some_and(Vec::is_empty);
            let mut asked = json!({
                "op": "memory", "session": session, "engine": "codex", "held": held,
                "whole": whole,
            });
            if let Some(folder) = folder {
                asked["folder"] = json!(folder);
            }
            dispatch(&host, "harness_mcp_gateway", asked)
        };
        let project = Some(place.project.as_path());
        let first = ask("bash-1", project, json!([])).unwrap();
        assert!(first["block"]
            .as_str()
            .unwrap()
            .contains("\"tests need Docker\""));
        assert_eq!(first["added"], json!([note["id"]]));
        let next = ask("bash-1", project, first["notes"].clone()).unwrap();
        assert_eq!(
            (&next["block"], &next["notes"]),
            (&Value::Null, &first["notes"])
        );
        // A session without a project gets the notes of the user alone.
        assert_eq!(
            ask("bash-2", None, json!([])).unwrap()["block"],
            Value::Null
        );
        let forget = json!({ "ids": [note["id"]] });
        let done = dispatch(&host, "harness_memory_forget", forget).unwrap();
        assert_eq!(
            done["sessions"],
            json!([{ "harness": "bash", "taskId": "bash-1" }])
        );
        let last = ask("bash-1", project, first["notes"].clone()).unwrap();
        assert_eq!(last["withdrawn"], json!([note["id"]]));
        assert_eq!(last["notes"], json!([]));
        assert!(ask("two words", project, json!([])).is_err());
    }

    #[test]
    fn another_harness_proposes_and_the_user_decides_here() {
        let place = place();
        let host = host(&place.data, true);
        let ask = |turn: u32, text: &str| {
            let asked = json!({
                "op": "memoryPropose", "session": "bash-1", "engine": "codex", "turn": turn,
                "folder": place.project, "text": text,
            });
            dispatch(&host, "harness_mcp_gateway", asked)
        };
        let first = ask(1, "tests need Docker").unwrap();
        assert_eq!(
            (&first["version"], &first["new"], &first["state"]),
            (&json!(1), &json!(true), &json!("proposed"))
        );
        // The answer was lost: asked again, it is the same proposal.
        let again = ask(1, "tests need Docker").unwrap();
        assert_eq!((&again["id"], &again["new"]), (&first["id"], &json!(false)));
        for text in ["b", "c"] {
            ask(1, text).unwrap();
        }
        let said = ask(1, "zebra").unwrap_err();
        assert!(said.starts_with("memory_refused: ") && !said.contains("zebra"));
        ask(2, "d").unwrap();
        let token = format!("zebra {}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
        let said = ask(2, &token).unwrap_err();
        assert!(said.starts_with("memory_secret: ") && !said.contains("zebra"));

        let listed = dispatch(&host, "harness_memory", json!({ "folder": place.project })).unwrap();
        let note = &listed["scopes"][1]["notes"][0];
        assert_eq!(note["state"], "proposed");
        assert_eq!(
            note["origin"],
            json!({
                "agent": true, "session": { "harness": "bash", "taskId": "bash-1" },
                "engine": "codex", "turn": 1, "sources": [], "sourcesKnown": false,
            })
        );
        let approve = json!({ "id": note["id"], "version": 1, "decision": "approve" });
        let kept = dispatch(&host, "harness_memory_decide", approve).unwrap();
        assert_eq!(kept["note"]["state"], "active");
        // Kept now: said again, nothing more waits.
        let again = ask(3, "tests need Docker").unwrap();
        assert_eq!(
            (&again["state"], &again["new"]),
            (&json!("kept"), &json!(false))
        );
    }

    #[test]
    fn a_moved_project_is_listed_and_its_notes_wait_at_the_new_place() {
        let place = place();
        let host = host(&place.data, true);
        let note = add(&host, "client-key-1", &place.project, "tests need Docker").unwrap();
        let moved = place.project.with_file_name("moved");
        std::fs::rename(&place.project, &moved).unwrap();
        let listed = dispatch(&host, "harness_memory", json!({})).unwrap();
        assert_eq!(listed["scopes"][1]["present"], false);
        let resume = json!({ "project": listed["scopes"][1]["project"], "folder": moved });
        let there = dispatch(&host, "harness_memory_resume", resume).unwrap();
        assert_eq!(there["project"], moved.display().to_string());
        assert_eq!(there["notes"][0]["state"], "suspended");
        assert_eq!(there["notes"][0]["why"], "moved");
        let confirm = json!({
            "id": note["id"], "version": there["notes"][0]["version"], "decision": "confirm",
        });
        let confirmed = dispatch(&host, "harness_memory_decide", confirm).unwrap();
        assert_eq!(confirmed["note"]["state"], "active");
        let listed = dispatch(&host, "harness_memory", json!({})).unwrap();
        assert_eq!(
            listed["scopes"].as_array().unwrap().len(),
            2,
            "the old place is empty"
        );
    }
}

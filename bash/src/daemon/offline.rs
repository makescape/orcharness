//! A session with no way out but its model (`offline` of `harness_start`), for reading what a
//! stranger wrote. Plan alone already keeps commands off the network; here the engine also loses
//! its own web search and sub-agents, and the session has no `delegate`, no MCP server and none
//! of the project's skills. Its rules are read as in any session.

use super::{Answer, ENGINE};
use orcharness_rpc::session::OfflineFields;
use serde_json::{Value, json};

/// The engines whose own web search and sub-agents this harness turns off itself.
pub(super) const ENGINES: [&str; 2] = [ENGINE, "codex"];

/// What no offline session has, on the Kernel either. This harness ignores some of them in an
/// ordinary start: here, the client would be told that it got what it asked for.
const UNSUPPORTED: [&str; 5] = [
    "system",
    "systemDigest",
    "goal",
    "nativeImport",
    "worktreeReader",
];

/// Whether `harness_start` asks for an offline session, and may.
pub(super) fn asked(params: &Value, mode: &str, engine: Option<&str>) -> Answer {
    let fields = serde_json::from_value::<OfflineFields>(json!({"offline": params["offline"]}))
        .map_err(|_| "offline must be a boolean")?;
    if fields.offline != Some(true) {
        return Ok(json!(false));
    }
    if params["placement"]
        .as_str()
        .is_some_and(|place| place != "folder")
        || UNSUPPORTED.iter().any(|field| !params[field].is_null())
    {
        return Err(
            "An offline session needs Plan mode in the folder it reads, with no system, goal or \
             imported conversation"
                .into(),
        );
    }
    holds(mode, engine.unwrap_or(ENGINE))?;
    Ok(json!(true))
}

/// Each message comes with a mode and may name an engine: both keep the promise, or it is refused.
pub(super) fn holds(mode: &str, engine: &str) -> Result<(), String> {
    if mode != "plan" {
        return Err(
            "An offline session stays in Plan mode: start another one to change something".into(),
        );
    }
    if !ENGINES.contains(&engine) {
        return Err("An offline session runs on Codex or Claude Code only".into());
    }
    Ok(())
}

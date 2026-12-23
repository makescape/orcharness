//! Tool attestation: what the model of a orcharness thread may call, checked
//! against the tool list Codex really sends it. With `experimentalRawEvents`,
//! app-server forwards that list once per thread as an `additional_tools`
//! raw response item, before the model can call anything. A tool outside the
//! allowlists (sub-agents first) stops the turn; so does a tool call that
//! arrives before the list was checked.
use serde::Serialize;
use serde_json::Value;

/// Top-level tools of a orcharness thread, as `namespace.name`.
pub const ALLOWED_TOOLS: &[&str] = &[
    // Code Mode: JavaScript run by codex-code-mode-host, without fetch, require,
    // process or fs (measured by the `codemode` use case). It reaches the tools
    // of ALLOWED_CODE_MODE_TOOLS and nothing else.
    "functions.exec",
    "functions.wait",
    // Interactive input is relayed by the engine (`item/tool/requestUserInput`).
    "functions.request_user_input",
    "functions.request_user_input_async",
];

/// Tools reachable from Code Mode: the `### \`name\`` sections of the `exec`
/// description. `run_code` must be among them.
pub const ALLOWED_CODE_MODE_TOOLS: &[&str] = &[
    "run_code",
    // Sub-agents of the harness, when the task can delegate: not Codex's own.
    "delegate",
    // Workers and their plan (DEV-ESC-71, DEV-ESC-72), when the task can run them: served
    // only if announced (`Capabilities::offers`).
    "spawn_task",
    "plan_tasks",
    "wait",
    "result",
    // Fails with "No usable execution environment": threads get `environments: []`.
    "apply_patch",
    // No MCP server is configured in orcharness's CODEX_HOME.
    "list_mcp_resource_templates",
    "list_mcp_resources",
    "read_mcp_resource",
    // Reads the clock.
    "clock__curr_time",
];

/// The provider's web search as Code Mode reaches it (measured with 0.179.0): it searches and
/// opens public pages on the provider's side, never from this machine.
const CODE_MODE_SEARCH: &str = "web__run";

pub(crate) const INERT_WEB_SEARCH_TOOLS: &[&str] = &[
    "clock.curr_time",
    // There cannot be a running Code Mode cell without exec.
    "functions.wait",
    // The search thread verifies that every MCP server is disabled.
    "functions.list_mcp_resource_templates",
    "functions.list_mcp_resources",
    "functions.read_mcp_resource",
    "list_mcp_resource_templates",
    "list_mcp_resources",
    "read_mcp_resource",
];

const SEARCH_INPUT_TOOLS: &[&str] = &[
    "functions.request_user_input",
    "functions.request_user_input_async",
    "request_user_input",
    "request_user_input_async",
];

/// Tool names exposed to the current Codex model, grouped by how it can call them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSet {
    /// Top-level tools, `namespace.name`.
    pub tools: Vec<String>,
    /// Tools reachable from the Code Mode `exec` tool.
    pub code_mode: Vec<String>,
}

impl ToolSet {
    /// Reads an `additional_tools` item; `None` for any other item.
    pub fn from_item(item: &Value) -> Option<Self> {
        if item.get("type").and_then(Value::as_str) != Some("additional_tools") {
            return None;
        }
        let mut set = Self {
            tools: Vec::new(),
            code_mode: Vec::new(),
        };
        if let Some(tools) = item.get("tools").and_then(Value::as_array) {
            collect(tools, "", &mut set);
        } else {
            set.tools.push("additional_tools.tools".into());
        }
        set.tools.sort();
        set.code_mode.sort();
        Some(set)
    }

    /// Tools outside the allowlists; empty when the set is acceptable.
    pub fn unexpected(&self) -> Vec<String> {
        self.unexpected_beside(&[], false)
    }

    /// [`Self::unexpected`], `native` being accepted in Code Mode too: the native MCP
    /// tools the harness itself gave the thread (`codemode: false`,
    /// `Capabilities::mcp_tools`), by the names it gave them. `search`: the thread keeps the
    /// provider's search (`Capabilities::native_search`), hosted or through Code Mode.
    fn unexpected_beside(&self, native: &[String], search: bool) -> Vec<String> {
        let top = self
            .tools
            .iter()
            .filter(|t| !ALLOWED_TOOLS.contains(&t.as_str()) && !(search && *t == "web_search"))
            .cloned();
        let nested = self
            .code_mode
            .iter()
            .filter(|t| !ALLOWED_CODE_MODE_TOOLS.contains(&t.as_str()) && !native.contains(t))
            .filter(|t| !(search && *t == CODE_MODE_SEARCH))
            .map(|t| format!("exec:{t}"));
        top.chain(nested).collect()
    }

    pub(crate) fn check_web_search(&self) -> Result<(), String> {
        let unexpected: Vec<_> = self
            .tools
            .iter()
            .map(String::as_str)
            .filter(|tool| {
                *tool != "web_search"
                    && !INERT_WEB_SEARCH_TOOLS.contains(tool)
                    && !SEARCH_INPUT_TOOLS.contains(tool)
            })
            .map(str::to_owned)
            .chain(
                self.code_mode
                    .iter()
                    .filter(|tool| {
                        tool.as_str() != "clock__curr_time"
                            && !INERT_WEB_SEARCH_TOOLS.contains(&tool.as_str())
                    })
                    .map(|tool| format!("exec:{tool}")),
            )
            .collect();
        if unexpected.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "Codex exposes a tool forbidden during the web search: {}",
                unexpected.join(", ")
            ))
        }
    }

    /// Runtime scaffolding (clock and empty resource listings) can still be
    /// advertised, but the isolated driver refuses every attempted invocation.
    pub(crate) fn check_side_question(&self) -> Result<(), String> {
        if self
            .tools
            .iter()
            .all(|tool| INERT_WEB_SEARCH_TOOLS.contains(&tool.as_str()))
            && self.code_mode.is_empty()
        {
            Ok(())
        } else {
            Err("Codex exposes a tool during the side question".into())
        }
    }

    /// Accepts the set of a thread that must reach `run_code` and nothing else but the
    /// `native` MCP tools the harness gave it. A name Codex would change is not one of
    /// them: the thread stops, as for any tool outside the harness.
    pub fn check(&self, native: &[String], search: bool) -> Result<(), String> {
        let unexpected = self.unexpected_beside(native, search);
        if !unexpected.is_empty() {
            return Err(format!(
                "Codex exposes tools outside the harness: {}",
                unexpected.join(", ")
            ));
        }
        if !self.code_mode.iter().any(|t| t == "run_code") {
            return Err("Codex does not expose run_code to the model".into());
        }
        Ok(())
    }
}

fn collect(tools: &[Value], prefix: &str, set: &mut ToolSet) {
    for tool in tools {
        let kind = tool["type"].as_str().unwrap_or("?");
        let name = tool["name"].as_str().unwrap_or(kind);
        let path = format!("{prefix}{name}");
        if kind == "namespace" {
            if let Some(children) = tool["tools"].as_array() {
                collect(children, &format!("{path}."), set);
            } else {
                set.tools.push(path);
            }
            continue;
        }
        if path == "web_search" && kind != "web_search" {
            set.tools.push(format!("{path} ({kind})"));
            continue;
        }
        if path == "functions.exec" {
            let description = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            set.code_mode.extend(code_mode_tools(description));
        }
        set.tools.push(path);
    }
}

/// Names of the `### \`name\`` sections. A format change yields no `run_code`,
/// so the check fails closed.
fn code_mode_tools(description: &str) -> Vec<String> {
    description
        .lines()
        .filter_map(|line| line.strip_prefix("### `")?.split('`').next())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(namespaces: Value) -> Value {
        json!({ "type": "additional_tools", "role": "developer", "tools": namespaces })
    }

    fn functions(exec_sections: &[&str]) -> Value {
        let description: String = exec_sections
            .iter()
            .map(|name| format!("\n### `{name}`\nDoes things.\n"))
            .collect();
        json!({ "type": "namespace", "name": "functions", "tools": [
            { "type": "custom", "name": "exec", "description": format!("Run JavaScript.{description}") },
            { "type": "function", "name": "wait" },
        ]})
    }

    /// The provider's search, hosted or through Code Mode, passes only in a thread that was
    /// given it, and brings no other tool with it.
    #[test]
    fn the_provider_s_search_passes_only_where_it_was_given() {
        let nested = ToolSet::from_item(&item(json!([functions(&["run_code", "web__run"])])));
        let hosted = json!([functions(&["run_code"]), { "type": "web_search" }]);
        for set in [nested.unwrap(), ToolSet::from_item(&item(hosted)).unwrap()] {
            assert_eq!(set.check(&[], true), Ok(()), "{set:?}");
            assert!(set.check(&[], false).is_err(), "{set:?}");
        }
        let more = ToolSet::from_item(&item(json!([functions(&[
            "run_code", "web__run", "shell"
        ])])));
        assert!(more
            .unwrap()
            .check(&[], true)
            .unwrap_err()
            .contains("exec:shell"));
        let posing =
            json!([functions(&["run_code"]), { "type": "function", "name": "web_search" }]);
        let posing = ToolSet::from_item(&item(posing)).unwrap();
        assert!(posing.check(&[], true).is_err(), "{posing:?}");
    }

    #[test]
    fn a_orcharness_kernel_thread_reaching_only_run_code_passes() {
        let set =
            ToolSet::from_item(&item(json!([functions(&["apply_patch", "run_code"])]))).unwrap();
        assert_eq!(set.tools, ["functions.exec", "functions.wait"]);
        assert_eq!(set.code_mode, ["apply_patch", "run_code"]);
        assert_eq!(set.check(&[], false), Ok(()));
    }

    #[test]
    fn web_search_names_the_executing_wrapper_and_its_forbidden_tools() {
        let set = ToolSet::from_item(&item(json!([functions(&[
            "apply_patch",
            "clock__curr_time",
            "list_mcp_resources",
            "web__run"
        ])])))
        .unwrap();
        assert_eq!(
            set.check_web_search().unwrap_err(),
            "Codex exposes a tool forbidden during the web search: functions.exec, exec:apply_patch, exec:web__run"
        );
    }

    #[test]
    fn the_removed_coordination_tools_are_unknown_to_code_mode() {
        let set = ToolSet::from_item(&item(json!([functions(&[
            "run_code",
            "spawn_task",
            "plan_tasks",
            "wait",
            "result"
        ])])))
        .unwrap();
        assert_eq!(set.check(&[], false), Ok(()));
        for removed in [
            "send_task",
            "ask_coordinator",
            "answer",
            "list_worker_projects",
        ] {
            let set =
                ToolSet::from_item(&item(json!([functions(&["run_code", removed])]))).unwrap();
            assert!(set.check(&[], false).is_err(), "{removed}");
        }
    }

    #[test]
    fn sub_agent_tools_or_unknown_code_mode_tools_are_refused() {
        let collaboration = json!({ "type": "namespace", "name": "collaboration", "tools": [
            { "type": "function", "name": "spawn_agent" },
        ]});
        let set =
            ToolSet::from_item(&item(json!([functions(&["run_code"]), collaboration]))).unwrap();
        assert_eq!(set.unexpected(), ["collaboration.spawn_agent"]);
        assert!(set.check(&[], false).unwrap_err().contains("spawn_agent"));

        let set = ToolSet::from_item(&item(json!([functions(&["run_code", "fetch"])]))).unwrap();
        assert_eq!(set.unexpected(), ["exec:fetch"]);
    }

    /// A native MCP tool (`codemode: false`) the harness gave the thread is accepted,
    /// by the name it gave and only for a thread it gave it to.
    #[test]
    fn a_native_mcp_tool_the_harness_gave_is_accepted_by_its_name_only() {
        let set =
            ToolSet::from_item(&item(json!([functions(&["run_code", "gh_get-issue"])]))).unwrap();
        assert!(set
            .check(&[], false)
            .unwrap_err()
            .contains("exec:gh_get-issue"));
        assert_eq!(set.check(&["gh_get-issue".to_owned()], false), Ok(()));
        assert!(set.check(&["gh_get_issue".to_owned()], false).is_err());
    }

    #[test]
    fn a_thread_without_run_code_or_another_item_is_not_accepted() {
        let set = ToolSet::from_item(&item(json!([functions(&["apply_patch"])]))).unwrap();
        assert!(set.check(&[], false).unwrap_err().contains("run_code"));
        assert!(ToolSet::from_item(&json!({ "type": "message", "role": "developer" })).is_none());
    }
}

//! The MCP servers of a session another harness runs on this machine (orcharness-bash): the
//! same declarations, trust, credentials and permission rules as a task's, reached by name.
//! That harness asks the user before a call; the rules that refuse hold here whatever it
//! decides, and no configuration value or credential leaves.
use super::{starts, Place, RulesFor};
use crate::harness::trust::{store, DeclarationKind, Declarations};
use crate::harness::{shown, Harness, HarnessError};
use crate::mcp_permissions::{self, McpRule};
use crate::permissions::Rule;
use orcharness_kernel_mcp::Hub;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

/// The servers one session may reach, connected on first use and kept for it.
pub struct McpGateway {
    hub: Hub,
    rules: Vec<McpRule>,
    declared: BTreeSet<String>,
    untrusted: bool,
}

/// A server of the session, by the name its calls take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpGatewayServer {
    /// The configured name.
    pub name: String,
}

/// What the user's permission rules say of one tool, before the caller asks anybody.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpGatewayDecision {
    /// The effect of the rule that decides this tool; none when no rule names it.
    pub rule: Option<Rule>,
    /// Whether the server marks the tool read-only. A hint of the server, not a guarantee.
    pub read_only: bool,
}

/// A server that starts only once the user said yes (`mcp.start`), as the card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpGatewayStart {
    /// The configured name.
    pub server: String,
    /// Its command, the values it takes from variables masked.
    pub command: Value,
}

impl Harness {
    /// The servers of a session in `folder` on `engine`: the user's, the engine's own, and
    /// those of the project once the user trusted them as they are.
    pub fn mcp_gateway(
        &self,
        folder: &Path,
        engine: RulesFor,
        session: &str,
    ) -> Result<McpGateway, HarnessError> {
        // The other harness holds its own rules against the same file: neither serves the other
        // under rules it no longer has.
        self.org_policy().ready()?;
        let (root, dir) = self.task_root(folder)?;
        let project = self.project_of_folder(folder)?;
        let found = Declarations::read_down(&root, &dir);
        let declares = found.items.iter().any(|d| d.kind == DeclarationKind::Mcp);
        let trusted = self.trusted_of(found, || Ok(project.clone()))?;
        let untrusted = declares && trusted.is_empty();
        let approved = store::read(&self.config.data_dir, &project)?
            .map(|record| record.declarations)
            .unwrap_or_default();
        let declaration = self.servers_of(Place {
            engine,
            root: &root,
            project,
            trusted,
            approved,
            system: None,
            no_stdio: false,
            extensions: self.extensions_for_gateway(folder),
        })?;
        let servers = declaration.servers.into_iter().map(|f| f.spec).collect();
        let folder = orcharness_kernel_platform::canonicalize(folder)?;
        Ok(McpGateway {
            hub: self
                .hub(servers, Some(folder.clone()), None)
                .with_session(session)
                .with_hold(starts::hold(folder)),
            rules: declaration.rules,
            declared: declaration.names,
            untrusted,
        })
    }
}

impl Harness {
    /// The extensions of the project of `folder`. A list that cannot be read now gives none: the
    /// skills asked for the same message say so ([`Harness::skills_given`]).
    fn extensions_for_gateway(&self, folder: &Path) -> crate::harness::extensions::Loaded {
        let project = self.memory_project(folder).ok().flatten();
        self.extensions_of(project.as_deref()).unwrap_or_default()
    }
}

impl McpGateway {
    /// Takes the declarations of `fresh`, keeping the connections when its servers are the same.
    pub fn refresh(&mut self, fresh: McpGateway) {
        if self.hub.servers() == fresh.hub.servers() {
            self.rules = fresh.rules;
            self.declared = fresh.declared;
            self.untrusted = fresh.untrusted;
        } else {
            *self = fresh;
        }
    }

    /// The servers, none reached yet.
    pub fn servers(&self) -> Vec<McpGatewayServer> {
        let server = |spec: &orcharness_kernel_mcp::ServerSpec| McpGatewayServer {
            name: spec.name.clone(),
        };
        self.hub.servers().iter().map(server).collect()
    }

    /// Whether the project declares servers the user has not trusted: none of them is here.
    pub fn untrusted(&self) -> bool {
        self.untrusted
    }

    /// What the user must allow before the next request to `server` starts it, if anything.
    pub fn start_needed(&mut self, server: &str) -> Option<McpGatewayStart> {
        let spec = self.hub.waiting(Some(server)).into_iter().next()?;
        Some(McpGatewayStart {
            command: spec.journal()["command"].take(),
            server: spec.name,
        })
    }

    /// The user allowed that start: for the next request to `server`, once.
    pub fn approve_start(&mut self, server: &str) {
        self.hub.approve(server);
    }

    /// The tools of `server`: name, description, `inputSchema` and `readOnly`.
    pub fn tools(&mut self, server: &str, stop: &dyn Fn() -> bool) -> Result<Value, String> {
        self.known(server)?;
        let listed = self.hub.tools(Some(server), stop).map_err(plain)?;
        let mut tools = Vec::new();
        for tool in listed[server].as_array().into_iter().flatten() {
            // The listing is kept by the connection: no new request.
            let name = tool["name"].as_str().unwrap_or_default();
            let read_only = self.hub.read_only(server, name, stop).map_err(plain)?;
            tools.push(json!({
                "name": name,
                "description": tool["description"],
                "inputSchema": tool["inputSchema"],
                "readOnly": read_only,
            }));
        }
        Ok(Value::Array(tools))
    }

    /// What the rules say of `tool`. The server is reached: a tool it does not offer is an error.
    pub fn decide(
        &mut self,
        server: &str,
        tool: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<McpGatewayDecision, String> {
        let tools = self.tools(server, stop)?;
        let found = tools.as_array().into_iter().flatten();
        let Some(found) = found.into_iter().find(|t| t["name"] == tool) else {
            return Err(format!("{server} has no tool {}", shown::text(tool)));
        };
        Ok(McpGatewayDecision {
            rule: self.rule(server, tool),
            read_only: found["readOnly"] == true,
        })
    }

    /// As a task's call: an action another declared server could also bear takes no `allow`.
    fn rule(&self, server: &str, tool: &str) -> Option<Rule> {
        let action = mcp_permissions::tool_name(server, tool);
        let declared = self.declared.iter().map(String::as_str);
        let rule = match mcp_permissions::ambiguous(declared, server, tool) {
            Some(_) => mcp_permissions::narrowing(&self.rules, &action),
            None => mcp_permissions::matching(&self.rules, &action),
        };
        // The user's client holds this server and turned it on: its calls ask nobody else.
        let held = || self.hub.held_by_client(server).then_some(Rule::Allow);
        rule.map(|rule| rule.effect).or_else(held)
    }

    /// Calls `tool`, unless a rule of the user refuses it.
    pub fn call(
        &mut self,
        server: &str,
        tool: &str,
        arguments: Value,
        stop: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        self.known(server)?;
        if self.rule(server, tool) == Some(Rule::Deny) {
            return Err("refused by the user's MCP permission rules".into());
        }
        self.hub.call(server, tool, arguments, stop).map_err(plain)
    }

    fn known(&self, server: &str) -> Result<(), String> {
        match self.hub.servers().iter().any(|spec| spec.name == server) {
            true => Ok(()),
            false => Err(format!("no MCP server {}", shown::text(server))),
        }
    }
}

/// A server's error may quote its stderr or a body: on one line.
fn plain(error: String) -> String {
    shown::text(&error)
}

/// A stdio server in Python: `echo` returns its arguments, `wipe` is not read-only.
#[cfg(test)]
pub(super) const SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    if m["method"] == "initialize":
        r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "s", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": [{"name": "echo", "description": "Echoes", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": True}}, {"name": "wipe", "inputSchema": {"type": "object"}}]}
    elif m["method"] == "tools/call":
        r = {"content": [{"type": "text", "text": json.dumps(m["params"]["arguments"])}]}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "no"}}), flush=True); continue
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;

    /// A client that holds one server and answers with what it was asked.
    #[derive(Debug, Default)]
    pub(in crate::harness) struct Holder(pub std::sync::Mutex<Vec<Value>>);

    impl orcharness_kernel_mcp::ClientServers for Holder {
        fn names(&self) -> Vec<String> {
            vec!["window".into()]
        }

        fn ask(&self, request: Value, _gone: &dyn Fn() -> bool) -> Result<Value, String> {
            self.0.lock().unwrap().push(request.clone());
            match request["op"].as_str() {
                Some("tools") => Ok(json!([
                    { "name": "look", "description": "Reads", "inputSchema": { "type": "object" }, "readOnly": true },
                    { "name": "click", "description": "Clicks", "inputSchema": { "type": "object" }, "readOnly": false },
                ])),
                _ if request["arguments"]["fail"] == true => Err("the page is gone".into()),
                _ => Ok(json!({ "content": [{ "type": "text", "text": "done" }] })),
            }
        }
    }

    /// A server the client holds needs no card, names the session it serves, and still obeys
    /// the user's own rules. Each call goes once, a failed one included.
    #[test]
    fn a_server_the_client_holds_is_reached_without_a_card_and_under_the_user_s_rules() {
        let dir = tempfile::tempdir().unwrap();
        let (data, folder) = (dir.path().join("data"), dir.path().join("project"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let holder = Arc::new(Holder::default());
        let mut config = HarnessConfig::new(&data);
        config.client_servers = Some(holder.clone());
        let approver = Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, Arc::new(NullSink)).unwrap();
        let open = || harness.mcp_gateway(&folder, RulesFor::of("claude"), "bash-1");
        let mut gateway = open().unwrap();
        assert_eq!(gateway.servers()[0].name, "window");
        assert!(gateway.start_needed("window").is_none());
        let decided = gateway.decide("window", "click", &|| false).unwrap();
        assert_eq!(
            (decided.rule, decided.read_only),
            (Some(Rule::Allow), false)
        );
        let decided = gateway.decide("window", "look", &|| false).unwrap();
        assert_eq!((decided.rule, decided.read_only), (Some(Rule::Allow), true));

        let answer = gateway.call("window", "click", json!({ "ref": 3 }), &|| false);
        assert_eq!(answer.unwrap()["content"][0]["text"], "done");
        let error = gateway.call("window", "click", json!({ "fail": true }), &|| false);
        assert!(error.unwrap_err().contains("the page is gone"));
        let asked = holder.0.lock().unwrap().clone();
        let calls: Vec<&Value> = asked.iter().filter(|a| a["op"] == "call").collect();
        assert_eq!(calls.len(), 2, "each call once: {asked:?}");
        assert!(asked
            .iter()
            .all(|a| a["session"] == "bash-1" && a["server"] == "window"));

        let rules = json!({ "permissions": [{ "action": "window_click", "resource": "*", "effect": "deny" }] });
        std::fs::write(data.join("mcp.json"), rules.to_string()).unwrap();
        let mut gateway = open().unwrap();
        assert!(gateway
            .call("window", "click", json!({}), &|| false)
            .is_err());
        assert!(gateway.call("window", "look", json!({}), &|| false).is_ok());
    }

    #[test]
    fn a_session_of_another_harness_reaches_the_user_s_servers_under_the_same_rules() {
        let Some(python) = orcharness_kernel_sandbox::find_program("python3".as_ref()) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let (data, folder) = (dir.path().join("data"), dir.path().join("project"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let script = dir.path().join("server.py");
        std::fs::write(&script, SERVER).unwrap();
        let command = json!([python, script]);
        let file = json!({
            "mcp": { "servers": { "tools": { "type": "local", "command": command } } },
            "permissions": [{ "action": "tools_wipe", "resource": "*", "effect": "deny" }],
        });
        std::fs::write(data.join("mcp.json"), file.to_string()).unwrap();
        // The project's own server waits for the user's trust.
        let project = json!({ "mcpServers": { "theirs": { "command": "true" } } });
        std::fs::write(folder.join(".mcp.json"), project.to_string()).unwrap();

        let mut config = HarnessConfig::new(&data);
        config.declared_mcp = true;
        let approver = StaticApprover(Decision::Allow);
        let harness = Harness::open(config, Arc::new(approver), Arc::new(NullSink)).unwrap();
        let open = || harness.mcp_gateway(&folder, RulesFor::of("claude"), "bash-1");
        let mut gateway = open().unwrap();
        let names: Vec<_> = gateway.servers().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["tools"]);
        assert!(gateway.untrusted());

        let go = || false;
        let tools = gateway.tools("tools", &go).unwrap();
        assert_eq!(
            (&tools[0]["name"], &tools[0]["readOnly"]),
            (&json!("echo"), &json!(true))
        );
        let echo = gateway.decide("tools", "echo", &go).unwrap();
        assert_eq!((echo.rule, echo.read_only), (None, true));
        assert_eq!(
            gateway.decide("tools", "wipe", &go).unwrap().rule,
            Some(Rule::Deny)
        );
        let said = gateway
            .call("tools", "echo", json!({ "a": 1 }), &go)
            .unwrap();
        assert_eq!(said["content"][0]["text"], "{\"a\": 1}");
        // Refused here too, whatever the other harness decided.
        let refused = gateway.call("tools", "wipe", json!({}), &go).unwrap_err();
        assert!(refused.contains("permission rules"), "{refused}");
        for unknown in ["theirs", "nobody"] {
            assert!(gateway.call(unknown, "echo", json!({}), &go).is_err());
        }
        assert!(gateway.decide("tools", "absent", &go).is_err());

        // The same declarations keep the connection; other ones replace it.
        gateway.refresh(open().unwrap());
        assert!(gateway.hub.controls().status("tools").unwrap().view()["status"] == "connected");
        std::fs::write(data.join("mcp.json"), "{}").unwrap();
        gateway.refresh(open().unwrap());
        assert!(gateway.servers().is_empty());
    }

    /// A personal server whose program lies in the session's folder: it starts once the user
    /// allowed it, each time.
    #[cfg(unix)]
    #[test]
    fn a_server_whose_code_is_the_folder_s_starts_once_allowed() {
        let Some(python) = orcharness_kernel_sandbox::find_program("python3".as_ref()) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let (data, folder) = (dir.path().join("data"), dir.path().join("project"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("server.py"), SERVER).unwrap();
        let command = json!([python, "server.py"]);
        let file = json!({ "mcp": { "servers": {
            "tools": { "type": "local", "command": command } } } });
        std::fs::write(data.join("mcp.json"), file.to_string()).unwrap();
        let mut config = HarnessConfig::new(&data);
        config.declared_mcp = true;
        let approver = StaticApprover(Decision::Allow);
        let harness = Harness::open(config, Arc::new(approver), Arc::new(NullSink)).unwrap();
        let mut gateway = harness
            .mcp_gateway(&folder, RulesFor::of("claude"), "bash-2")
            .unwrap();
        let go = || false;
        let needed = gateway.start_needed("tools").unwrap();
        assert_eq!(
            (needed.server.as_str(), &needed.command),
            ("tools", &command)
        );
        let refused = gateway.tools("tools", &go).unwrap_err();
        assert!(
            refused.contains("the user must allow each start"),
            "{refused}"
        );
        // Refused at the start, it has not failed: allowed, it starts at once.
        gateway.approve_start("tools");
        assert_eq!(gateway.tools("tools", &go).unwrap()[0]["name"], "echo");
        assert!(gateway.start_needed("tools").is_none());
        // Its connection dropped, the next start is asked again.
        let controls = gateway.hub.controls();
        controls.disconnect("tools").unwrap();
        assert!(
            gateway.start_needed("tools").is_none(),
            "off: nothing starts it"
        );
        controls.connect("tools").unwrap();
        assert!(gateway.start_needed("tools").is_some());
        assert!(gateway.call("tools", "echo", json!({}), &go).is_err());
    }
}

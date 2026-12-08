//! OpenCode's permissions for MCP tools (owner decision, 08/12/2026, issue #137): a list
//! of rules `{action, resource, effect}` (`packages/schema/src/permission.ts`), read from
//! the `permissions` array of OpenCode's files and of termorcharness's own `mcp.json`, a
//! trusted project's included. For an MCP tool the action is its name in OpenCode's
//! registry, `<server>_<tool>` sanitized ([`tool_name`]), and the resource is `"*"`
//! (`packages/core/src/tool/mcp.ts`). The last rule that matches decides
//! (`packages/core/src/permission/policy.ts`); what the harness's mode makes of a call no
//! rule matches is [`crate::permissions::PermissionMode::apply_mcp`].
use crate::permissions::Rule;
use serde::Serialize;
use serde_json::Value;

/// One rule, as a file wrote it, and the file (`source`) it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpRule {
    pub action: String,
    pub resource: String,
    pub effect: Rule,
    pub source: String,
}

/// OpenCode's `normalizedName`: every character but ASCII letters, digits, `_` and `-`
/// becomes `_` (`tool/runtime.ts`), one per UTF-16 code unit as its JavaScript regex
/// without the `u` flag replaces them: `read😀` is `read__`, as in OpenCode.
fn normalized(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            true => out.push(c),
            false => out.extend(std::iter::repeat_n('_', c.len_utf16())),
        }
    }
    out
}

/// The name OpenCode gives the tool `tool` of the server `server` (`tool/mcp.ts`,
/// `effectiveName`): its native tool's name and its permission action.
pub fn tool_name(server: &str, tool: &str) -> String {
    format!(
        "{}_{}",
        normalized(server).replace('.', "_"),
        normalized(tool)
    )
}

/// The tools each server of a task listed, by server, as last listed.
pub type Known = std::collections::BTreeMap<String, Vec<String>>;

/// Keeps what `listing` (`{server: [{name…}]}`, a server out of reach as an object)
/// says of each server's tools.
pub fn learn(known: &mut Known, listing: &Value) {
    for (server, tools) in listing.as_object().into_iter().flatten() {
        if let Some(tools) = tools.as_array() {
            let names = tools.iter().filter_map(|t| t["name"].as_str());
            known.insert(server.clone(), names.map(str::to_owned).collect());
        }
    }
}

/// Another known tool whose OpenCode name is the one of `tool` of `server`: `(a, b_c)`
/// and `(a_b, c)`, or `a.b` and `a_b` of one server. A rule names a tool by that name,
/// and a native tool is that name: two tools of one name could not be told apart, so
/// neither is offered ([`collision_note`]).
pub fn collision(known: &Known, server: &str, tool: &str) -> Option<(String, String)> {
    let name = tool_name(server, tool);
    known.iter().find_map(|(other, tools)| {
        tools
            .iter()
            .find(|t| (other.as_str(), t.as_str()) != (server, tool) && tool_name(other, t) == name)
            .map(|t| (other.clone(), t.clone()))
    })
}

/// What the model, the catalog and the journal read of a tool [`collision`] keeps out.
pub fn collision_note(server: &str, tool: &str, other: &(String, String)) -> String {
    format!(
        "outil MCP {server}/{tool} non proposé : son nom « {} » est aussi celui de l'outil {}/{} ; \
         ni les règles de permission ni un outil natif ne pourraient les distinguer",
        tool_name(server, tool),
        other.0,
        other.1
    )
}

/// Lists, for a call of `tool` of `server` on `hub`, each server that could hold a tool
/// of the same OpenCode name and that the task has not listed yet (`server` itself also
/// when it did not list `tool`), into `known`. A server out of reach is left out. Stopped
/// (`stop`), the interrupted error.
pub fn learn_for(
    known: &mut Known,
    hub: &mut termorcharness_mcp::Hub,
    server: &str,
    tool: &str,
    stop: termorcharness_mcp::Stop,
) -> Result<(), String> {
    let name = tool_name(server, tool);
    let wanted: Vec<String> = hub
        .servers()
        .iter()
        .map(|spec| spec.name.clone())
        .filter(|other| match other == server {
            true => !known
                .get(other)
                .is_some_and(|t| t.iter().any(|t| t == tool)),
            false => name.starts_with(&format!("{other}_")) && !known.contains_key(other),
        })
        .collect();
    for other in wanted {
        match hub.tools(Some(&other), stop) {
            Ok(listing) => learn(known, &listing),
            Err(error) if stop() => return Err(error),
            Err(_) => {}
        }
    }
    Ok(())
}

/// The rules of a file's `permissions` value, `source` naming the file; each entry that
/// is not a rule is left out with its reason, as OpenCode leaves it out with a
/// diagnostic. Absent or `null`, there is none.
pub fn parse(value: Option<&Value>, source: &str) -> (Vec<McpRule>, Vec<String>) {
    let entries = match value {
        None | Some(Value::Null) => return (Vec::new(), Vec::new()),
        Some(Value::Array(entries)) => entries,
        Some(_) => {
            return (
                Vec::new(),
                vec![format!("{source} : permissions n'est pas une liste")],
            )
        }
    };
    let mut rules = Vec::new();
    let mut skipped = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let field = |key: &str| entry.get(key).and_then(Value::as_str);
        let effect = match field("effect") {
            Some("allow") => Some(Rule::Allow),
            Some("ask") => Some(Rule::Ask),
            Some("deny") => Some(Rule::Deny),
            _ => None,
        };
        match (field("action"), field("resource"), effect) {
            (Some(action), Some(resource), Some(effect)) => rules.push(McpRule {
                action: action.to_owned(),
                resource: resource.to_owned(),
                effect,
                source: source.to_owned(),
            }),
            _ => skipped.push(format!(
                "{source} : permissions[{index}] attend action, resource (chaînes) et effect (allow, deny ou ask)"
            )),
        }
    }
    (rules, skipped)
}

/// The rule that decides the MCP tool `action`: the last whose action and resource match
/// it, the resource being `"*"`; `None` when none does.
pub fn matching<'a>(rules: &'a [McpRule], action: &str) -> Option<&'a McpRule> {
    rules
        .iter()
        .rev()
        .find(|rule| wildcard(action, &rule.action) && wildcard("*", &rule.resource))
}

/// OpenCode's `Wildcard.match` (`packages/core/src/util/wildcard.ts`): `*` any run of
/// characters, `?` one, every other character itself, the whole input; `\` read as
/// `/` on both sides; a pattern ending with ` *` also matches without that part. Case is
/// ignored on Windows only, as OpenCode does for an action that is no path.
pub fn wildcard(input: &str, pattern: &str) -> bool {
    let fold = |text: &str| -> Vec<char> {
        let text = text.replace('\\', "/");
        match cfg!(windows) {
            true => text.chars().flat_map(char::to_lowercase).collect(),
            false => text.chars().collect(),
        }
    };
    let (input, pattern) = (fold(input), fold(pattern));
    if let Some(head) = pattern.strip_suffix(&[' ', '*']) {
        if glob(&input, head) {
            return true;
        }
    }
    glob(&input, &pattern)
}

/// `*` and `?` over characters, with the usual backtracking to the last star.
fn glob(input: &[char], pattern: &[char]) -> bool {
    let (mut i, mut p) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < input.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, i));
                p += 1;
            }
            Some(&c) if c == '?' || c == input[i] => {
                i += 1;
                p += 1;
            }
            _ => match star {
                Some((at, from)) => {
                    p = at + 1;
                    i = from + 1;
                    star = Some((at, from + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_name_is_sanitized_as_opencode_does() {
        assert_eq!(tool_name("github", "search_issues"), "github_search_issues");
        assert_eq!(tool_name("my.server", "get-issue"), "my_server_get-issue");
        assert_eq!(tool_name("a b", "x/y.z é"), "a_b_x_y_z__");
        // One `_` per UTF-16 code unit, as OpenCode's regex: an emoji is two.
        assert_eq!(tool_name("gh", "read😀"), "gh_read__");
        assert_eq!(tool_name("gh", "é😀x"), "gh____x");
    }

    #[test]
    fn the_wildcard_is_opencodes_anchored_glob() {
        assert!(wildcard("github_search", "*"));
        assert!(wildcard("github_search", "github_*"));
        assert!(!wildcard("gitlab_search", "github_*"));
        assert!(wildcard("github_a", "github_?"));
        assert!(!wildcard("github_ab", "github_?"));
        assert!(!wildcard("xgithub_a", "github_*"), "anchored at the start");
        assert!(
            wildcard("a.b", "a.b") && !wildcard("aXb", "a.b"),
            "a dot is a dot"
        );
        assert!(wildcard("git status", "git *") && wildcard("git", "git *"));
        assert!(wildcard("*", "*") && !wildcard("*", "x"));
    }

    #[test]
    fn the_last_matching_rule_wins_and_an_entry_that_is_no_rule_is_left_out() {
        let file = json!([
            { "action": "*", "resource": "*", "effect": "allow" },
            { "action": "github_delete_*", "resource": "*", "effect": "ask" },
            { "action": "github_delete_repo", "resource": "*", "effect": "deny" },
            { "action": "github_*", "resource": "*.env", "effect": "deny" },
            { "action": "x", "effect": "allow" },
            { "action": "y", "resource": "*", "effect": "maybe" },
        ]);
        let (rules, skipped) = parse(Some(&file), "opencode.json");
        assert_eq!(rules.len(), 4);
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        assert!(skipped[0].contains("permissions[4]"), "{skipped:?}");
        let effect = |action: &str| matching(&rules, action).map(|rule| rule.effect);
        assert_eq!(effect("github_delete_repo"), Some(Rule::Deny));
        assert_eq!(effect("github_delete_issue"), Some(Rule::Ask));
        // A rule whose resource does not match `*` never decides an MCP tool.
        assert_eq!(effect("github_search"), Some(Rule::Allow));
        assert_eq!(
            matching(&rules, "github_delete_repo").unwrap().source,
            "opencode.json"
        );
        assert_eq!(matching(&rules[1..], "slack_post"), None);
        assert_eq!(parse(Some(&json!({})), "f").1.len(), 1);
        assert!(parse(None, "f").0.is_empty());
    }
}

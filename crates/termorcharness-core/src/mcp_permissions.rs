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
/// becomes `_` (`tool/runtime.ts`).
fn normalized(name: &str) -> String {
    name.chars()
        .map(
            |c| match c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                true => c,
                false => '_',
            },
        )
        .collect()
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

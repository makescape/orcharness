//! OpenCode's permissions for MCP tools (owner decision, 08/12/2026, issue #137): a list
//! of rules `{action, resource, effect}` (`packages/schema/src/permission.ts`), read from
//! the `permissions` array of OpenCode's files and of orcharness's own `mcp.json`, a
//! trusted project's included. For an MCP tool the action is its name in OpenCode's
//! registry, `<server>_<tool>` sanitized ([`tool_name`]), and the resource is `"*"`
//! (`packages/core/src/tool/mcp.ts`). The last rule that matches decides
//! (`packages/core/src/permission/policy.ts`); what the harness's mode makes of a call no
//! rule matches is [`crate::permissions::PermissionMode::apply_mcp`].
use crate::permissions::Rule;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// One rule, as a file wrote it, and the file (`source`) it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpRule {
    /// Action pattern matched against a normalized MCP tool call.
    pub action: String,
    /// Resource pattern covered by the rule.
    pub resource: String,
    /// Permission effect applied when the patterns match.
    pub effect: Rule,
    /// Path or label of the configuration that provided this rule.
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

/// The command OpenCode registers for the prompt `prompt` of `server`
/// (`plugin/command.ts`, `mcpCommandName`): both sanitized as [`tool_name`]'s parts,
/// joined by `:`.
pub fn prompt_command(server: &str, prompt: &str) -> String {
    format!("{}:{}", normalized(server), normalized(prompt))
}

/// A declared server other than `server` whose tools could bear the action of `tool` of
/// `server` too, decided from the servers' names alone (`declared`: every server
/// declared for the task, on or off, reachable or not): the action starts with that
/// server's sanitized name and `_` (`(a, b_c)` and `(a_b, c)` are both `a_b_c`), which
/// covers two names sanitized alike. A rule written for one pair could mean the other:
/// [`narrowing`] decides such an action.
pub fn ambiguous<'a>(
    declared: impl IntoIterator<Item = &'a str>,
    server: &str,
    tool: &str,
) -> Option<String> {
    let action = tool_name(server, tool);
    declared
        .into_iter()
        .find(|other| *other != server && action.starts_with(&format!("{}_", normalized(other))))
        .map(str::to_owned)
}

/// What the journal reads of an action [`ambiguous`] finds.
pub fn ambiguity_note(server: &str, tool: &str, other: &str) -> String {
    format!(
        "action \"{}\" is ambiguous: the declared server {other} may have a tool of the same name; \
         an allow rule does not apply to it, deny and ask do",
        tool_name(server, tool)
    )
}

/// Of `pairs` (server, tool), each pair whose OpenCode name another, different pair
/// has, with that other: neither a native tool nor a rule could tell them apart.
pub fn collisions(pairs: &[(String, String)]) -> BTreeMap<(String, String), (String, String)> {
    let mut by_name: BTreeMap<String, Vec<&(String, String)>> = BTreeMap::new();
    for pair in pairs {
        let same = by_name.entry(tool_name(&pair.0, &pair.1)).or_default();
        if !same.contains(&pair) {
            same.push(pair);
        }
    }
    let mut found = BTreeMap::new();
    for same in by_name.values().filter(|same| same.len() > 1) {
        for (index, pair) in same.iter().enumerate() {
            let other = same[usize::from(index == 0)];
            found.insert((*pair).clone(), other.clone());
        }
    }
    found
}

/// What the model, the catalog and the journal read of a pair [`collisions`] finds.
pub fn collision_note(server: &str, tool: &str, other: &(String, String)) -> String {
    format!(
        "OpenCode name \"{}\" shared with the tool {}/{}: no native tool for {server}/{tool}, \
         called through tools only; a permission rule on this name targets both",
        tool_name(server, tool),
        other.0,
        other.1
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
                vec![format!("{source}: permissions is not a list")],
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
                "{source}: permissions[{index}] expects action, resource (strings) and effect (allow, deny or ask)"
            )),
        }
    }
    (rules, skipped)
}

/// The rule that decides the MCP tool `action`: the last whose action and resource match
/// it, the resource being `"*"`; `None` when none does.
pub fn matching<'a>(rules: &'a [McpRule], action: &str) -> Option<&'a McpRule> {
    rules.iter().rev().find(|rule| matches(rule, action))
}

/// The action of reading an MCP resource, OpenCode's own (`tool/plugin/mcp-resource.ts`),
/// so that a rule written for OpenCode holds here too; its resource is
/// `<server>:<uri>` ([`resource_matching`]).
pub const READ_RESOURCE: &str = "opencode_read_mcp_resource";

/// The rule that decides reading `uri` of `server`: the last whose action matches
/// [`READ_RESOURCE`] and whose resource matches `<server>:<uri>`, as OpenCode asks it.
pub fn resource_matching<'a>(rules: &'a [McpRule], server: &str, uri: &str) -> Option<&'a McpRule> {
    let resource = format!("{server}:{uri}");
    rules
        .iter()
        .rev()
        .find(|rule| wildcard(READ_RESOURCE, &rule.action) && wildcard(&resource, &rule.resource))
}

/// The rule that decides an [`ambiguous`] `action`: one that narrows applies to every
/// pair it could mean, so the last matching `deny`, else the last matching `ask`; an
/// `allow` never, the mode's default deciding instead.
pub fn narrowing<'a>(rules: &'a [McpRule], action: &str) -> Option<&'a McpRule> {
    let last = |effect: Rule| {
        rules
            .iter()
            .rev()
            .find(|rule| rule.effect == effect && matches(rule, action))
    };
    last(Rule::Deny).or_else(|| last(Rule::Ask))
}

fn matches(rule: &McpRule, action: &str) -> bool {
    wildcard(action, &rule.action) && wildcard("*", &rule.resource)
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

    #[test]
    fn an_action_is_ambiguous_by_the_declared_names_alone() {
        let declared = ["a", "a_b", "my.srv", "other"];
        // `(a, b_c)` and `(a_b, c)` are both `a_b_c`: each could be meant.
        assert_eq!(ambiguous(declared, "a", "b_c").as_deref(), Some("a_b"));
        assert_eq!(ambiguous(declared, "a_b", "c").as_deref(), Some("a"));
        assert_eq!(ambiguous(declared, "a", "x"), None);
        // Two names sanitized alike.
        assert_eq!(
            ambiguous(["my.srv", "my_srv"], "my_srv", "t").as_deref(),
            Some("my.srv")
        );
        assert_eq!(ambiguous(["other"], "other", "x"), None);
        let (rules, _) = parse(
            Some(&json!([
                { "action": "a_*", "resource": "*", "effect": "deny" },
                { "action": "a_b_*", "resource": "*", "effect": "ask" },
                { "action": "a_b_c", "resource": "*", "effect": "allow" },
            ])),
            "f",
        );
        assert_eq!(narrowing(&rules, "a_b_c").unwrap().effect, Rule::Deny);
        assert_eq!(narrowing(&rules[1..], "a_b_c").unwrap().effect, Rule::Ask);
        assert_eq!(narrowing(&rules[2..], "a_b_c"), None);
    }

    #[test]
    fn two_pairs_of_one_name_collide_and_a_repeated_pair_does_not() {
        let pair = |s: &str, t: &str| (s.to_owned(), t.to_owned());
        let found = collisions(&[
            pair("gh", "get.issue"),
            pair("gh", "get_issue"),
            pair("gh", "list"),
            pair("gh", "list"),
        ]);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[&pair("gh", "get.issue")], pair("gh", "get_issue"));
        assert_eq!(found[&pair("gh", "get_issue")], pair("gh", "get.issue"));
    }
}

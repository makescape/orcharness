//! A conversation held in a provider's own CLI on this machine, read for a session to go on in it
//! (`nativeImport` of `harness_start`). Compiled into the Kernel's core, for its engines, and into
//! Orcharness Bash, so that both check the same things on the same bytes.
//!
//! The conversation is found by its id in the CLI's own history, never by a path a client sent, and
//! only ever read: one file, whole, once. What is checked, then handed to the engine, is that copy.
//! Its text is not interpreted: only the ids, the folder, the account and the cost it says it had.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The account a conversation, or a CLI, says it runs on: opaque ids, never an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The person's account (Claude Code), or the workspace (Codex).
    pub account: String,
    /// The organization that pays for it (Claude Code), or the user in the workspace (Codex).
    pub group: String,
}

impl Owner {
    fn new(account: &Value, group: &Value) -> Option<Self> {
        let text = |value: &Value| {
            value
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        Some(Self {
            account: text(account)?,
            group: text(group)?,
        })
    }

    /// What a client is given of it, and compares: a digest.
    pub fn binding(&self, provider: &str) -> String {
        digest(
            serde_json::json!([provider, self.account, self.group])
                .to_string()
                .as_bytes(),
        )
    }
}

/// A conversation as its file says it.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    /// The folder it was started in.
    pub origin: String,
    /// The accounts it names, each once. More than one: it changed hands.
    owners: Vec<Owner>,
    /// It names one by halves: that proves nothing.
    unnamed: bool,
    /// What Claude Code says it cost so far, in US dollars: a session that goes on in it counts
    /// from there.
    pub cost_usd: Option<f64>,
    /// The whole file.
    pub bytes: Vec<u8>,
}

/// Whether a conversation is an account's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Belongs {
    /// All it says names that account.
    Yes,
    /// It names another one.
    No,
    /// It names none, or the account cannot be told.
    Unknown,
}

/// Why a conversation could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unread {
    /// The history has none of that id.
    NotFound,
    /// It is there, with other bytes than those asked for.
    Changed,
    /// Not a file that can be taken in.
    Unreadable(&'static str),
}

/// Lowercase hex SHA-256.
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The conversation `id` of Claude Code, under its `projects` folder: one folder per working folder,
/// one file per conversation. `revision`: the digest of the bytes expected, `limit` their most.
pub fn claude(
    projects: &Path,
    id: &str,
    revision: &str,
    limit: u64,
) -> Result<Conversation, Unread> {
    let name = format!("{id}.jsonl");
    let files = folders(projects)
        .into_iter()
        .map(|folder| folder.join(&name));
    let bytes = expected(files.collect(), revision, limit)?;
    let mut read = Conversation::blank();
    for row in rows(&bytes) {
        let own = row["sessionId"] == id;
        match row["type"].as_str() {
            Some("session-owner") if own => {
                read.owned_by(Owner::new(&row["accountUuid"], &row["organizationUuid"]))
            }
            Some("cost-state") if own => {
                read.cost_usd = row["totalCostUSD"].as_f64().or(read.cost_usd)
            }
            // A sub-agent, or what Claude Code added itself, does not say where it was held.
            Some("user" | "assistant")
                if own && row["isSidechain"] != true && row["isMeta"] != true =>
            {
                read.held_in(&row["cwd"])
            }
            _ => {}
        }
    }
    read.whole(bytes)
}

/// The conversation `id` of Codex, under its home: `sessions/<year>/<month>/<day>` or
/// `archived_sessions`.
pub fn codex(home: &Path, id: &str, revision: &str, limit: u64) -> Result<Conversation, Unread> {
    let end = format!("-{id}.jsonl");
    let mut places = vec![home.join("archived_sessions")];
    for year in folders(&home.join("sessions")) {
        places.extend(folders(&year).iter().flat_map(|month| folders(month)));
    }
    let mut files = Vec::new();
    for entry in places
        .iter()
        .filter_map(|place| std::fs::read_dir(place).ok())
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&end))
        {
            files.push(entry.path());
        }
    }
    let bytes = expected(files, revision, limit)?;
    let mut read = Conversation::blank();
    for row in rows(&bytes) {
        let meta = &row["payload"];
        if row["type"] == "session_meta" && meta["id"] == id {
            read.owned_by(Owner::new(
                &meta["creator_account_id"],
                &meta["creator_user_id"],
            ));
            read.held_in(&meta["cwd"]);
        }
    }
    read.whole(bytes)
}

impl Conversation {
    /// A conversation nothing was read of yet.
    fn blank() -> Self {
        Self {
            origin: String::new(),
            owners: Vec::new(),
            unnamed: false,
            cost_usd: None,
            bytes: Vec::new(),
        }
    }

    /// Whether it is `account`'s, by what it says of itself.
    pub fn belongs_to(&self, account: Option<&Owner>) -> Belongs {
        match account {
            Some(account) if self.owners.iter().any(|owner| owner != account) => Belongs::No,
            Some(_) if !self.owners.is_empty() && !self.unnamed => Belongs::Yes,
            _ => Belongs::Unknown,
        }
    }

    fn owned_by(&mut self, owner: Option<Owner>) {
        match owner {
            Some(owner) if !self.owners.contains(&owner) => self.owners.push(owner),
            Some(_) => {}
            None => self.unnamed = true,
        }
    }

    fn held_in(&mut self, folder: &Value) {
        if self.origin.is_empty() {
            self.origin = folder.as_str().unwrap_or_default().to_owned();
        }
    }

    fn whole(mut self, bytes: Vec<u8>) -> Result<Self, Unread> {
        if self.origin.is_empty() {
            return Err(Unread::Unreadable(
                "it holds no message of this conversation",
            ));
        }
        self.bytes = bytes;
        Ok(self)
    }
}

/// The account the machine's Claude Code is signed in with, as its configuration file
/// (`~/.claude.json`, or the one of a `CLAUDE_CONFIG_DIR`) names it. Not a credential.
pub fn claude_account(config: &Path) -> Option<Owner> {
    let config: Value = serde_json::from_slice(&std::fs::read(config).ok()?).ok()?;
    let account = &config["oauthAccount"];
    Owner::new(&account["accountUuid"], &account["organizationUuid"])
}

/// The items `thread/inject_items` keeps, in the oldest Codex the harness runs (0.164.0) as in 0.180.
/// It answers without an error to any other one, and drops it.
pub const CODEX_ITEMS: [&str; 16] = [
    "agent_message",
    "compaction",
    "compaction_trigger",
    "configuration_update",
    "context_compaction",
    "custom_tool_call",
    "custom_tool_call_output",
    "function_call",
    "function_call_output",
    "image_generation_call",
    "local_shell_call",
    "message",
    "reasoning",
    "tool_search_call",
    "tool_search_output",
    "web_search_call",
];

/// What Codex gives its model of a conversation, in order: the messages, the reasoning, the calls
/// and their results, as it kept them. Left out: what it says of its own instructions and tools,
/// which are those of the thread that goes on. Refused when the file does not hold it all as is,
/// or holds what another thread would not take (`CODEX_ITEMS`).
pub fn codex_items(conversation: &[u8]) -> Result<Vec<Value>, Unread> {
    const SUMMARIZED: Unread =
        Unread::Unreadable("Codex summarized it without keeping what is left");
    let kept = |item: &Value| {
        item["type"] != "additional_tools"
            && !(item["type"] == "message"
                && matches!(item["role"].as_str(), Some("developer" | "system")))
    };
    let mut items = Vec::new();
    let mut summaries = 0;
    for row in rows(conversation) {
        let payload = &row["payload"];
        match (row["type"].as_str(), payload["type"].as_str()) {
            (Some("response_item"), _) if kept(payload) => items.push(payload.clone()),
            // What replaced all that came before.
            (Some("compacted"), _) => {
                let left = payload["replacement_history"]
                    .as_array()
                    .ok_or(SUMMARIZED)?;
                items = left.iter().filter(|item| kept(item)).cloned().collect();
                summaries += 1;
            }
            (Some("event_msg"), Some("context_compacted")) => summaries -= 1,
            (Some("event_msg"), Some("thread_rolled_back")) => {
                return Err(Unread::Unreadable("some of its turns were taken back"));
            }
            _ => {}
        }
    }
    let known = |item: &Value| {
        item["type"]
            .as_str()
            .is_some_and(|kind| CODEX_ITEMS.contains(&kind))
    };
    match summaries < 0 {
        true => Err(SUMMARIZED),
        false if items.iter().all(known) => Ok(items),
        false => Err(Unread::Unreadable(
            "it holds an item that this harness would lose",
        )),
    }
}

/// Whether a conversation held in `origin` belongs to `project`: that folder, or one inside it. Both
/// as the disk has them; a folder that is gone belongs to none.
pub fn held_within(origin: &str, project: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().ok();
    match (real(Path::new(origin)), real(project)) {
        (Some(origin), Some(project)) => origin.starts_with(project),
        _ => false,
    }
}

fn rows(bytes: &[u8]) -> impl Iterator<Item = Value> + '_ {
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
}

/// The folders of `parent`, links left out.
fn folders(parent: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

/// The bytes of the one of `files` whose digest is `revision`.
fn expected(files: Vec<PathBuf>, revision: &str, limit: u64) -> Result<Vec<u8>, Unread> {
    let mut found = Unread::NotFound;
    for file in files {
        match read(&file, limit) {
            Ok(Some(bytes)) if digest(&bytes) == revision => return Ok(bytes),
            Ok(Some(_)) => found = Unread::Changed,
            Ok(None) => {}
            Err(why) if found == Unread::NotFound => found = why,
            Err(_) => {}
        }
    }
    Err(found)
}

/// One regular file, whole. `None`: there is none.
fn read(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, Unread> {
    const FAILED: Unread = Unread::Unreadable("its file cannot be read");
    const LARGE: Unread = Unread::Unreadable("its file is too large");
    let about = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        about => about.map_err(|_| FAILED)?,
    };
    if !about.is_file() {
        return Err(Unread::Unreadable("its file is a link or a folder"));
    }
    if about.len() > limit {
        return Err(LARGE);
    }
    let mut bytes = Vec::with_capacity(about.len() as usize);
    let file = std::fs::File::open(path).map_err(|_| FAILED)?;
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FAILED)?;
    if bytes.len() as u64 > limit {
        return Err(LARGE);
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "b5e86387-c62b-4f07-9d59-c199316e9574";
    const OTHER: &str = "00000000-c62b-4f07-9d59-c199316e9574";
    const LIMIT: u64 = 1 << 20;

    fn jsonl(rows: &[Value]) -> Vec<u8> {
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>()
            .into_bytes()
    }

    fn owner(account: &str) -> Value {
        json!({"type": "session-owner", "accountUuid": account, "organizationUuid": "o", "sessionId": ID})
    }

    fn user(id: &str, cwd: &str) -> Value {
        json!({"type": "user", "sessionId": id, "cwd": cwd, "message": {"role": "user", "content": "hi"}})
    }

    fn keep(root: &Path, folder: &str, bytes: &[u8]) -> PathBuf {
        let file = root.join(folder).join(format!("{ID}.jsonl"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        file
    }

    #[test]
    fn a_claude_conversation_says_its_folder_its_account_and_its_cost() {
        let dir = tempfile::tempdir().unwrap();
        let mut sub_agent = user(ID, "/elsewhere");
        sub_agent["isSidechain"] = json!(true);
        let bytes = jsonl(&[
            owner("a"),
            sub_agent,
            user(OTHER, "/other"),
            user(ID, "/project"),
            json!({"type": "cost-state", "sessionId": ID, "totalCostUSD": 0.5}),
            owner("a"),
            json!({"type": "cost-state", "sessionId": ID, "totalCostUSD": 1.25}),
            user(ID, "/project/later"),
        ]);
        let file = keep(dir.path(), "-project", &bytes);
        let read = claude(dir.path(), ID, &digest(&bytes), LIMIT).unwrap();
        assert_eq!(
            (read.origin.as_str(), read.cost_usd),
            ("/project", Some(1.25))
        );
        assert_eq!(
            read.owners,
            [Owner {
                account: "a".into(),
                group: "o".into()
            }]
        );
        assert_eq!(read.bytes, bytes);
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        let mine = Owner {
            account: "a".into(),
            group: "o".into(),
        };
        assert_eq!(read.belongs_to(Some(&mine)), Belongs::Yes);
        assert_eq!(read.belongs_to(None), Belongs::Unknown);
        let half = json!({"type": "session-owner", "accountUuid": "a", "sessionId": ID});
        for (rows, belongs) in [
            // One that changed hands is nobody's alone.
            (
                vec![owner("a"), user(ID, "/project"), owner("b")],
                Belongs::No,
            ),
            (vec![owner("b"), user(ID, "/project")], Belongs::No),
            (vec![user(ID, "/project")], Belongs::Unknown),
            (
                vec![owner("a"), half, user(ID, "/project")],
                Belongs::Unknown,
            ),
        ] {
            let bytes = jsonl(&rows);
            keep(dir.path(), "-project", &bytes);
            let read = claude(dir.path(), ID, &digest(&bytes), LIMIT).unwrap();
            assert_eq!(read.belongs_to(Some(&mine)), belongs, "{rows:?}");
        }
    }

    #[test]
    fn a_conversation_is_found_by_its_id_and_its_exact_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = jsonl(&[user(ID, "/project")]);
        let asked =
            |revision: &str, limit| claude(dir.path(), ID, revision, limit).map(|read| read.owners);
        assert_eq!(asked(&digest(&bytes), LIMIT), Err(Unread::NotFound));
        keep(dir.path(), "-project", &bytes);
        assert_eq!(asked(&digest(&bytes), LIMIT), Ok(vec![]));
        assert_eq!(asked(&digest(b"before"), LIMIT), Err(Unread::Changed));
        assert!(matches!(
            asked(&digest(&bytes), 4),
            Err(Unread::Unreadable(_))
        ));
        // The same id in another folder: the one that was read.
        keep(dir.path(), "-another", b"{}\n");
        assert_eq!(asked(&digest(&bytes), LIMIT), Ok(vec![]));
        let empty = jsonl(&[user(OTHER, "/project")]);
        keep(dir.path(), "-project", &empty);
        assert!(matches!(
            asked(&digest(&empty), LIMIT),
            Err(Unread::Unreadable(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = jsonl(&[user(ID, "/project")]);
        let real = dir.path().join("real.jsonl");
        std::fs::write(&real, &bytes).unwrap();
        let projects = dir.path().join("projects");
        std::fs::create_dir_all(projects.join("-project")).unwrap();
        std::os::unix::fs::symlink(&real, projects.join("-project").join(format!("{ID}.jsonl")))
            .unwrap();
        let read = claude(&projects, ID, &digest(&bytes), LIMIT);
        assert!(matches!(read, Err(Unread::Unreadable(_))));
    }

    #[test]
    fn a_codex_conversation_is_read_from_its_day_or_its_archive() {
        let meta = json!({"type": "session_meta", "payload": {"id": ID, "cwd": "/project",
            "creator_account_id": "w", "creator_user_id": "u"}});
        let bytes = jsonl(&[meta, json!({"type": "response_item", "payload": {}})]);
        for place in ["sessions/2026/12/28", "archived_sessions"] {
            let home = tempfile::tempdir().unwrap();
            let folder = home.path().join(place);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join(format!("rollout-2026-12-28T00-00-00-{ID}.jsonl")),
                &bytes,
            )
            .unwrap();
            let read = codex(home.path(), ID, &digest(&bytes), LIMIT).unwrap();
            assert_eq!(read.origin, "/project");
            assert_eq!(
                read.owners,
                [Owner {
                    account: "w".into(),
                    group: "u".into()
                }]
            );
            assert_eq!(
                codex(home.path(), OTHER, &digest(&bytes), LIMIT),
                Err(Unread::NotFound)
            );
        }
    }

    #[test]
    fn codex_items_are_those_its_model_reads_without_its_instructions() {
        let item = |payload: Value| json!({"type": "response_item", "payload": payload});
        let said =
            |role: &str, text: &str| json!({"type": "message", "role": role, "content": text});
        let call = json!({"type": "function_call", "name": "exec_command", "call_id": "c"});
        let rows = [
            json!({"type": "session_meta", "payload": {"id": ID}}),
            item(json!({"type": "additional_tools", "role": "developer"})),
            item(said("developer", "rules")),
            item(said("user", "first")),
            item(call.clone()),
            item(said("assistant", "done")),
        ];
        let read = |rows: &[Value]| codex_items(&jsonl(rows));
        assert_eq!(
            read(&rows).unwrap(),
            [said("user", "first"), call, said("assistant", "done")]
        );
        let after = |row: Value| read(&[&rows[..], &[row, item(said("user", "next"))]].concat());
        let left = json!([said("developer", "rules"), said("user", "summary")]);
        let compacted =
            after(json!({"type": "compacted", "payload": {"replacement_history": left}}));
        assert_eq!(
            compacted.unwrap(),
            [said("user", "summary"), said("user", "next")]
        );
        for lossy in [
            item(json!({"type": "ghost", "text": "from a later Codex"})),
            item(json!({"text": "of no type"})),
            json!({"type": "compacted", "payload": {"message": "summary"}}),
            json!({"type": "event_msg", "payload": {"type": "context_compacted"}}),
            json!({"type": "event_msg", "payload": {"type": "thread_rolled_back", "num_turns": 1}}),
        ] {
            assert!(matches!(after(lossy), Err(Unread::Unreadable(_))));
        }
    }

    #[test]
    fn a_project_holds_its_own_folder_and_those_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        for folder in ["project/src", "project-two"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        let held = |origin: &str| held_within(dir.path().join(origin).to_str().unwrap(), &project);
        assert!(held("project") && held("project/src"));
        assert!(!held("project-two") && !held("") && !held("project/gone"));
    }

    #[test]
    fn an_account_is_given_as_a_digest_of_its_ids() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".claude.json");
        assert_eq!(claude_account(&file), None);
        std::fs::write(
            &file,
            json!({"oauthAccount": {"accountUuid": "a"}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            claude_account(&file),
            None,
            "half an account proves nothing"
        );
        let full = json!({"oauthAccount": {"accountUuid": "a", "organizationUuid": "o",
            "emailAddress": "me@example.com"}});
        std::fs::write(&file, full.to_string()).unwrap();
        let owner = claude_account(&file).unwrap();
        assert_eq!(
            owner,
            Owner {
                account: "a".into(),
                group: "o".into()
            }
        );
        assert_eq!(owner.binding("claude").len(), 64);
        assert_ne!(owner.binding("claude"), owner.binding("codex"));
    }
}

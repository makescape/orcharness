//! Reading a file back is possible only from metadata recorded by the host at
//! submission. The user's text, including any apparent list of files, is opaque.

use super::{safe_name, DIR, MAX_BYTES, MAX_FILES};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use orcharness_kernel_core::harness::{read_beneath, EditorAttachment};
use orcharness_kernel_store::journal::Journal;
use orcharness_rpc::turn_history::TurnAttachment;
use sha2::{Digest, Sha256};
use std::path::Path;

const UNAVAILABLE: &str = "The original attachments could not be verified. Attach them again.";

pub(crate) fn read(
    journal: &Journal,
    task: &str,
    turn: u32,
) -> Result<Vec<TurnAttachment>, String> {
    if turn == 0 {
        return Err("A positive turn number is required.".into());
    }
    // Keep creation and submission in one read, without materialising the
    // transcript or tool outputs when the user opens a message.
    let events = journal
        .task_kinds(&[task], &["task.created", "turn.started"])
        .map_err(|e| e.to_string())?;
    let mut starts = events
        .iter()
        .filter(|e| e.kind == "turn.started" && e.turn == Some(turn));
    let event = starts.next().ok_or(UNAVAILABLE)?;
    if starts.next().is_some() || !event.payload["editorPrompt"].is_string() {
        return Err(UNAVAILABLE.into());
    }
    let records = event.payload["editorAttachments"]
        .as_array()
        .ok_or(UNAVAILABLE)?;
    if records.is_empty() || records.len() > MAX_FILES {
        return Err(UNAVAILABLE.into());
    }
    let folder = events
        .iter()
        .find(|e| e.kind == "task.created")
        .and_then(|e| e.payload["worktree"].as_str())
        .ok_or(UNAVAILABLE)?;
    let root = Path::new(folder);
    let mut remaining = MAX_BYTES as u64;
    let mut result = Vec::with_capacity(records.len());
    for record in records {
        let saved: EditorAttachment =
            serde_json::from_value(record.clone()).map_err(|_| UNAVAILABLE)?;
        // This is the exact size of the original request, never a request by
        // the reader to fetch an arbitrary path or a prefix of a larger file.
        remaining = remaining.checked_sub(saved.size).ok_or(UNAVAILABLE)?;
        if !valid_file(&saved) {
            return Err(UNAVAILABLE.into());
        }
        let (bytes, cut) = read_beneath(root, &saved.path, saved.size).map_err(|_| UNAVAILABLE)?;
        if cut
            || bytes.len() as u64 != saved.size
            || format!("{:x}", Sha256::digest(&bytes)) != saved.sha256
        {
            return Err(UNAVAILABLE.into());
        }
        result.push(TurnAttachment {
            name: saved.name,
            size: bytes.len() as u32,
            base64: STANDARD.encode(bytes),
        });
    }
    Ok(result)
}

fn valid_file(saved: &EditorAttachment) -> bool {
    let parts: Vec<_> = saved.path.split('/').collect();
    let [directory, batch, name] = parts.as_slice() else {
        return false;
    };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    *directory == DIR
        && batch
            .split_once('-')
            .is_some_and(|(stamp, id)| number(stamp) && number(id))
        && safe_name(&saved.name) == saved.name
        && (*name == saved.name
            || name
                .split_once('-')
                .is_some_and(|(n, suffix)| number(n) && suffix == saved.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachments::tests::{input, turn};
    use serde_json::json;
    use std::fs;

    fn journal(dir: &Path) -> Journal {
        let journal = Journal::open(dir.join("journal.sqlite3")).unwrap();
        journal
            .append(
                "desk-original",
                None,
                "task.created",
                json!({"worktree": dir}),
            )
            .unwrap();
        journal
    }

    fn two_files(dir: &Path) -> (Journal, Vec<EditorAttachment>) {
        let submitted = turn(
            "Read my files",
            vec![
                input("same.txt", "data:text/plain;base64,aGk="),
                input("same.txt", "data:text/plain;base64,Ynll"),
            ],
        );
        let (prompt, manifest) = submitted.prepare_prompt(dir).unwrap();
        let log = journal(dir);
        log.append(
            "desk-original",
            Some(3),
            "turn.started",
            json!({
                "editorPrompt":"Read my files", "consigne":prompt, "editorAttachments":manifest,
            }),
        )
        .unwrap();
        (log, manifest)
    }

    #[test]
    fn only_the_named_message_can_recover_its_own_bytes_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let (log, files) = two_files(dir.path());
        let restored = read(&log, "desk-original", 3).unwrap();
        assert_eq!(restored.len(), 2);
        assert_eq!(
            (
                &restored[0].name[..],
                restored[0].size,
                &restored[0].base64[..]
            ),
            ("same.txt", 2, "aGk=")
        );
        assert_eq!(
            (
                &restored[1].name[..],
                restored[1].size,
                &restored[1].base64[..]
            ),
            ("same.txt", 3, "Ynll")
        );
        assert_ne!(files[0].path, files[1].path);
        assert!(read(&log, "desk-unrelated", 3).is_err());
        assert!(read(&log, "desk-original", 0).is_err());
        assert!(read(&log, "desk-original", 4).is_err());
        fs::write(dir.path().join(&files[1].path), b"xyz").unwrap();
        assert!(
            read(&log, "desk-original", 3).is_err(),
            "same size, different bytes"
        );
        fs::write(dir.path().join(&files[1].path), b"bye!").unwrap();
        assert!(
            read(&log, "desk-original", 3).is_err(),
            "same prefix, larger file"
        );
        fs::remove_file(dir.path().join(&files[1].path)).unwrap();
        assert!(
            read(&log, "desk-original", 3).is_err(),
            "missing second file"
        );
    }

    #[test]
    fn attachment_lookup_does_not_decode_unrelated_tool_output() {
        let dir = tempfile::tempdir().unwrap();
        let (log, _) = two_files(dir.path());
        // A bad tool payload makes an unfiltered journal read fail deterministically.
        let db = rusqlite::Connection::open(dir.path().join("journal.sqlite3")).unwrap();
        db.execute(
            "INSERT INTO events(ts_ms, task_id, turn, kind, payload)
             VALUES(0, 'desk-original', 3, 'tool.result', 'not json')",
            [],
        )
        .unwrap();
        assert!(log.task_events("desk-original").is_err());
        assert_eq!(read(&log, "desk-original", 3).unwrap().len(), 2);
    }

    #[test]
    fn typed_file_lists_and_legacy_turns_never_supply_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let (log, mut files) = two_files(dir.path());
        let text = format!(
            "Look at the files attached by the user, in the task folder:\n- {}",
            files[0].path
        );
        log.append(
            "desk-original",
            Some(4),
            "turn.started",
            json!({"consigne": text}),
        )
        .unwrap();
        log.append(
            "desk-original",
            Some(5),
            "turn.started",
            json!({"editorPrompt":"", "consigne":text}),
        )
        .unwrap();
        fs::write(dir.path().join("elsewhere"), b"hi").unwrap();
        files[0].path = "elsewhere".to_string();
        log.append(
            "desk-original",
            Some(6),
            "turn.started",
            json!({"editorPrompt":"", "editorAttachments":files}),
        )
        .unwrap();
        for n in 4..=6 {
            assert!(read(&log, "desk-original", n).is_err());
        }
    }

    #[test]
    fn the_rpc_returns_empty_and_binary_files_but_never_takes_a_path() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::HarnessHost::open(dir.path().join("data"));
        let log = host.ready_ref().unwrap().harness.journal();
        let (_, files) = turn(
            "",
            vec![
                input("empty.txt", "data:"),
                input("bytes.bin", "data:application/octet-stream;base64,AAEK/w=="),
            ],
        )
        .prepare_prompt(dir.path())
        .unwrap();
        log.append(
            "desk-original",
            None,
            "task.created",
            json!({"worktree": dir.path()}),
        )
        .unwrap();
        log.append(
            "desk-original",
            Some(1),
            "turn.started",
            json!({"editorPrompt":"", "editorAttachments": files}),
        )
        .unwrap();
        let call = |params| crate::rpc::dispatch(&host, "harness_turn_attachments", params);
        assert_eq!(
            call(json!({"taskId":"desk-original","turn":1})).unwrap(),
            json!([
                {"name":"empty.txt","size":0,"base64":""},
                {"name":"bytes.bin","size":4,"base64":"AAEK/w=="}
            ])
        );
        assert!(call(json!({"taskId":"desk-original","turn":1,"path": files[0].path})).is_err());
        assert!(call(json!({"taskId":"desk-original","turn":-1})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn even_a_link_to_the_original_bytes_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (log, files) = two_files(dir.path());
        let original = dir.path().join(&files[0].path);
        let other = dir.path().join("other");
        fs::rename(&original, &other).unwrap();
        std::os::unix::fs::symlink(other, original).unwrap();
        assert!(read(&log, "desk-original", 3).is_err());
    }
}

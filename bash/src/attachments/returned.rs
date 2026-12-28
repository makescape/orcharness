//! A read is authorized by the recorded manifest of one admitted turn.
//! Message text alone is never a source of paths. No bytes go into the journal.

use super::{DIR, MAX_BYTES, MAX_FILES, render, safe_name};
use crate::os::preview::Dir;
use orcharness_rpc::turn_history::TurnAttachment;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

struct Saved {
    name: String,
    allocated: String,
    size: usize,
    sha256: String,
}

/// Validated in full before opening any member. All files of one message
/// share the batch created by the daemon, including duplicate user names.
pub(crate) struct Manifest {
    batch: String,
    files: Vec<Saved>,
}

fn number(text: &str) -> Option<u64> {
    let n: u64 = text.parse().ok()?;
    (n.to_string() == text).then_some(n)
}

impl Manifest {
    pub(crate) fn parse(payload: &Value) -> Option<Self> {
        let text = payload["editorPrompt"].as_str()?;
        let rows = payload["editorAttachments"].as_array()?;
        if rows.is_empty() || rows.len() > MAX_FILES {
            return None;
        }
        let mut batch = None;
        let mut files = Vec::with_capacity(rows.len());
        let mut paths = Vec::with_capacity(rows.len());
        let mut seen = HashSet::new();
        let mut remaining = MAX_BYTES;
        for row in rows {
            let path = row["path"].as_str()?;
            let mut parts = path.split('/');
            if parts.next()? != DIR {
                return None;
            }
            let folder = parts.next()?;
            let (stamp, id) = folder.split_once('-')?;
            number(stamp)?;
            number(id)?;
            let allocated = parts.next()?;
            let name = row["name"].as_str()?;
            let size = usize::try_from(row["size"].as_u64()?).ok()?;
            remaining = remaining.checked_sub(size)?;
            let sha256 = row["sha256"].as_str()?;
            if parts.next().is_some()
                || !seen.insert(allocated)
                || batch.replace(folder).is_some_and(|first| first != folder)
                || safe_name(name) != name
                || sha256.len() != 64
                || !sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return None;
            }
            if allocated != name {
                let (prefix, suffix) = allocated.split_once('-')?;
                if !(2..=MAX_FILES as u64).contains(&number(prefix)?) || suffix != name {
                    return None;
                }
            }
            paths.push(path.to_owned());
            files.push(Saved {
                name: name.into(),
                allocated: allocated.into(),
                size,
                sha256: sha256.into(),
            });
        }
        // Detect a missing or reordered record, without extracting anything
        // from the engine's prompt (which may itself quote a list).
        if payload["consigne"] != render(text, &paths) {
            return None;
        }
        Some(Self {
            batch: batch?.to_owned(),
            files,
        })
    }

    pub(crate) fn read(self, root: &Dir) -> Option<Value> {
        let batch = root.child(DIR).ok()?.child(&self.batch).ok()?;
        let mut reply = Vec::with_capacity(self.files.len());
        for file in self.files {
            let (bytes, cut) = batch.read(&file.allocated, file.size).ok()?;
            if cut
                || bytes.len() != file.size
                || format!("{:x}", Sha256::digest(&bytes)) != file.sha256
            {
                return None;
            }
            // Serialize only metadata. Move the encoded string into the
            // response rather than cloning it through serde_json::to_value.
            let mut entry = json!(TurnAttachment {
                name: file.name,
                size: file.size as u32,
                base64: String::new(),
            });
            entry["base64"] = Value::String(crate::proxy::base64(&bytes));
            reply.push(entry);
        }
        Some(Value::Array(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachments::{decode, join};

    fn recorded() -> Value {
        let temp = tempfile::tempdir().unwrap();
        let files = decode(&json!([
            {"name":"same.txt","content":"data:text/plain;base64,QQ=="},
            {"name":"same.txt","content":"data:text/plain;base64,Qg=="}
        ]))
        .unwrap();
        let (prompt, manifest) = join(temp.path(), "A", &files).unwrap();
        json!({"consigne":prompt,"editorPrompt":"A","editorAttachments":manifest})
    }

    fn set_path(payload: &mut Value, path: &str) {
        payload["editorAttachments"][1]["path"] = json!(path);
        let first = payload["editorAttachments"][0]["path"]
            .as_str()
            .unwrap()
            .to_string();
        payload["consigne"] = json!(render("A", &[first, path.to_owned()]));
    }

    #[test]
    fn attachment_proof_checks_paths_names_sizes_and_one_batch_before_reading() {
        let original = recorded();
        assert!(Manifest::parse(&original).is_some());
        let first = original["editorAttachments"][0]["path"].as_str().unwrap();
        let parent = first.rsplit_once('/').unwrap().0;
        for path in [
            first.to_owned(),
            format!("{parent}/other.txt"),
            format!("{parent}/../same.txt"),
            format!("{parent}/1-same.txt"),
            format!("{parent}/02-same.txt"),
            format!("{parent}/21-same.txt"),
            ".orcharness-attachments/1-1/2-same.txt".into(),
            ".orcharness-attachments/abc-xyz/2-same.txt".into(),
            "/outside/same.txt".into(),
            ".git/1-0/same.txt".into(),
        ] {
            let mut bad = original.clone();
            set_path(&mut bad, &path);
            assert!(Manifest::parse(&bad).is_none(), "{path}");
        }
        for (field, invalid) in [
            ("size", json!(MAX_BYTES)),
            ("size", json!(u64::MAX)),
            ("size", json!(-1)),
            ("name", json!("../same.txt")),
            ("sha256", json!("invalid")),
        ] {
            let mut bad = original.clone();
            bad["editorAttachments"][1][field] = invalid;
            assert!(Manifest::parse(&bad).is_none(), "{field}");
        }
        let mut bad = original.clone();
        bad["editorAttachments"] = json!([]);
        assert!(Manifest::parse(&bad).is_none());
        bad["editorAttachments"] = Value::Array(vec![
            original["editorAttachments"][0].clone();
            MAX_FILES + 1
        ]);
        assert!(Manifest::parse(&bad).is_none());
        let mut exact = original;
        exact["editorAttachments"][1]["size"] = json!(MAX_BYTES - 1);
        assert!(Manifest::parse(&exact).is_some());
    }
}

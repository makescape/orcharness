//! The additional folders of a session (`extraDirectories` with `rootAttribution`), as the model
//! has them: it reads them as the project, and the `put` command asks the host to write one file
//! there, which the user approves folder by folder (`daemon/roots.rs`).
//!
//! `put` is a command of the sandbox as `mcp` and `docker` are: the model's one tool stays
//! `bash`, and a session without additional folders has neither the command nor a word about it.

use crate::mcp;
use serde_json::{Value, json};
use std::io::Read;
use std::path::PathBuf;

/// The proxy's name for the daemon's socket, for `put`: never resolved.
pub const HOST: &str = "folders.orcharness.internal";
/// Set in the sandbox's environment when the session has additional folders.
pub const ENABLED: &str = "ORCHARNESS_FOLDERS";
const USAGE: &str = "usage: <command> | put [--empty] <path>";
/// Why a sub-agent that works in its own copy of the project has no `put`.
pub const APART: &str = "a sub-agent that works in its own copy of the repository writes in no \
                         additional folder: say what to write there in your answer";

/// The section of the system prompt.
pub fn prompt(folders: &[PathBuf]) -> String {
    let listed: Vec<String> = folders
        .iter()
        .map(|folder| format!("`{}`", folder.display()))
        .collect();
    format!(
        "\n# Additional folders\n\nBesides the project, this session reads: {}. Commands cannot \
         write there. `<command> | put <path>` replaces or creates one text file there with what \
         it reads, once the user approves that file; read the file first and give its whole new \
         content. If a write is refused, do not try it another way: say so.\n",
        listed.join(", ")
    )
}

/// `orcharness-bash put ...`, in the sandbox. `Err` is printed and ends with status 1.
pub fn command(args: &[String]) -> Result<String, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (path, empty) = match words.as_slice() {
        ["--empty", path] => (*path, true),
        [path] if !path.starts_with('-') => (*path, false),
        _ => return Err(USAGE.into()),
    };
    let path = std::path::absolute(path).map_err(|e| format!("{path}: {e}"))?;
    let path = path.to_str().ok_or("the path is not UTF-8")?;
    let mut text = String::new();
    if !empty {
        let mut input = std::io::stdin().lock().take(mcp::MAX_REQUEST);
        input
            .read_to_string(&mut text)
            .map_err(|_| "put writes text files only: the input is not UTF-8")?;
        // What a failed command leaves in the pipe would empty the file.
        if text.is_empty() {
            return Err(
                "nothing on the standard input: the file is left as it is (--empty \
                        empties it)"
                    .into(),
            );
        }
    }
    let done = mcp::ask(HOST, &json!({"op": "write", "path": path, "text": text}))?;
    Ok(said(&done))
}

fn said(done: &Value) -> String {
    let path = done["path"].as_str().unwrap_or_default();
    match done["unchanged"] == true {
        true => format!("{path} already reads so: nothing was written\n"),
        false => format!("wrote {path} ({} bytes)\n", done["bytes"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_call_is_refused_before_anything_is_asked() {
        let run =
            |words: &[&str]| command(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        for words in [&[][..], &["a", "b"], &["--force", "a"], &["--empty"]] {
            assert_eq!(run(words).unwrap_err(), USAGE, "{words:?}");
        }
    }

    #[test]
    fn the_prompt_names_the_folders_and_the_answer_says_what_was_done() {
        let prompt = prompt(&["/a/client".into(), "/b".into()]);
        assert!(
            prompt.contains("`/a/client`, `/b`") && prompt.contains("put <path>"),
            "{prompt}"
        );
        assert_eq!(
            said(&json!({"path": "/b/x", "bytes": 3})),
            "wrote /b/x (3 bytes)\n"
        );
        assert!(said(&json!({"path": "/b/x", "unchanged": true})).contains("nothing was written"));
    }
}

//! Each transcript compared with the projection of its whole task.
use super::{sort, Finding, Report, Severity};
use std::path::Path;
use termorcharness_store::journal::{Journal, JournalError};
use termorcharness_store::transcript::{self, Sync};

/// Compares the transcript of every task of the report with its journal.
/// The whole task is reprojected, whatever the window of the report.
///
/// A file that is only behind on a task still open is a warning (another
/// process may be writing it); any other difference is an error, and
/// `journal transcript --rebuild` repairs it from the journal.
pub fn check_transcripts(
    report: &mut Report,
    dir: &Path,
    journal: &Journal,
) -> Result<(), JournalError> {
    let mut missing = Vec::new();
    for task in &report.tasks {
        let events = journal.task_events(&task.task_id)?;
        let finding = |severity, code, message| Finding {
            severity,
            code,
            task_id: task.task_id.clone(),
            turn: None,
            seq: None,
            message,
        };
        match transcript::verify(dir, &task.task_id, &events) {
            Ok(Sync::InSync) => {}
            Ok(Sync::Missing) => missing.push(task.task_id.clone()),
            Ok(Sync::Diverged {
                line,
                expected,
                found,
            }) => {
                let behind = line == found + 1 && found < expected;
                report.findings.push(if behind && !task.closed {
                    finding(
                        Severity::Warning,
                        "transcript.behind",
                        format!("transcription en retard : {found} ligne(s) sur {expected}, tâche encore ouverte"),
                    )
                } else {
                    finding(
                        Severity::Error,
                        "transcript.out_of_sync",
                        format!("transcription différente du journal à la ligne {line} ({found} ligne(s), {expected} attendue(s))"),
                    )
                });
            }
            Err(error) => report.findings.push(finding(
                Severity::Error,
                "transcript.unreadable",
                error.to_string(),
            )),
        }
    }
    if !missing.is_empty() {
        report.findings.push(Finding {
            severity: Severity::Warning,
            code: "transcript.missing",
            task_id: String::new(),
            turn: None,
            seq: None,
            message: format!(
                "{} tâche(s) sans transcription (antérieures aux transcriptions, ou écriture échouée) : `journal transcript --rebuild`",
                missing.len()
            ),
        });
    }
    sort(&mut report.findings);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyze;
    use serde_json::json;

    #[test]
    fn transcripts_are_checked_against_the_whole_task() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("j.sqlite3")).unwrap();
        let transcripts = dir.path().join(transcript::DIR);
        for task in ["sync", "torn", "behind", "absent"] {
            journal
                .append(task, None, "task.created", json!({}))
                .unwrap();
            journal
                .append(task, Some(1), "turn.started", json!({ "consigne": "a" }))
                .unwrap();
            journal
                .append(task, Some(1), "engine.message", json!({ "text": "b" }))
                .unwrap();
            if task != "behind" {
                journal
                    .append(task, None, "task.closed", json!({}))
                    .unwrap();
            }
            if task != "absent" {
                transcript::rebuild(&transcripts, &journal, task).unwrap();
            }
        }
        let file = |task| transcript::path(&transcripts, task).unwrap();
        let text = std::fs::read_to_string(file("torn")).unwrap();
        std::fs::write(file("torn"), text.replace("\"b\"", "\"c\"")).unwrap();
        journal
            .append("behind", Some(1), "engine.message", json!({ "text": "d" }))
            .unwrap();

        let mut report = analyze(&journal.events_since(0).unwrap());
        check_transcripts(&mut report, &transcripts, &journal).unwrap();
        let codes: Vec<(&str, &str)> = report
            .findings
            .iter()
            .filter(|f| f.code.starts_with("transcript."))
            .map(|f| (f.code, f.task_id.as_str()))
            .collect();
        assert_eq!(
            codes,
            [
                ("transcript.out_of_sync", "torn"),
                ("transcript.missing", ""),
                ("transcript.behind", "behind"),
            ]
        );
    }
}

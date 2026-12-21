//! Whether an engine's program is installed, and in which version.
use orcharness_kernel_engine_claude::CLAUDE_VERSION;
use serde::Serialize;

/// The engine's program: Codex and an ACP agent a version the compatibility manifest
/// supports (or orcharness's copy), Claude Code any version.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeView {
    /// `ready`, `missing` or `outdated`.
    pub state: &'static str,
    /// Detected version of the candidate program, when it answered.
    pub found: Option<String>,
    /// Version validated by this host's engine contract.
    pub expected: &'static str,
    /// Official command to run by hand; `None` when orcharness installs it itself.
    pub install_command: Option<String>,
}

impl RuntimeView {
    /// A version that cannot be read does not block: the engine checks it again.
    pub(super) fn found(found: Option<String>, expected: &'static str) -> Self {
        let state = match &found {
            Some(version) if version != expected => "outdated",
            _ => "ready",
        };
        Self {
            state,
            found,
            expected,
            install_command: None,
        }
    }

    pub(super) fn missing(expected: &'static str) -> Self {
        Self {
            state: "missing",
            ..Self::found(None, expected)
        }
    }

    /// The program `programs` chose: ready when there is one; else `outdated` when the
    /// machine has one in a version orcharness does not run, `missing` without any.
    pub(super) fn chosen(choice: &crate::programs::Choice) -> Self {
        let expected = choice.validated;
        match (&choice.chosen, &choice.machine) {
            (Some(program), _) => Self {
                state: "ready",
                found: program.version.clone(),
                expected,
                install_command: None,
            },
            (None, Some(machine)) => Self {
                state: "outdated",
                found: machine.version.clone(),
                expected,
                install_command: None,
            },
            (None, None) => Self::missing(expected),
        }
    }

    /// Claude Code runs in any version: only its absence stops a task.
    pub(super) fn any_version(found: Option<String>) -> Self {
        Self {
            state: "ready",
            found,
            expected: CLAUDE_VERSION,
            install_command: None,
        }
    }

    /// The official installer, without a version: it installs the latest, which is what
    /// Claude Code updates itself to anyway and what orcharness runs, and links it from
    /// `~/.local/bin/claude`, where `orcharness_kernel_engine_claude::default_program` looks first.
    pub(super) fn with_claude_command(mut self) -> Self {
        if self.state != "ready" {
            self.install_command = Some(
                if cfg!(windows) {
                    "irm https://claude.ai/install.ps1 | iex"
                } else {
                    "curl -fsSL https://claude.ai/install.sh | bash"
                }
                .into(),
            );
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_state_follows_the_pinned_version() {
        assert_eq!(RuntimeView::found(Some("1.0".into()), "1.0").state, "ready");
        assert_eq!(
            RuntimeView::found(Some("0.9".into()), "1.0").state,
            "outdated"
        );
        assert_eq!(RuntimeView::found(None, "1.0").state, "ready");
        assert_eq!(RuntimeView::missing("1.0").state, "missing");
    }

    #[test]
    fn only_a_missing_claude_gets_a_command_whatever_its_version() {
        let other = RuntimeView::any_version(Some("9.9.9".into()));
        assert_eq!(other.state, "ready");
        assert_eq!(other.with_claude_command().install_command, None);
        let command = RuntimeView::missing(CLAUDE_VERSION)
            .with_claude_command()
            .install_command
            .unwrap();
        assert!(command.starts_with(if cfg!(windows) { "irm " } else { "curl " }));
        // The latest, never a version that Claude Code has since left behind. The
        // Windows script's own extension (`.ps1`) is not one.
        let command = command.replace("install.ps1", "install");
        assert!(!command.contains(|c: char| c.is_ascii_digit()), "{command}");
    }
}

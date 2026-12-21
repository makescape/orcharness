//! Answers cards in the terminal, or accepts them all with `--yes`. An answer
//! may cover the same request for the rest of the turn (`t`) or of the task
//! (`T`); `--grant` sets that reach for `--yes`.
use super::{paint, AMBER, DIM, RED};
use orcharness_kernel::permissions::{Answer, Approver, Card, Decision, Scope};
use std::io::{BufRead, IsTerminal, Write};
use std::sync::Mutex;

/// Why a card is refused when no terminal can answer it, for the model and the journal.
const NO_TERMINAL: &str =
    "card refused: no terminal to answer it (run again in a terminal, or with --yes)";

/// Held while a card waits for its answer in the terminal.
static ASKING: Mutex<()> = Mutex::new(());

pub struct Prompt {
    pub yes: bool,
    /// Reach of the answers given by `--yes`.
    pub grant: Scope,
}

impl Approver for Prompt {
    fn interactive_commands(&self) -> bool {
        !self.yes && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
    }

    fn decide(&self, card: &Card) -> Answer {
        let mut header = paint(AMBER, &format!("  ● card {} · {}", card.id, card.summary));
        // A tainted exit: no t, T nor --grant covers it.
        if let Some(taint) = &card.taint {
            header = format!("{header}\n  {}", paint(RED, taint));
        }
        if self.yes {
            let scope = if card.groupable {
                self.grant
            } else {
                Scope::Once
            };
            println!(
                "{header} {}",
                paint(DIM, &format!("(granted by --yes{})", reach(scope)))
            );
            return Answer {
                decision: Decision::Allow,
                scope,
            };
        }
        // No terminal to answer in (a pipe, a script): refused at once, never left
        // waiting, as OpenCode refuses what would ask in a run without a prompt.
        if !std::io::stdin().is_terminal() {
            println!("{header} {}", paint(DIM, "(refused: no terminal)"));
            return Decision::Deny {
                reason: NO_TERMINAL.into(),
            }
            .into();
        }
        // The cards of `--workers` come from several threads: one question at a time.
        let _asking = ASKING.lock().unwrap_or_else(|p| p.into_inner());
        let choices = if card.groupable {
            "[y] yes · [t] for this turn · [T] for the task · [N] no"
        } else {
            "[y] yes · [N] no"
        };
        print!("{header}\n  Allow? {choices} ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        // EOF or a read error is a refusal: fail closed.
        let scope = match std::io::stdin().lock().read_line(&mut line) {
            Ok(n) if n > 0 => match line.trim() {
                "o" | "O" | "oui" | "y" => Some(Scope::Once),
                "t" if card.groupable => Some(Scope::Turn),
                "T" if card.groupable => Some(Scope::Task),
                _ => None,
            },
            _ => None,
        };
        match scope {
            Some(scope) => Answer {
                decision: Decision::Allow,
                scope,
            },
            None => Decision::Deny {
                reason: "refused in the terminal".into(),
            }
            .into(),
        }
    }
}

fn reach(scope: Scope) -> &'static str {
    match scope {
        Scope::Once => "",
        Scope::Turn => ", for the rest of the turn",
        Scope::Task => ", for the rest of the task",
        Scope::Project => ", for the project",
    }
}

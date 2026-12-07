//! Answers cards in the terminal, or accepts them all with `--yes`. An answer
//! may cover the same request for the rest of the turn (`t`) or of the task
//! (`T`); `--grant` sets that reach for `--yes`.
use super::{paint, AMBER, DIM, RED};
use std::io::{BufRead, IsTerminal, Write};
use std::sync::Mutex;
use termorcharness::permissions::{Answer, Approver, Card, Decision, Scope};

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
        let mut header = paint(AMBER, &format!("  ● carte {} · {}", card.id, card.summary));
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
                paint(DIM, &format!("(accordée par --yes{})", reach(scope)))
            );
            return Answer {
                decision: Decision::Allow,
                scope,
            };
        }
        // The cards of `--workers` come from several threads: one question at a time.
        let _asking = ASKING.lock().unwrap_or_else(|p| p.into_inner());
        let choices = if card.groupable {
            "[o] oui · [t] pour ce tour · [T] pour la tâche · [N] non"
        } else {
            "[o] oui · [N] non"
        };
        print!("{header}\n  Autoriser ? {choices} ");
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
                reason: "refusé dans le terminal".into(),
            }
            .into(),
        }
    }
}

fn reach(scope: Scope) -> &'static str {
    match scope {
        Scope::Once => "",
        Scope::Turn => ", pour le reste du tour",
        Scope::Task => ", pour le reste de la tâche",
        Scope::Project => ", pour le projet",
    }
}

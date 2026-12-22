//! Answers cards in the terminal, or accepts them all with `--yes`. An answer
//! may cover the same request for the rest of the turn (`t`) or of the task
//! (`T`); `--grant` sets that reach for `--yes`.
use super::{paint, AMBER, DIM, RED};
use orcharness_kernel::permissions::{
    Answer, Approver, Card, CardPayload, Decision, Scope, Unanswered,
};
use std::io::{BufRead, IsTerminal, Write};
use std::sync::Mutex;

/// Why a card is refused when no terminal can answer it, for the model and the journal.
const NO_TERMINAL: &str =
    "card refused: no terminal to answer it (run again in a terminal, or with --yes)";

/// Why a card is refused when the terminal closed or failed before an answer.
const NO_ANSWER: &str = "card refused: the terminal gave no answer (closed input or read error)";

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
        self.answer(card).unwrap_or_else(|unanswered| {
            Decision::Deny {
                reason: unanswered.reason().into(),
            }
            .into()
        })
    }

    /// No terminal, a closed input or a read error is nobody's answer: refused all the same,
    /// but neither journaled nor remembered as a person's refusal.
    fn decide_answered(
        &self,
        card: &Card,
        _payload: CardPayload,
        _gone: Option<&dyn Fn() -> bool>,
    ) -> Result<Answer, Unanswered> {
        self.answer(card)
    }
}

impl Prompt {
    fn answer(&self, card: &Card) -> Result<Answer, Unanswered> {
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
            return Ok(Answer {
                decision: Decision::Allow,
                scope,
            });
        }
        // No terminal to answer in (a pipe, a script): refused at once, never left
        // waiting, as OpenCode refuses what would ask in a run without a prompt.
        if !std::io::stdin().is_terminal() {
            println!("{header} {}", paint(DIM, "(refused: no terminal)"));
            return Err(Unanswered::Unattended(NO_TERMINAL.into()));
        }
        // The cards of `--workers` come from several threads: one question at a time.
        let _asking = ASKING.lock().unwrap_or_else(|p| p.into_inner());
        // Docker on the host: the turn is the widest answer.
        let turn_at_most = card.input["allowForTurn"] == true;
        let choices = if card.groupable && turn_at_most {
            "[y] yes · [t] for this turn · [N] no"
        } else if card.groupable {
            "[y] yes · [t] for this turn · [T] for the task · [N] no"
        } else {
            "[y] yes · [N] no"
        };
        print!("{header}\n  Allow? {choices} ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        // EOF or a read error is nobody's answer: refused, fail closed.
        let scope = match std::io::stdin().lock().read_line(&mut line) {
            Ok(n) if n > 0 => match line.trim() {
                "o" | "O" | "oui" | "y" => Some(Scope::Once),
                "t" if card.groupable => Some(Scope::Turn),
                "T" if card.groupable && !turn_at_most => Some(Scope::Task),
                _ => None,
            },
            _ => {
                println!();
                return Err(Unanswered::Unattended(NO_ANSWER.into()));
            }
        };
        Ok(match scope {
            Some(scope) => Answer {
                decision: Decision::Allow,
                scope,
            },
            None => Decision::Deny {
                reason: "refused in the terminal".into(),
            }
            .into(),
        })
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

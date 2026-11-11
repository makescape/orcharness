//! Terminal output: colors, indentation, the live view of events and the
//! prompt that answers cards.
mod events;
mod prompt;

pub use events::Terminal;
pub use prompt::Prompt;

use std::io::IsTerminal;

pub const DIM: &str = "\x1b[2m";
pub const BOLD: &str = "\x1b[1m";
pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const AMBER: &str = "\x1b[33m";
pub const RESET: &str = "\x1b[0m";

pub fn paint(color: &str, text: &str) -> String {
    if std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        format!("{color}{text}{RESET}")
    } else {
        text.to_owned()
    }
}

pub fn indent(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let mut out: Vec<String> = lines
        .iter()
        .take(max_lines)
        .map(|l| format!("    {l}"))
        .collect();
    if lines.len() > max_lines {
        out.push(format!(
            "    … {} ligne(s) de plus",
            lines.len() - max_lines
        ));
    }
    out.join("\n")
}

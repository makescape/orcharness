//! The language of what orcli says: English by default, French on request
//! (`--lang fr`, or `ORCLI_LANG=fr`). Every text the user reads is written in both, side
//! by side where it is used: [`tr!`] for a fixed text, [`trf!`] for one with values.
//!
//! What the harness says (a refusal, a turn's error) comes as it wrote it.
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Fr,
}

/// Tests read the French texts they were written against; a test checks English with
/// [`with`]. Outside tests, English.
const DEFAULT: Lang = if cfg!(test) { Lang::Fr } else { Lang::En };

static LANG: AtomicU8 = AtomicU8::new(DEFAULT as u8);

#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

/// The language now.
pub fn lang() -> Lang {
    #[cfg(test)]
    if let Some(lang) = OVERRIDE.with(std::cell::Cell::get) {
        return lang;
    }
    match LANG.load(Ordering::Relaxed) {
        1 => Lang::Fr,
        _ => Lang::En,
    }
}

#[cfg(not(test))]
pub fn set(lang: Lang) {
    LANG.store(lang as u8, Ordering::Relaxed);
}

/// In a test, a change of language stays on its thread: the other tests, run alongside,
/// keep theirs.
#[cfg(test)]
pub fn set(lang: Lang) {
    OVERRIDE.with(|cell| cell.set(Some(lang)));
}

/// `en`, `fr`, and their regional spellings (`fr_FR`, `en-US`), whatever the case.
pub fn parse(text: &str) -> Option<Lang> {
    let code = text.trim().to_ascii_lowercase();
    let code = code.split(['_', '-', '.']).next().unwrap_or_default();
    match code {
        "en" => Some(Lang::En),
        "fr" => Some(Lang::Fr),
        _ => None,
    }
}

/// The language asked for: the option, else `ORCLI_LANG`, else English. An unknown
/// value of the environment is ignored; one of the option is the caller's error.
pub fn chosen(option: Option<Lang>, env: Option<&str>) -> Lang {
    option.or_else(|| env.and_then(parse)).unwrap_or(Lang::En)
}

/// Runs `test` in `lang` on this thread only.
#[cfg(test)]
pub fn with<T>(lang: Lang, test: impl FnOnce() -> T) -> T {
    let before = OVERRIDE.with(|cell| cell.replace(Some(lang)));
    let result = test();
    OVERRIDE.with(|cell| cell.set(before));
    result
}

/// A fixed text in English and French: `tr!("Quit", "Quitter")`.
#[macro_export]
macro_rules! tr {
    ($en:literal, $fr:literal $(,)?) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::En => $en,
            $crate::i18n::Lang::Fr => $fr,
        }
    };
}

/// A text with values, as `format!` writes it: `trf!("{n} files", "{n} fichiers")`.
#[macro_export]
macro_rules! trf {
    ($en:literal, $fr:literal $(, $arg:expr)* $(,)?) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::En => format!($en $(, $arg)*),
            $crate::i18n::Lang::Fr => format!($fr $(, $arg)*),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_unless_french_is_asked() {
        assert_eq!(chosen(None, None), Lang::En);
        assert_eq!(chosen(None, Some("klingon")), Lang::En);
        assert_eq!(chosen(None, Some("fr_FR.UTF-8")), Lang::Fr);
        assert_eq!(chosen(Some(Lang::En), Some("fr")), Lang::En);
        assert_eq!(parse("EN-us"), Some(Lang::En));
        assert_eq!(parse("de"), None);
    }

    #[test]
    fn a_text_follows_the_language_and_keeps_its_values() {
        let count = 3;
        assert_eq!(
            with(Lang::En, || trf!("{count} files", "{count} fichiers")),
            "3 files"
        );
        assert_eq!(
            with(Lang::Fr, || trf!("{count} files", "{count} fichiers")),
            "3 fichiers"
        );
        assert_eq!(with(Lang::En, || tr!("Quit", "Quitter")), "Quit");
        assert_eq!(with(Lang::Fr, || tr!("Quit", "Quitter")), "Quitter");
    }
}

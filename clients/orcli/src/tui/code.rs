//! Code in an answer: a fenced block on the code panel with its syntax highlighted (syntect,
//! the grammars `bat` uses, our own theme after Tokyo Night), and the labelled panels of a
//! step's input and of the details of a permission.
use super::find::{self, Matcher};
use super::markdown::MEASURE;
use super::theme::{self, FAINT, PANEL, TEXT};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::str::FromStr;
use std::sync::OnceLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::{
    Color as Rgba, FontStyle, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use unicode_width::UnicodeWidthChar;

/// The narrowest a code panel is, in columns of code.
const MIN_PANEL: usize = 24;

/// Columns of the conversation before a block's panel: those of the answer's prose.
const INDENT: usize = 3;

fn syntaxes() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// The hues of a syntax theme, one per kind of token.
struct Hues {
    plain: u32,
    comment: u32,
    keyword: u32,
    function: u32,
    string: u32,
    number: u32,
    operator: u32,
    bracket: u32,
    kind: u32,
    import: u32,
    parameter: u32,
    special: u32,
    regex: u32,
    key: u32,
}

/// The dark hues: the Tokyo Night palette (enkia, github.com/enkia/tokyo-night-vscode-theme,
/// MIT), as Grok's GrokNight highlights code; plain text is a neutral grey.
const NIGHT: Hues = Hues {
    plain: 0xB2B2B2,
    comment: 0x565F89,
    keyword: 0xBB9AF7,
    function: 0x7AA2F7,
    string: 0x9ECE6A,
    number: 0xFF9E64,
    operator: 0x89DDFF,
    bracket: 0x9ABDF5,
    kind: 0x0DB9D7,
    import: 0x7DCFFF,
    parameter: 0xE0AF68,
    special: 0xF7768E,
    regex: 0xB4F9F8,
    key: 0x73DACA,
};

/// The light hues: the same roles after Tokyo Night Light (enkia, MIT), dark enough to read
/// on the light code panel.
const DAY: Hues = Hues {
    plain: 0x343B58,
    comment: 0x6C6E75,
    keyword: 0x5A3E8E,
    function: 0x34548A,
    string: 0x385F0D,
    number: 0x965027,
    operator: 0x0F4B6E,
    bracket: 0x4C5A85,
    kind: 0x166775,
    import: 0x0F4B6E,
    parameter: 0x8F5E15,
    special: 0x8C4351,
    regex: 0x006C86,
    key: 0x33635C,
};

fn rgba(hex: u32) -> Rgba {
    Rgba {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
        a: 0xFF,
    }
}

/// A syntect theme of `hues`, by TextMate scopes. Where two rules match, syntect keeps the
/// more specific one, so `keyword.control.import` wins over `keyword`.
fn theme_of(name: &str, hues: &Hues) -> Theme {
    let rules: [(&str, u32); 16] = [
        ("comment, punctuation.definition.comment", hues.comment),
        (
            "keyword, storage.type, storage.modifier, keyword.operator.word, \
             keyword.operator.logical.python",
            hues.keyword,
        ),
        // A comparison reads as a keyword, as Grok highlights `==`.
        ("keyword.operator.comparison", hues.keyword),
        // What changes the flow (`return`, `raise`, `break`) in italic, as Tokyo Night's.
        ("keyword.control.flow, keyword.control.return", hues.keyword),
        (
            "keyword.operator, punctuation.separator, punctuation.accessor, \
             punctuation.terminator, punctuation.definition.string, constant.character.escape",
            hues.operator,
        ),
        (
            "punctuation.section, punctuation.definition.parameters, \
             punctuation.definition.arguments, meta.brace",
            hues.bracket,
        ),
        (
            "entity.name.function, variable.function, support.function, meta.function-call",
            hues.function,
        ),
        ("string, markup.raw", hues.string),
        (
            "constant.numeric, constant.language, constant.character, support.constant, \
             constant.other",
            hues.number,
        ),
        (
            "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, \
             entity.name.trait, entity.other.inherited-class, support.type, support.class, \
             support.function.builtin, storage.type.primitive",
            hues.kind,
        ),
        (
            "keyword.control.import, keyword.control.from, keyword.other.import, \
             keyword.other.use, meta.import keyword",
            hues.import,
        ),
        ("variable.parameter", hues.parameter),
        (
            "variable.language, entity.name.tag, markup.deleted, invalid",
            hues.special,
        ),
        ("string.regexp", hues.regex),
        (
            "meta.mapping.key string, support.type.property-name, meta.object-literal.key, \
             entity.other.attribute-name",
            hues.key,
        ),
        ("markup.heading, markup.inserted", hues.function),
    ];
    Theme {
        name: Some(name.to_owned()),
        author: None,
        settings: ThemeSettings {
            foreground: Some(rgba(hues.plain)),
            ..ThemeSettings::default()
        },
        scopes: rules
            .into_iter()
            .map(|(scopes, hue)| ThemeItem {
                scope: ScopeSelectors::from_str(scopes).expect("a valid scope selector"),
                style: StyleModifier {
                    foreground: Some(rgba(hue)),
                    background: None,
                    font_style: scopes
                        .starts_with("keyword.control.flow")
                        .then_some(FontStyle::ITALIC),
                },
            })
            .collect(),
    }
}

/// The syntax theme of the current palette.
fn highlighting() -> &'static Theme {
    static NIGHT_THEME: OnceLock<Theme> = OnceLock::new();
    static DAY_THEME: OnceLock<Theme> = OnceLock::new();
    match theme::current() {
        theme::Palette::Dark => NIGHT_THEME.get_or_init(|| theme_of("orcli night", &NIGHT)),
        theme::Palette::Light => DAY_THEME.get_or_init(|| theme_of("orcli day", &DAY)),
    }
}

/// The grammar of a fence's language, by its name or its usual extension; TypeScript and
/// JSX, which the default grammars lack, read as JavaScript.
fn syntax(language: &str) -> Option<&'static SyntaxReference> {
    let token = language.trim().to_ascii_lowercase();
    let token = match token.as_str() {
        "ts" | "tsx" | "typescript" | "jsx" | "mjs" | "cjs" => "js",
        "shell" | "zsh" | "console" | "ps1" | "powershell" | "pwsh" => "sh",
        "py3" => "py",
        "yml" => "yaml",
        "jsonc" => "json",
        other => other,
    };
    if token.is_empty() {
        return None;
    }
    syntaxes().find_syntax_by_token(token)
}

/// A piece of highlighted code: its text and its style (a colour, and italic for what
/// changes the flow). No background: the caller sets the one it draws on.
pub type Piece = (String, Style);

/// Each line of `code` as pieces: highlighted when its language is known, else in `plain`.
pub fn highlight(code: &[&str], language: &str, plain: Color) -> Vec<Vec<Piece>> {
    let plain = Style::new().fg(theme::color(plain));
    let Some(syntax) = syntax(language) else {
        return code
            .iter()
            .map(|line| vec![((*line).to_owned(), plain)])
            .collect();
    };
    let mut highlighter = HighlightLines::new(syntax, highlighting());
    code.iter()
        .map(|line| {
            let with_end = format!("{line}\n");
            match highlighter.highlight_line(&with_end, syntaxes()) {
                Ok(pieces) => pieces
                    .into_iter()
                    .map(|(style, text)| {
                        let colour = style.foreground;
                        let mut piece = Style::new().fg(Color::Rgb(colour.r, colour.g, colour.b));
                        if style.font_style.contains(FontStyle::ITALIC) {
                            piece = piece.add_modifier(Modifier::ITALIC);
                        }
                        (text.trim_end_matches('\n').to_owned(), piece)
                    })
                    .filter(|(text, _)| !text.is_empty())
                    .collect(),
                Err(_) => vec![((*line).to_owned(), plain)],
            }
        })
        .collect()
}

/// Columns of the indentation `line` opens with, a tab being four.
fn indentation(line: &str) -> usize {
    line.chars()
        .take_while(|ch| ch.is_whitespace())
        .map(|ch| if ch == '\t' { 4 } else { 1 })
        .sum()
}

/// `pieces` cut into rows `room` columns wide, each piece keeping its colour. A row a long
/// line wraps onto starts under the line's indentation (`hang` columns, kept apart so that
/// a search does not take them for the code's), when that leaves room for the code.
fn wrap_pieces(pieces: &[Piece], room: usize, hang: usize) -> Vec<(usize, Vec<Piece>)> {
    let room = room.max(1);
    let hang = if hang * 2 < room { hang } else { 0 };
    let mut rows = vec![(0, Vec::new())];
    let mut used = 0;
    for (text, colour) in pieces {
        let mut current = String::new();
        for ch in text.chars() {
            // A tab is drawn as four spaces.
            let (shown, width) = match ch {
                '\t' => ("    ".to_owned(), 4),
                _ => (ch.to_string(), ch.width().unwrap_or(0)),
            };
            if used + width > room && used > hang {
                if !current.is_empty() {
                    rows.last_mut()
                        .unwrap()
                        .1
                        .push((std::mem::take(&mut current), *colour));
                }
                rows.push((hang, Vec::new()));
                used = hang;
                // The spaces at a cut are the wrap's, not the code's.
                if shown == " " {
                    continue;
                }
            }
            current.push_str(&shown);
            used += width;
        }
        if !current.is_empty() {
            rows.last_mut().unwrap().1.push((current, *colour));
        }
    }
    rows
}

/// Each line of `code` highlighted by `language` (in `plain` when it is not known) and cut
/// into rows `room` columns wide, its pieces on `background` when there is one: for each
/// line, its rows, a row that wraps starting with the spaces of its indentation.
pub fn line_rows(
    code: &[&str],
    language: &str,
    plain: Color,
    room: usize,
    background: Option<Color>,
) -> Vec<Vec<Vec<Span<'static>>>> {
    hung_rows(code, language, plain, room, background)
        .into_iter()
        .map(|rows| rows.into_iter().map(|(_, spans)| spans).collect())
        .collect()
}

/// As [`line_rows`], each row with the number of its first spans that are the hang.
fn hung_rows(
    code: &[&str],
    language: &str,
    plain: Color,
    room: usize,
    background: Option<Color>,
) -> Vec<Vec<(usize, Vec<Span<'static>>)>> {
    let style = |piece: Style| match background {
        Some(background) => piece.bg(theme::color(background)),
        None => piece,
    };
    code.iter()
        .zip(highlight(code, language, plain))
        .map(|(raw, pieces)| {
            wrap_pieces(&pieces, room, indentation(raw))
                .into_iter()
                .map(|(hang, row)| {
                    let mut spans = Vec::new();
                    if hang > 0 {
                        spans.push(Span::styled(" ".repeat(hang), style(theme::fg(plain))));
                    }
                    spans.extend(
                        row.into_iter()
                            .map(|(text, colour)| Span::styled(text, style(colour))),
                    );
                    (usize::from(hang > 0), spans)
                })
                .collect()
        })
        .collect()
}

/// A row of a labelled panel: `indent` columns, its margins and `content` on the panel,
/// filled to `inner`.
fn panel_row(content: Vec<Span<'static>>, inner: usize, indent: usize) -> Line<'static> {
    let used: usize = content.iter().map(Span::width).sum();
    let mut spans = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(" ", theme::on_panel(TEXT)),
    ];
    spans.extend(content);
    spans.push(Span::styled(
        " ".repeat(inner.saturating_sub(used) + 1),
        theme::on_panel(TEXT),
    ));
    Line::from(spans)
}

/// A fenced block of an answer `width` columns wide, as Grok draws one: its code on the
/// panel colour without a frame or a label, from the indent across the reading column (or
/// further when a row of code is longer, never past the conversation). The footer that
/// names its language comes after it, drawn by the answer.
pub fn block(
    language: &str,
    code: &[&str],
    width: usize,
    lines: &mut Vec<Line<'static>>,
    mut search: Option<&mut Matcher<'_>>,
) {
    let room = width.saturating_sub(INDENT).max(1);
    let longest = code.iter().map(|row| columns(row)).max().unwrap_or(0);
    let inner = longest.max(MEASURE).min(room);
    let language = language.trim();
    for (raw, rows) in code
        .iter()
        .zip(hung_rows(code, language, TEXT, inner, Some(PANEL)))
    {
        let start = lines.len();
        let mut hangs = Vec::new();
        for (hang, row) in rows {
            let used: usize = row.iter().map(Span::width).sum();
            let mut spans = vec![Span::raw(" ".repeat(INDENT))];
            spans.extend(row);
            spans.push(Span::styled(
                " ".repeat(inner.saturating_sub(used)),
                theme::on_panel(TEXT),
            ));
            lines.push(Line::from(spans));
            hangs.push(hang);
        }
        if let Some(search) = search.as_deref_mut() {
            search.record(
                &raw.replace('\t', "    "),
                lines[start..]
                    .iter()
                    .zip(hangs)
                    .enumerate()
                    .flat_map(|(row, (line, hang))| {
                        // The indent, and the spaces a wrapped row hangs on, are not the code's.
                        let content = &line.spans[1 + hang..line.spans.len() - 1];
                        let column = INDENT
                            + line.spans[1..1 + hang]
                                .iter()
                                .map(Span::width)
                                .sum::<usize>();
                        find::pieces(content, start + row, column)
                    }),
            );
        }
    }
    // An empty block still shows where it is.
    if code.is_empty() {
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(INDENT)),
            Span::styled(" ".repeat(inner), theme::on_panel(TEXT)),
        ]));
    }
}

/// Columns `row` takes, a tab being four.
fn columns(row: &str) -> usize {
    row.chars()
        .map(|ch| match ch {
            '\t' => 4,
            other => other.width().unwrap_or(0),
        })
        .sum()
}

/// A panel `width` columns wide from `indent` on: `label` in its first row, then `code`
/// highlighted by `language` (in `plain` when it is not known), then a margin row.
pub fn panel(
    label: &str,
    language: &str,
    code: &[&str],
    width: usize,
    indent: usize,
    plain: Color,
    lines: &mut Vec<Line<'static>>,
) {
    // The indent, then one column of margin on each side of the code. The panel is as
    // wide as its longest row (a tab is four columns), at least MIN_PANEL, and never
    // wider than the conversation: a short block is not a wide box.
    let room = width.saturating_sub(indent + 2).max(1);
    let longest = code
        .iter()
        .map(|row| columns(row))
        .chain([label.chars().count(), MIN_PANEL])
        .max()
        .unwrap_or(0);
    let inner = longest.min(room).max(1);
    lines.push(panel_row(
        vec![Span::styled(label.to_owned(), theme::on_panel(FAINT))],
        inner,
        indent,
    ));
    for rows in line_rows(code, language, plain, inner, Some(PANEL)) {
        for row in rows {
            lines.push(panel_row(row, inner, indent));
        }
    }
    lines.push(panel_row(Vec::new(), inner, indent));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn a_rust_block_is_highlighted_on_the_panel_without_a_frame() {
        let mut lines = Vec::new();
        block(
            "rust",
            &["fn main() {", "    println!(\"Hello\");", "}"],
            40,
            &mut lines,
            None,
        );
        // The three rows of code, no label and no margin row: the footer that names the
        // language is the answer's.
        assert_eq!(lines.len(), 3);
        assert!(text(&lines[0]).starts_with("   fn main() {"));
        // Across the conversation from the indent (narrower than the reading column here).
        for line in &lines {
            assert_eq!(line.width(), 40);
            assert!(line.spans[1..]
                .iter()
                .all(|span| span.style.bg == Some(PANEL)));
        }
        // `fn` and the string are coloured apart from the plain text.
        let fn_colour = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "fn")
            .unwrap()
            .style
            .fg;
        assert!(fn_colour.is_some_and(|colour| colour != TEXT));
        let quoted = lines[1]
            .spans
            .iter()
            .find(|span| span.content.contains("Hello"))
            .unwrap();
        assert_ne!(quoted.style.fg, fn_colour);
        // On a wide screen, the panel spans the reading column, not the whole width.
        let mut wide = Vec::new();
        block("rust", &["fn main() {}"], 300, &mut wide, None);
        assert_eq!(wide[0].width(), INDENT + MEASURE);
    }

    #[test]
    fn an_unknown_language_is_plain_and_long_rows_wrap_under_their_indentation() {
        let mut lines = Vec::new();
        block("", &["abcdefghij"], 9, &mut lines, None);
        // 6 columns of code a row: `abcdef`, `ghij`.
        assert_eq!(text(&lines[0]).trim(), "abcdef");
        assert_eq!(text(&lines[1]).trim(), "ghij");
        assert!(lines[0]
            .spans
            .iter()
            .any(|span| span.style.fg == Some(TEXT)));
        assert!(syntax("tsx").is_some() && syntax("klingon").is_none());
        // A long row of indented code goes on under its indentation, not at the edge.
        let mut lines = Vec::new();
        block("", &["    raise ValueError"], 17, &mut lines, None);
        assert_eq!(text(&lines[0]), "       raise Valu");
        assert_eq!(text(&lines[1]).trim_end(), "       eError");
    }

    /// The style `piece` is highlighted in, on a line of `language`.
    fn styled(line: &str, language: &str, piece: &str) -> Style {
        highlight(&[line], language, TEXT)[0]
            .iter()
            .find(|(text, _)| text.trim() == piece)
            .unwrap_or_else(|| panic!("{piece} in {line}"))
            .1
    }

    /// The colour `piece` is highlighted in, on a line of `language`.
    fn hue(line: &str, language: &str, piece: &str) -> Color {
        styled(line, language, piece).fg.unwrap()
    }

    #[test]
    fn code_is_highlighted_in_tokyo_night_hues_and_their_light_counterparts() {
        let rgb = |hex: u32| Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        let line = "def div(a, b): return \"x\" + 1";
        assert_eq!(hue(line, "python", "def"), rgb(0xBB9AF7));
        assert_eq!(hue(line, "python", "div"), rgb(0x7AA2F7));
        assert_eq!(hue(line, "python", "x"), rgb(0x9ECE6A));
        assert_eq!(hue(line, "python", "1"), rgb(0xFF9E64));
        assert_eq!(hue(line, "python", "+"), rgb(0x89DDFF));
        assert_eq!(
            hue("from os import path", "python", "import"),
            rgb(0x7DCFFF)
        );
        assert_eq!(hue("let x: String = y;", "rust", "String"), rgb(0x0DB9D7));
        // As Grok's: a comparison is a keyword, and what changes the flow is italic.
        assert_eq!(hue("if b == 0:", "python", "=="), rgb(0xBB9AF7));
        for (line, word) in [
            ("    raise ValueError", "raise"),
            ("    return a", "return"),
        ] {
            let style = styled(line, "python", word);
            assert_eq!(style.fg, Some(rgb(0xBB9AF7)), "{word}");
            assert!(style.add_modifier.contains(Modifier::ITALIC), "{word}");
        }
        assert!(!styled(line, "python", "def")
            .add_modifier
            .contains(Modifier::ITALIC));
        theme::with(theme::Palette::Light, || {
            assert_eq!(hue(line, "python", "def"), rgb(0x5A3E8E));
            assert_eq!(hue(line, "python", "x"), rgb(0x385F0D));
        });
    }

    #[test]
    fn a_block_sits_on_the_code_panel_in_both_palettes() {
        theme::with(theme::Palette::Light, || {
            let mut lines = Vec::new();
            block("rust", &["fn main() {}"], 40, &mut lines, None);
            assert!(lines[0].spans[1..]
                .iter()
                .all(|span| span.style.bg == Some(theme::color(PANEL))));
        });
    }
}

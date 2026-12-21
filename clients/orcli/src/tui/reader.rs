//! A message of the conversation opened whole, as Grok's reader: a modal over the whole
//! screen with the message alone in it, searched with `/`, its long lines wrapped or not
//! (`w`), its Markdown drawn or shown as written (`r`), and Enter to quote it in the draft.
use super::keymap::{Action as KeyAction, Keys};
use super::markdown::{self, MEASURE};
use super::modal::{self, Hint};
use super::paste;
use super::theme::{self, FAINT, HINT, MUTED, STRONG, TEXT};
use super::wrap::{truncate, width, wrap};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthChar;

/// Columns a row is drawn to when long lines are not wrapped: what is longer is cut there.
const UNWRAPPED: usize = 1_000;
/// Columns between the frame and the text, as Grok's reader.
const MARGIN: usize = 2;

/// What the reader holds: an answer and a plan are Markdown, a message plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A message the user sent: plain text.
    User,
    /// An answer of the model: Markdown.
    Answer,
    /// A plan the model proposed: Markdown.
    Plan,
}

#[derive(Debug, Default)]
pub struct Search {
    pub query: String,
    /// The query is being typed: the keys go to it.
    pub typing: bool,
    pub selected: usize,
    /// The selected match is brought into view at the next frame.
    seek: bool,
    /// Matches found at the last frame.
    pub total: usize,
}

#[derive(Debug)]
pub struct Reader {
    pub kind: Kind,
    /// The message as it was written (Markdown for an answer).
    pub text: String,
    /// Rows scrolled off the top, and columns off the left when lines are not wrapped.
    pub scroll: usize,
    pub column: usize,
    pub wrap: bool,
    pub raw: bool,
    pub search: Option<Search>,
    /// Rows the last frame showed: what a page key scrolls.
    page: usize,
}

/// What a key did to the reader.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    /// Enter: the message goes into the draft as a quote.
    Quote,
}

/// `text` as a Markdown quote: each line after `> ` (an empty one `>`), then an empty line
/// for what the user adds under it.
pub fn quote(text: &str) -> String {
    let mut quoted: String = text
        .trim_end()
        .lines()
        .map(|line| match line.trim_end() {
            "" => ">\n".to_owned(),
            line => format!("> {line}\n"),
        })
        .collect();
    quoted.push('\n');
    quoted
}

impl Reader {
    pub fn new(kind: Kind, text: String) -> Self {
        Self {
            kind,
            text,
            scroll: 0,
            column: 0,
            wrap: true,
            raw: false,
            search: None,
            page: 1,
        }
    }

    /// The text drawn `room` columns wide: Markdown read as the conversation reads it or the
    /// text as written. With wrapping off, each line is cut at the edge.
    pub fn lines(&self, room: usize) -> Vec<Line<'static>> {
        let room = match self.wrap {
            true => room.max(8),
            false => UNWRAPPED,
        };
        if self.kind != Kind::User && !self.raw {
            let mut lines = Vec::new();
            markdown::answer_with_find(&self.text, room + 1, &mut lines, None, &mut Vec::new());
            // Two columns in from the frame, as Grok's reader: the answer's indent less one.
            for line in &mut lines {
                if let Some(first) = line.spans.first_mut() {
                    if let Some(rest) = first.content.strip_prefix(' ') {
                        first.content = rest.to_owned().into();
                    }
                }
            }
            return lines;
        }
        let column = room.saturating_sub(MARGIN).max(1);
        let (style, column) = match self.kind {
            Kind::User => (theme::fg(STRONG), column.min(MEASURE)),
            _ => (theme::fg(TEXT), column),
        };
        self.text
            .trim_end()
            .split('\n')
            .flat_map(|line| match self.wrap {
                true => wrap(line, column),
                false => vec![line.trim_end_matches('\r').replace('\t', "    ")],
            })
            .map(|line| Line::styled(format!("{}{line}", " ".repeat(MARGIN)), style))
            .collect()
    }

    pub fn key(&mut self, action: Option<KeyAction>, key: KeyEvent) -> Outcome {
        use KeyAction::*;
        if let Some(search) = self.search.as_mut().filter(|search| search.typing) {
            // AltGr reaches a Windows console as Ctrl+Alt: what it types is text.
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL) && !paste::altgr(&key);
            match (action, key.code) {
                (Some(Cancel), _) => self.search = None,
                (Some(Submit), _) => {
                    search.selected += 1;
                    search.seek = true;
                }
                (Some(Backspace), _) if search.query.is_empty() => self.search = None,
                (Some(Backspace), _) => {
                    search.query.pop();
                    (search.selected, search.seek) = (0, true);
                }
                (_, KeyCode::Char(ch)) if !ctrl => {
                    search.query.push(ch);
                    (search.selected, search.seek) = (0, true);
                }
                _ => {}
            }
            return Outcome::Stay;
        }
        let page = self.page.max(1);
        match action {
            Some(Cancel) if self.search.is_some() => self.search = None,
            Some(Cancel) => return Outcome::Close,
            Some(Submit) => return Outcome::Quote,
            Some(ReaderSearch) => {
                let search = self.search.get_or_insert_with(Search::default);
                (search.typing, search.seek) = (true, true);
            }
            Some(ReaderWrap) => {
                self.wrap = !self.wrap;
                self.column = 0;
            }
            Some(ReaderRaw) => self.raw = !self.raw,
            Some(Up | ScrollUp) => self.scroll = self.scroll.saturating_sub(1),
            // `End` leaves the scroll at its most until a frame brings it back within the
            // text: two keys before a frame must not run past it.
            Some(Down | ScrollDown) => self.scroll = self.scroll.saturating_add(1),
            Some(PageUp) => self.scroll = self.scroll.saturating_sub(page),
            Some(PageDown) => self.scroll = self.scroll.saturating_add(page),
            Some(Home) => self.scroll = 0,
            Some(End) => self.scroll = usize::MAX,
            Some(Left) if !self.wrap => self.column = self.column.saturating_sub(8),
            Some(Right) if !self.wrap => self.column = self.column.saturating_add(8),
            _ => {}
        }
        Outcome::Stay
    }

    /// Scrolls by `rows`, up or down (the wheel).
    pub fn wheel(&mut self, up: bool, rows: usize) {
        self.scroll = match up {
            true => self.scroll.saturating_sub(rows),
            false => self.scroll.saturating_add(rows),
        };
    }
}

/// Where `query` is in `lines`, case ignored: `(row, columns)` for each match, in order.
/// A match does not run from one row to the next.
fn matches(lines: &[Line], query: &str) -> Vec<(usize, std::ops::Range<usize>)> {
    let fold = |ch: char| ch.to_lowercase().next().unwrap_or(ch);
    let needle: Vec<char> = query.chars().map(fold).collect();
    let mut found = Vec::new();
    if needle.is_empty() {
        return found;
    }
    for (row, line) in lines.iter().enumerate() {
        let mut cells = Vec::new();
        let mut column = 0;
        for span in &line.spans {
            for ch in span.content.chars() {
                let wide = ch.width().unwrap_or(0);
                cells.push((fold(ch), column, wide));
                column += wide;
            }
        }
        let mut at = 0;
        while at + needle.len() <= cells.len() {
            let here = &cells[at..at + needle.len()];
            if here.iter().zip(&needle).all(|(cell, ch)| cell.0 == *ch) {
                let last = here[here.len() - 1];
                found.push((row, here[0].1..last.1 + last.2));
                at += needle.len();
            } else {
                at += 1;
            }
        }
    }
    found
}

/// The reader over `area`, as Grok's: a modal as large as it, the message on the canvas,
/// the search on its last row while there is one.
pub fn draw(frame: &mut Frame, area: Rect, reader: &mut Reader) {
    let opened = modal::open_reader(frame, area);
    // The text from the frame's inside: its lines carry their own two columns of margin.
    let body = Rect {
        width: opened.inner.width.saturating_sub(1),
        ..opened.inner
    };
    let searching = reader.search.is_some();
    let text_area = Rect {
        y: body.y + 1,
        height: body.height.saturating_sub(1 + 2 * u16::from(searching)),
        ..body
    };
    if text_area.height == 0 || text_area.width == 0 {
        return;
    }
    let lines = reader.lines(usize::from(text_area.width));
    let shown = usize::from(text_area.height);
    let most = lines.len().saturating_sub(shown);
    let hits = reader
        .search
        .as_ref()
        .map(|search| matches(&lines, &search.query))
        .unwrap_or_default();
    if let Some(search) = reader.search.as_mut() {
        search.total = hits.len();
        if !hits.is_empty() {
            search.selected %= hits.len();
            if std::mem::take(&mut search.seek) {
                let (row, columns) = &hits[search.selected];
                if *row < reader.scroll || *row >= reader.scroll + shown {
                    reader.scroll = row.saturating_sub(shown / 3);
                }
                if !reader.wrap {
                    let room = usize::from(text_area.width);
                    if columns.start < reader.column || columns.end > reader.column + room {
                        reader.column = columns.start.saturating_sub(room / 3);
                    }
                }
            }
        }
    }
    reader.scroll = reader.scroll.min(most);
    reader.page = shown.saturating_sub(1).max(1);
    let (scroll, column) = (reader.scroll, reader.column);
    frame.render_widget(
        Paragraph::new(lines).scroll((
            u16::try_from(scroll).unwrap_or(u16::MAX),
            u16::try_from(column).unwrap_or(u16::MAX),
        )),
        text_area,
    );
    let buffer = frame.buffer_mut();
    let selected = reader.search.as_ref().map_or(0, |search| search.selected);
    for (index, (row, columns)) in hits.iter().enumerate() {
        if !(scroll..scroll + shown).contains(row) {
            continue;
        }
        let style = match index == selected {
            true => theme::selected(),
            false => Style::new()
                .fg(theme::color(TEXT))
                .bg(theme::color(theme::SELECTION)),
        };
        let y = text_area.y + (row - scroll) as u16;
        for x in columns.clone() {
            let Some(x) = x
                .checked_sub(column)
                .filter(|x| *x < usize::from(text_area.width))
            else {
                continue;
            };
            buffer[(text_area.x + x as u16, y)].set_style(style);
        }
    }
    let Some(search) = &reader.search else {
        return;
    };
    // `/ query   2 of 5` on the last row, under a rule.
    let row = Rect {
        x: body.x + MARGIN as u16,
        y: body.bottom().saturating_sub(1),
        width: body.width.saturating_sub(MARGIN as u16),
        height: 1,
    };
    modal::rule(frame, &opened, row.y.saturating_sub(1));
    let count = match (search.query.is_empty(), search.total) {
        (true, _) => String::new(),
        (false, 0) => tr!("no match", "aucun résultat").to_owned(),
        (false, total) => {
            let at = search.selected + 1;
            trf!("{at} of {total}", "{at} sur {total}")
        }
    };
    let room = usize::from(row.width).saturating_sub(width(&count) + 4);
    let (field, style) = match search.query.is_empty() {
        true => (
            tr!("search this message…", "chercher dans ce message…").to_owned(),
            FAINT,
        ),
        false => (truncate(&search.query, room), STRONG),
    };
    let field_width = width(&field).min(room);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("/ ", theme::on_canvas(HINT)),
            Span::styled(field, theme::on_canvas(style)),
        ])),
        row,
    );
    frame.render_widget(
        Paragraph::new(Line::styled(count, theme::on_canvas(MUTED)).right_aligned()),
        row,
    );
    if search.typing {
        let typed = match search.query.is_empty() {
            true => 0,
            false => field_width,
        };
        frame.set_cursor_position(Position::new(row.x + 2 + typed as u16, row.y));
    }
}

/// The reader's keys for the footer, as Grok's: `Esc:close  │  Enter:quote  │  /:search  │
/// w:wrap  │  r:raw` (the footer adds the arrows); while a search is typed, how to go
/// through it and end it.
pub fn hints(reader: &Reader, keys: &Keys) -> Vec<Hint> {
    let typing = reader.search.as_ref().is_some_and(|search| search.typing);
    let actions: Vec<(KeyAction, &str)> = match typing {
        true => vec![
            (KeyAction::Submit, tr!("next match", "résultat suivant")),
            (KeyAction::Cancel, tr!("end search", "fin de la recherche")),
        ],
        false => vec![
            (KeyAction::Cancel, tr!("close", "fermer")),
            (KeyAction::Submit, tr!("quote", "citer")),
            (KeyAction::ReaderSearch, tr!("search", "chercher")),
            (
                KeyAction::ReaderWrap,
                match reader.wrap {
                    true => tr!("no wrap", "sans repli"),
                    false => tr!("wrap", "replier"),
                },
            ),
            (
                KeyAction::ReaderRaw,
                match reader.raw {
                    true => tr!("rendered", "rendu"),
                    false => tr!("raw", "brut"),
                },
            ),
        ],
    };
    modal::bound(keys, &actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(reader: &mut Reader, keys: &Keys, code: KeyCode) -> Outcome {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        reader.key(
            keys.action_in(super::super::keymap::Scope::Reader, key),
            key,
        )
    }

    #[test]
    fn end_then_down_before_a_frame_stays_at_the_end() {
        let keys = Keys::new(&Default::default());
        let mut reader = Reader::new(Kind::User, "a\nb\nc".into());
        press(&mut reader, &keys, KeyCode::End);
        press(&mut reader, &keys, KeyCode::Down);
        press(&mut reader, &keys, KeyCode::PageDown);
        assert_eq!(reader.scroll, usize::MAX);
        // The next frame brings it back to the last page.
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 8)).unwrap();
        terminal
            .draw(|frame| draw(frame, frame.area(), &mut reader))
            .unwrap();
        assert!(reader.scroll < 3, "{}", reader.scroll);
    }

    #[test]
    fn altgr_types_in_the_search_on_windows() {
        let keys = Keys::new(&Default::default());
        let mut reader = Reader::new(Kind::User, "a@b".into());
        press(&mut reader, &keys, KeyCode::Char('/'));
        let altgr = KeyEvent::new(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        reader.key(
            keys.action_in(super::super::keymap::Scope::Reader, altgr),
            altgr,
        );
        let query = &reader.search.as_ref().unwrap().query;
        // Only a Windows console sends AltGr as Ctrl+Alt; elsewhere it stays a chord.
        assert_eq!(query.as_str(), if cfg!(windows) { "@" } else { "" });
    }

    #[test]
    fn a_quote_marks_each_line_and_leaves_a_line_for_the_reply() {
        assert_eq!(quote("un\n\ndeux  \n"), "> un\n>\n> deux\n\n");
    }

    #[test]
    fn the_search_types_moves_and_ends_and_the_keys_toggle_the_view() {
        let keys = Keys::new(&Default::default());
        let mut reader = Reader::new(Kind::Answer, "Un **mot**, puis un autre mot.".into());
        assert_eq!(press(&mut reader, &keys, KeyCode::Char('/')), Outcome::Stay);
        for ch in "MOT".chars() {
            press(&mut reader, &keys, KeyCode::Char(ch));
        }
        let search = reader.search.as_ref().unwrap();
        assert!(search.typing && search.query == "MOT");
        let found = matches(&reader.lines(60), &search.query);
        assert_eq!(found.len(), 2, "{found:?}");
        // The bold word is found as drawn, its marks gone.
        assert_eq!(found[0], (0, 5..8));
        press(&mut reader, &keys, KeyCode::Enter);
        assert_eq!(reader.search.as_ref().unwrap().selected, 1);
        // Esc ends the search first, then closes.
        assert_eq!(press(&mut reader, &keys, KeyCode::Esc), Outcome::Stay);
        assert!(reader.search.is_none());
        press(&mut reader, &keys, KeyCode::Char('r'));
        assert!(reader.raw);
        assert!(reader.lines(60)[0].spans[0].content.contains("**mot**"));
        press(&mut reader, &keys, KeyCode::Char('w'));
        assert!(!reader.wrap);
        assert_eq!(press(&mut reader, &keys, KeyCode::Enter), Outcome::Quote);
        assert_eq!(press(&mut reader, &keys, KeyCode::Esc), Outcome::Close);
    }
}

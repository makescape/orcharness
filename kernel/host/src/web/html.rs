//! A text projection of HTML, with no resource loading.
use html5ever::tokenizer::{
    states::RawKind, BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer,
};
use reqwest::Url;
use std::cell::RefCell;

struct Page<'a> {
    base: &'a Url,
    state: RefCell<Text>,
}

struct Text {
    text: String,
    remaining: usize,
    truncated: bool,
    separator: Option<char>,
    hidden: bool,
    link: Option<Url>,
}

impl Text {
    fn push(&mut self, text: &str) {
        for c in text.chars() {
            if c.is_whitespace() {
                if self.separator.is_none() {
                    self.separator = Some(' ');
                }
                continue;
            }
            if let Some(separator) = self.separator.take().filter(|_| !self.text.is_empty()) {
                self.character(separator);
            }
            self.character(c);
        }
    }

    fn character(&mut self, c: char) {
        if self.remaining == 0 {
            self.truncated = true;
        } else {
            self.text.push(c);
            self.remaining -= 1;
        }
    }
}

impl TokenSink for Page<'_> {
    type Handle = ();

    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        use TokenSinkResult::{Continue, RawData};
        let mut state = self.state.borrow_mut();
        if state.truncated {
            return Continue;
        }
        match token {
            Token::CharacterTokens(text) if !state.hidden => state.push(&text),
            Token::TagToken(tag) => {
                let name = tag.name.as_ref();
                if matches!(name, "script" | "style") {
                    state.hidden = tag.kind == TagKind::StartTag;
                    if state.hidden {
                        return RawData(if name == "script" {
                            RawKind::ScriptData
                        } else {
                            RawKind::Rawtext
                        });
                    }
                }
                if matches!(name, "title" | "textarea") && tag.kind == TagKind::StartTag {
                    return RawData(RawKind::Rcdata);
                }
                if matches!(
                    name,
                    "p" | "div"
                        | "section"
                        | "article"
                        | "li"
                        | "br"
                        | "hr"
                        | "tr"
                        | "head"
                        | "title"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                ) {
                    state.separator = Some('\n');
                }
                if name == "a" {
                    if let Some(link) = state.link.take() {
                        state.push(&format!(" <{link}> "));
                    }
                    if tag.kind == TagKind::StartTag {
                        state.link = tag
                            .attrs
                            .iter()
                            .find(|attr| attr.name.local.as_ref() == "href")
                            .and_then(|attr| self.base.join(attr.value.as_ref()).ok())
                            .filter(|url| matches!(url.scheme(), "http" | "https" | "mailto"));
                    }
                }
            }
            Token::EOFToken => {
                if let Some(link) = state.link.take() {
                    state.push(&format!(" <{link}>"));
                }
            }
            _ => {}
        }
        Continue
    }
}

pub(super) async fn readable(body: &str, base: &Url, max_chars: usize) -> (String, bool) {
    let sink = Page {
        base,
        state: RefCell::new(Text {
            text: String::new(),
            remaining: max_chars,
            truncated: false,
            separator: None,
            hidden: false,
            link: None,
        }),
    };
    let tokenizer = Tokenizer::new(sink, Default::default());
    let input = BufferQueue::default();
    let mut remaining = body;
    // Give the enclosing deadline a chance to fire even when parsing a
    // pathological tag with many attributes.
    while !remaining.is_empty() && !tokenizer.sink.state.borrow().truncated {
        let end = remaining.floor_char_boundary(4096.min(remaining.len()));
        let (chunk, rest) = remaining.split_at(end);
        input.push_back(chunk.into());
        let _ = tokenizer.feed(&input);
        remaining = rest;
        tokio::task::yield_now().await;
    }
    tokenizer.end();
    let state = tokenizer.sink.state.into_inner();
    (state.text, state.truncated)
}

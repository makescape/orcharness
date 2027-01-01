//! Host operations belong to the kernel cell that actually ran them. The journal
//! sequence identifies a request even when a provider recycles its tool IDs.
use super::*;

#[derive(Debug, PartialEq)]
pub(super) struct Branch {
    pub(super) titled: bool,
    request: u64,
    started_ms: Option<u64>,
    end: Option<u64>,
    calls: Vec<Call>,
}

#[derive(Debug, PartialEq)]
struct Call {
    seq: u64,
    method: String,
    host: Option<String>,
    /// The server and the tool of an MCP call; none from a Kernel that does not tell them live.
    tool: Option<String>,
    ok: Option<bool>,
    number: Option<u64>,
}

impl Branch {
    pub(super) fn new(entry: &Value, titled: bool) -> Option<Box<Self>> {
        Some(Box::new(Self {
            titled,
            request: entry["seq"].as_u64()?,
            started_ms: entry["tsMs"].as_u64(),
            end: None,
            calls: Vec::new(),
        }))
    }

    pub(super) fn finish(&mut self, entry: &Value, took: &mut Option<Duration>) {
        self.end = entry["seq"].as_u64();
        // On replay the call and result are parsed in the same frame.
        if let (Some(start), Some(end)) = (self.started_ms, entry["tsMs"].as_u64()) {
            *took = end.checked_sub(start).map(Duration::from_millis);
        }
    }

    fn observe(&mut self, seq: u64, payload: &Value, result: bool) -> bool {
        if self.end.is_some_and(|end| seq >= end) {
            return false;
        }
        let Some(method) = payload["method"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        }) else {
            return false;
        };
        let at = self.calls.partition_point(|call| call.seq < seq);
        if result {
            // Calls run serially inside a cell. Never complete an earlier call
            // merely because it has the same method as an orphan result.
            let Some(call) = self.calls[..at].last_mut() else {
                return false;
            };
            if call.method != method || call.ok.is_some() {
                return false;
            }
            call.number = match method {
                "web.fetch" => payload["summary"]["status"].as_u64(),
                "web.search" => payload["summary"]["count"].as_u64(),
                _ => None,
            };
            // A completed fetch can still return an HTTP error page.
            let http_error = method == "web.fetch" && matches!(call.number, Some(400..=599));
            call.ok = payload["ok"].as_bool().map(|ok| ok && !http_error);
        } else {
            if self.calls.get(at).is_some_and(|call| call.seq == seq) {
                return false;
            }
            // The live feed carries an origin. In a saved journal discard any
            // credentials, path, query and fragment before retaining a label.
            let host = payload["params"]["url"]
                .as_str()
                .filter(|url| {
                    method == "web.fetch"
                        && (url.starts_with("https://") || url.starts_with("http://"))
                })
                .map(host_of)
                .filter(|host| {
                    !host.is_empty()
                        && host.len() <= 260
                        && host
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".:-[]".contains(&b))
                })
                .map(str::to_owned);
            let name = |key: &str| {
                let name = payload["params"][key].as_str()?;
                let plain = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
                ((1..=64).contains(&name.len()) && name.bytes().all(plain)).then_some(name)
            };
            let tool = (method == "mcp.call")
                .then(|| Some(format!("{} · {}", name("server")?, name("tool")?)))
                .flatten();
            self.calls.insert(
                at,
                Call {
                    seq,
                    method: method.to_owned(),
                    host,
                    tool,
                    ok: None,
                    number: None,
                },
            );
        }
        true
    }
}

impl Tool {
    pub(super) fn branch(&self) -> Option<&Branch> {
        self.cell.as_deref().filter(|b| !b.calls.is_empty())
    }
}

impl Transcript {
    pub(crate) fn has_cells(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item, Item::Tool(tool) if tool.cell.is_some()))
    }

    pub(crate) fn restore_subtools(&mut self, events: &Value) {
        let mut ordered: Vec<_> = events.as_array().into_iter().flatten().collect();
        ordered.sort_unstable_by_key(|event| event["seq"].as_u64());
        let live = self.active_cell.take();
        for event in ordered {
            self.cell_activity(event);
        }
        // A live request may already have started after this snapshot.
        self.active_cell = self.active_cell.max(live);
    }

    /// The caller already checked the task. Unmatched events never become
    /// free-standing steps, even if a truncated journal starts mid-cell.
    pub(crate) fn cell_activity(&mut self, event: &Value) {
        let Some(seq) = event["seq"].as_u64() else {
            return;
        };
        let payload = &event["payload"];
        let result = match event["kind"].as_str() {
            Some("kernel.exec") => {
                self.active_cell = payload["requestSeq"].as_u64().and_then(|request| {
                    let id = payload["toolId"].as_str()?;
                    let at = self.items.iter().rposition(|item| matches!(item, Item::Tool(tool)
                        if tool.id == id && tool.cell.as_ref().is_some_and(|cell| cell.request == request)))?;
                    Some((seq, at))
                });
                return;
            }
            Some("host.call") => false,
            Some("host.result") => true,
            _ => return,
        };
        let Some((started, at)) = self.active_cell else {
            return;
        };
        if seq <= started {
            return;
        }
        let Some(Item::Tool(tool)) = self.items.get_mut(at) else {
            return;
        };
        if tool
            .cell
            .as_mut()
            .is_some_and(|branch| branch.observe(seq, payload, result))
        {
            self.forget_lines(at);
        }
    }
}

pub(super) fn guide(indent: usize, last: bool) -> Span<'static> {
    let edge = if last { "└─ " } else { "├─ " };
    Span::styled(format!("{}{edge}", " ".repeat(indent)), theme::fg(FAINT))
}

impl Branch {
    pub(super) fn hidden(&self) -> usize {
        if self.calls.len() > 4 {
            self.calls.len() - 3
        } else {
            0
        }
    }

    pub(super) fn folded_rows(&self) -> usize {
        let hidden = self.hidden();
        self.calls.len() - hidden + usize::from(hidden > 0)
    }

    pub(super) fn summary(&self, open: bool) -> String {
        let n = self.calls.len();
        let count = if n == 1 {
            tr!("1 call", "1 appel").to_owned()
        } else {
            trf!("{n} calls", "{n} appels")
        };
        let arrow = if open { "▾" } else { "›" };
        format!("{count} {arrow}")
    }

    pub(super) fn rows(
        &self,
        indent: usize,
        running: bool,
        look: &Look,
        lines: &mut Vec<Line<'static>>,
    ) {
        let n = self.calls.len();
        let hidden = if look.open { 0 } else { self.hidden() };
        if hidden > 0 {
            let failed = self.calls[..hidden]
                .iter()
                .filter(|call| call.ok == Some(false))
                .count();
            let mut row = vec![
                guide(indent, false),
                Span::styled(
                    trf!("… {hidden} earlier calls", "… {hidden} appels précédents"),
                    theme::fg(HINT),
                ),
            ];
            if failed > 0 {
                row.push(Span::styled(
                    trf!(" · {failed} failed", " · {failed} en échec"),
                    theme::fg(RED),
                ));
            }
            lines.push(fit(row, look.width));
        }
        for (i, call) in self.calls.iter().enumerate().skip(hidden) {
            let (mark, color) = match call.ok {
                Some(true) => ("✓ ", GREEN),
                Some(false) => ("✗ ", RED),
                None if running => ("● ", VIOLET),
                None => ("○ ", HINT),
            };
            let name = match call.method.as_str() {
                "web.search" => tr!("Web search", "Recherche web"),
                "web.fetch" => tr!("Fetch", "Lecture web"),
                "fs.write" => tr!("Write file", "Écriture de fichier"),
                "search.grep" => tr!("Search files", "Recherche de texte"),
                "command.once" | "command.docker" => tr!("Command", "Commande"),
                "skill.load" => tr!("Load skill", "Chargement de compétence"),
                "mcp.call" => (call.tool.as_deref()).unwrap_or(tr!("MCP tool", "Outil MCP")),
                method => method,
            };
            let detail = match (call.method.as_str(), call.number) {
                ("web.fetch", Some(status)) => format!("HTTP {status}"),
                ("web.search", Some(1)) => tr!("1 result", "1 résultat").to_owned(),
                ("web.search", Some(n)) => trf!("{n} results", "{n} résultats"),
                _ if call.ok == Some(false) => tr!("failed", "échec").to_owned(),
                _ if call.ok.is_none() && !running => tr!("no result", "sans résultat").to_owned(),
                _ => String::new(),
            };
            let mut row = vec![
                guide(indent, i + 1 == n),
                Span::styled(mark, theme::fg(color)),
                Span::styled(name.to_owned(), theme::fg(MUTED)),
            ];
            if let Some(host) = &call.host {
                row.push(Span::styled(format!(" {host}"), theme::fg(LINK)));
            }
            if !detail.is_empty() {
                let color = if call.ok == Some(false) { RED } else { HINT };
                row.push(Span::styled(format!(" · {detail}"), theme::fg(color)));
            }
            lines.push(fit(row, look.width));
        }
    }
}

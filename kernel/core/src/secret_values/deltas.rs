//! Masking the text a model streams (`EngineStep::Delta`) before the window shows it.
//! A delta is a few characters: a secret almost always comes split across several, so
//! each stream (text, reasoning) keeps back its end while it may still be the start of
//! one, and masks what it lets through as the journal would ([`sanitize_all`]: known
//! formats and the task's known values, their ranges merged, in one pass).
//!
//! At each delta, per stream:
//! 1. The ranges [`sanitize_all`] would replace are found in the whole buffer (what is
//!    kept of the stream, then the delta). A range found is masked, whatever comes next.
//! 2. The cut: what [`ready_end`] holds back for the values (a form that may still be
//!    growing at the end), then, for the formats, the run of token characters before it,
//!    moved back over a `Bearer ` ([`redact::token_start`]), at most
//!    [`FORMAT_HOLD_BYTES`] before what the values let go.
//! 3. What lies before the cut is shown, each range as one mask. A range that crosses
//!    the cut is masked to its end at once: the cut never moves back over a match, so
//!    a chain of overlapping matches cannot keep the stream waiting.
//! 4. What was shown stays in the buffer as context, never shown again, so that a range
//!    that reaches into it and goes further (an overlapping value, a token or a private
//!    key still growing) extends the last mask instead of starting clear text. Context
//!    older than [`DeltaMasker::context_bytes`] is dropped: the buffer stays bounded.
//!
//! 5. A stream is scanned only when its next scan is due ([`MIN_SCAN_INTERVAL`],
//!    [`SCAN_DUTY`]); a delta that comes before only joins the buffer, scanned with the
//!    next due delta or at the flush: nothing is ever shown unscanned. A flush always
//!    scans, at once, and its scan is charged like any other: the next ordinary scan
//!    waits for it, even across the end of a preview.
//!
//! The cost of one scan is that of [`sanitize_all`] over the buffer (linear in its
//! length times the matches found at each place, as `record` pays once on the committed
//! message), plus the search for a form that may still be growing at its end
//! ([`ready_end`]: for each of the last bytes of the buffer, as many as the longest form
//! has, when that byte may start a form, a binary search among the sorted forms, each
//! step a string comparison, then a prefix check; as cell output pays per chunk). The buffer is bounded after a scan ([`DeltaMasker::bound`]), and grows between
//! two scans only by what arrives meanwhile; the scheduling keeps the time spent in
//! ordinary scans to about a tenth of the wall time, whatever the registry and the
//! stream, plus one forced scan per flush (once per engine step that is not a delta or a
//! usage report).
//!
//! What waits goes at the next delta of its stream that is due, or at
//! [`DeltaMasker::finish`]: a delta that comes just before the due time waits for the one
//! after it, so the delay is not bounded by the interval when deltas are sparse.
use super::{sanitize_ranges, stream::ready_end, SecretValues};
use crate::engine::DeltaKind;
use orcharness_kernel_store::redact;
use std::time::{Duration, Instant};

/// The longest end a stream keeps back for a token of a known format, and the context it
/// keeps behind what it showed: longer than the tokens the redaction knows (an Anthropic
/// key is about 110 bytes, a JWT after `Bearer ` a few hundred), short enough that a long
/// run without a space or punctuation outside a token (a hash, base64) still moves. Like
/// `TAIL_BYTES` for cell output (`harness/host.rs`).
pub const FORMAT_HOLD_BYTES: usize = 1024;

/// The shortest time between two scans of a stream: the window still updates 25 times a
/// second, and a model that streams one character per delta costs one scan per 40 ms, not
/// one per character.
pub const MIN_SCAN_INTERVAL: Duration = Duration::from_millis(40);

/// After a scan that took `t`, the next waits at least `SCAN_DUTY × t`: scanning takes at
/// most one part in `SCAN_DUTY + 1` (a tenth) of the wall time, however slow one scan is
/// (a registry whose values overlap, a long buffer). What it costs instead is latency.
pub const SCAN_DUTY: u32 = 9;

/// Where the masker reads the time: the system clock in a turn, a fake one in tests.
pub trait Clock {
    /// Current monotonic time used when deciding whether to flush delayed text.
    fn now(&self) -> Instant;
}

/// The system's monotonic clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The two streams of a turn's deltas.
#[derive(Debug, Default)]
pub struct DeltaMasker {
    /// Text (0) and reasoning (1).
    streams: [Stream; 2],
    /// Counts the deltas pushed, both streams together: the order of a flush.
    arrivals: u64,
}

#[derive(Debug, Default)]
struct Stream {
    /// Context already shown, then what waits.
    buffer: String,
    /// How much of `buffer` is already shown, in clear or under a mask.
    shown: usize,
    /// What was shown last is a mask that ends at `shown`: a range that starts there or
    /// before extends it, without a second mask.
    masking: bool,
    /// When the next scan is due; `None`: at the next delta.
    due: Option<Instant>,
    /// Where each delta not wholly shown yet ends in `buffer`, with its rank among all
    /// the deltas pushed ([`DeltaMasker::arrivals`]): the first is the delta that brought
    /// the oldest byte still waiting. One entry per delta since the last scan showed it.
    marks: std::collections::VecDeque<(usize, u64)>,
    #[cfg(test)]
    scans: usize,
}

fn index(kind: DeltaKind) -> usize {
    match kind {
        DeltaKind::Text => 0,
        DeltaKind::Reasoning => 1,
    }
}

impl DeltaMasker {
    /// What of `chunk` (of the stream `kind`) may be shown now, masked; empty when it all
    /// waits, or when the stream's next scan is not due yet.
    pub fn push(
        &mut self,
        values: Option<&SecretValues>,
        kind: DeltaKind,
        chunk: &str,
        clock: &dyn Clock,
    ) -> String {
        let stream = &mut self.streams[index(kind)];
        stream.buffer.push_str(chunk);
        self.arrivals += 1;
        stream.marks.push_back((stream.buffer.len(), self.arrivals));
        let start = clock.now();
        if stream.due.is_some_and(|due| start < due) {
            return String::new();
        }
        let cut = hold_cut(values, &stream.buffer).max(stream.shown);
        let out = stream.show(values, cut);
        stream.trim(values);
        stream.due = Some(later(stream.due, next_due(start, clock.now())));
        out
    }

    /// The context a stream keeps behind what it showed: what a range that reaches into
    /// it may need, the longest form of a value less one byte, or a token of a known
    /// format of [`FORMAT_HOLD_BYTES`].
    pub fn context_bytes(values: Option<&SecretValues>) -> usize {
        let longest = values.map_or(0, SecretValues::longest);
        longest.saturating_sub(1).max(FORMAT_HOLD_BYTES)
    }

    /// What a stream's buffer holds at most after a scan: the context (and up to 3 bytes
    /// more, to keep a character whole), then what may wait after it: the values' hold, up
    /// to about twice their longest form, and the format hold.
    pub fn bound(values: Option<&SecretValues>) -> usize {
        let longest = values.map_or(0, SecretValues::longest);
        Self::context_bytes(values) + 3 + FORMAT_HOLD_BYTES + 2 * longest
    }

    /// Whether neither stream holds any text, context included (their timing aside).
    pub fn is_empty(&self) -> bool {
        self.streams.iter().all(|s| s.buffer.is_empty())
    }

    /// What still waits in `kind`, scanned whatever is due, masked, and the stream started
    /// afresh: the end of a preview. Empty when nothing waited. The scan is charged like
    /// any other: the next ordinary one waits for it, and a fast flush never brings forward
    /// the time a slow scan set ([`later`]). A flush itself never waits, so the duty bound
    /// holds for ordinary scans, plus one forced scan per flush.
    pub fn finish_stream(
        &mut self,
        values: Option<&SecretValues>,
        kind: DeltaKind,
        clock: &dyn Clock,
    ) -> String {
        let stream = &mut self.streams[index(kind)];
        let due = stream.due;
        if stream.shown >= stream.buffer.len() {
            *stream = Stream {
                due,
                ..Stream::default()
            };
            return String::new();
        }
        let start = clock.now();
        let end_at = stream.buffer.len();
        let out = stream.show(values, end_at);
        #[cfg(test)]
        let scans = stream.scans;
        *stream = Stream {
            due: Some(later(due, next_due(start, clock.now()))),
            #[cfg(test)]
            scans,
            ..Stream::default()
        };
        out
    }

    /// [`Self::finish_stream`] for both streams, the one that started to wait first
    /// first: what came first is shown first, as when nothing was held.
    pub fn finish(
        &mut self,
        values: Option<&SecretValues>,
        clock: &dyn Clock,
    ) -> Vec<(DeltaKind, String)> {
        let mut kinds = [DeltaKind::Text, DeltaKind::Reasoning];
        kinds.sort_by_key(|kind| self.streams[index(*kind)].waiting().unwrap_or(u64::MAX));
        kinds
            .into_iter()
            .map(|kind| (kind, self.finish_stream(values, kind, clock)))
            .filter(|(_, text)| !text.is_empty())
            .collect()
    }

    #[cfg(test)]
    fn buffered(&self, kind: DeltaKind) -> usize {
        self.streams[index(kind)].buffer.len()
    }

    #[cfg(test)]
    fn scans(&self, kind: DeltaKind) -> usize {
        self.streams[index(kind)].scans
    }

    #[cfg(test)]
    fn due(&self, kind: DeltaKind) -> Option<Instant> {
        self.streams[index(kind)].due
    }
}

impl Stream {
    /// Drops the context older than [`DeltaMasker::context_bytes`], and the memory a large
    /// delta left behind.
    fn trim(&mut self, values: Option<&SecretValues>) {
        let keep = DeltaMasker::context_bytes(values);
        let drop = floor_boundary(&self.buffer, self.shown.saturating_sub(keep));
        self.buffer.drain(..drop);
        self.shown -= drop;
        // The deltas wholly shown are forgotten, the others follow the buffer.
        while self
            .marks
            .front()
            .is_some_and(|(end, _)| *end <= self.shown + drop)
        {
            self.marks.pop_front();
        }
        for (end, _) in &mut self.marks {
            *end -= drop;
        }
        let bound = DeltaMasker::bound(values);
        if self.buffer.capacity() > 2 * bound.max(self.buffer.len()) {
            self.buffer.shrink_to(bound.max(self.buffer.len()));
        }
    }

    /// The rank of the delta that brought the oldest byte not shown yet, if one waits.
    fn waiting(&self) -> Option<u64> {
        self.marks
            .iter()
            .find(|(end, _)| *end > self.shown)
            .map(|(_, rank)| *rank)
    }

    /// Shows the buffer from `shown` up to `cut`, each range found as one mask; a range
    /// that crosses `cut` is masked to its end, so `shown` may pass `cut`.
    fn show(&mut self, values: Option<&SecretValues>, cut: usize) -> String {
        #[cfg(test)]
        {
            self.scans += 1;
        }
        let registries: Vec<&SecretValues> = values.into_iter().collect();
        let (ranges, _, _) = sanitize_ranges(&registries, &self.buffer);
        let mut out = String::new();
        let mut at = self.shown;
        for range in ranges {
            if range.end <= at {
                continue;
            }
            if self.masking && range.start <= at {
                // Reaches into the last mask: that mask goes on, silently.
                at = range.end;
                continue;
            }
            // A range that starts where the shown text ends needs nothing before it: it
            // is masked at once, even past the cut, the rest waits.
            if range.start >= cut && range.start > at {
                break;
            }
            if range.start > at {
                out.push_str(&self.buffer[at..range.start]);
            }
            // `range.start < at` only past a bound: what was shown stays shown.
            out.push_str(redact::REDACTED);
            self.masking = true;
            at = range.end;
        }
        if at < cut {
            out.push_str(&self.buffer[at..cut]);
            self.masking = false;
            at = cut;
        }
        self.shown = at;
        out
    }
}

/// Where what `buffer` may show ends, ranges aside: before a form of a value that may
/// still be growing, and before a token of a known format that may still be, within
/// [`FORMAT_HOLD_BYTES`] of that.
fn hold_cut(values: Option<&SecretValues>, buffer: &str) -> usize {
    let limit = values.map_or(buffer.len(), |values| ready_end(values, buffer));
    let bound = ceil_boundary(buffer, limit.saturating_sub(FORMAT_HOLD_BYTES));
    redact::token_start(buffer, limit).max(bound).min(limit)
}

/// The later of the time a stream's next scan was already due and the one a new scan
/// gives it: a fast scan, or a fast flush, never brings forward what a slow one set.
fn later(due: Option<Instant>, new: Instant) -> Instant {
    due.map_or(new, |due| due.max(new))
}

/// When the scan after one that ran from `start` to `end` is due.
fn next_due(start: Instant, end: Instant) -> Instant {
    let took = end.saturating_duration_since(start);
    end + MIN_SCAN_INTERVAL.max(took * SCAN_DUTY)
}

/// The smallest char boundary of `text` at or after `at`.
fn ceil_boundary(text: &str, at: usize) -> usize {
    (at..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len())
}

/// The largest char boundary of `text` at or before `at`.
fn floor_boundary(text: &str, at: usize) -> usize {
    (0..=at.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_values::{sanitize_all, Form};
    use orcharness_kernel_store::redact::REDACTED;

    const VALUE: &str = "Zx9-s3cr3t-Value-0123";
    /// A token of a known format (`sk-ant-` and 16 or more token characters), fake.
    const TOKEN: &str = "sk-ant-api03-FAKEfakeFAKEfake0000";

    fn registry(value: &str) -> SecretValues {
        SecretValues::new(&[(".env".into(), vec![value.into()])])
    }

    fn values() -> SecretValues {
        registry(VALUE)
    }

    /// A clock under which every delta is due: each scan takes no time, and the next
    /// delta comes an hour later.
    #[derive(Default)]
    struct Every(std::cell::Cell<u64>);

    impl Clock for Every {
        fn now(&self) -> Instant {
            let calls = self.0.get();
            self.0.set(calls + 1);
            base() + Duration::from_secs(3600 * (calls / 2))
        }
    }

    /// A clock that never moves: after the first delta, none is due until the flush.
    struct Frozen;

    impl Clock for Frozen {
        fn now(&self) -> Instant {
            base()
        }
    }

    /// Times read in order: what a slow scan looks like.
    struct Script(std::cell::RefCell<std::collections::VecDeque<Instant>>);

    impl Clock for Script {
        fn now(&self) -> Instant {
            self.0.borrow_mut().pop_front().expect("a time left")
        }
    }

    fn base() -> Instant {
        static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *BASE.get_or_init(Instant::now)
    }

    /// `push`, due whatever came before.
    fn due_push(
        masker: &mut DeltaMasker,
        values: Option<&SecretValues>,
        kind: DeltaKind,
        chunk: &str,
    ) -> String {
        thread_local!(static EVERY: Every = Every::default());
        EVERY.with(|every| masker.push(values, kind, chunk, every))
    }

    fn shown_under(values: Option<&SecretValues>, chunks: &[&str], clock: &dyn Clock) -> String {
        let mut masker = DeltaMasker::default();
        let mut out = String::new();
        for chunk in chunks {
            out.push_str(&masker.push(values, DeltaKind::Text, chunk, clock));
        }
        for (kind, text) in masker.finish(values, &Every::default()) {
            assert_eq!(kind, DeltaKind::Text);
            out.push_str(&text);
        }
        assert!(masker.is_empty());
        out
    }

    /// What the window would show of `chunks`, all of the stream `kind`, flushed at the
    /// end, every delta scanned.
    fn shown(values: Option<&SecretValues>, chunks: &[&str]) -> String {
        shown_under(values, chunks, &Every::default())
    }

    fn chars(text: &str) -> Vec<String> {
        text.chars().map(String::from).collect()
    }

    fn by_char(values: Option<&SecretValues>, text: &str) -> String {
        let pieces = chars(text);
        let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
        shown(values, &pieces)
    }

    fn every_split(text: &str) -> impl Iterator<Item = (&str, &str)> {
        (0..=text.len())
            .filter(|at| text.is_char_boundary(*at))
            .map(|at| text.split_at(at))
    }

    /// What the journal would make of the whole text.
    fn whole(values: Option<&SecretValues>, text: &str) -> String {
        let registries: Vec<&SecretValues> = values.into_iter().collect();
        sanitize_all(&registries, text).text
    }

    /// Every cut in two and one character per delta show what the journal would, whether
    /// every delta is scanned or none until the flush.
    fn assert_as_whole(values: Option<&SecretValues>, text: &str) {
        let expected = whole(values, text);
        let pieces = chars(text);
        let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
        for clock in [&Every::default() as &dyn Clock, &Frozen] {
            for (a, b) in every_split(text) {
                let out = shown_under(values, &[a, b], clock);
                assert_eq!(out, expected, "cut at {}", a.len());
            }
            let out = shown_under(values, &pieces, clock);
            assert_eq!(out, expected, "one character per delta");
        }
    }

    #[test]
    fn a_value_split_anywhere_shows_what_the_journal_would() {
        let values = values();
        let reversed: String = VALUE.chars().rev().collect();
        let hex: String = VALUE.bytes().map(|b| format!("{b:02x}")).collect();
        for text in [
            format!("La clé est {VALUE}."),
            VALUE.to_owned(),
            format!("({VALUE}) et {VALUE}"),
            format!("xx{VALUE}yy fin"),
            format!("début {reversed} milieu {hex}, fin"),
        ] {
            assert!(whole(Some(&values), &text).contains(REDACTED));
            assert_as_whole(Some(&values), &text);
        }
    }

    /// A value with a space: the end held back for a format falls inside it.
    #[test]
    fn a_value_with_a_space_is_masked_whole() {
        let values = registry("open sesame-Zq7-42");
        assert_as_whole(Some(&values), "dis open sesame-Zq7-42 puis");
    }

    /// Overlapping matches chain: the stream goes on under one mask, and never waits
    /// for the whole of it (the cut does not move back over a match).
    #[test]
    fn overlapping_repeats_of_a_value_are_one_mask_and_do_not_stall() {
        let values = registry("AbAbAbAb");
        let text = format!("x {} y", "Ab".repeat(50));
        assert_eq!(whole(Some(&values), &text), format!("x {REDACTED} y"));
        assert_as_whole(Some(&values), &text);
        // As it comes, the mask is shown long before the stream ends.
        let mut masker = DeltaMasker::default();
        let mut out = String::new();
        for _ in 0..10 {
            out.push_str(&due_push(&mut masker, Some(&values), DeltaKind::Text, "Ab"));
        }
        assert_eq!(out, REDACTED);
    }

    #[test]
    fn a_value_overlapping_a_format_token_is_masked_as_the_journal_would() {
        // The value starts inside the token and goes past it.
        let values = registry("FAKEfake0000 and-more-Zq7");
        let text = format!("clé {TOKEN} and-more-Zq7 fin");
        assert_as_whole(Some(&values), &text);
        assert_eq!(whole(Some(&values), &text), format!("clé {REDACTED} fin"));
    }

    #[test]
    fn a_known_format_split_anywhere_is_redacted() {
        let bearer = "Bearer FAKEfakeFAKEfakeFAKEfake01";
        for (token, values) in [(TOKEN, None), (bearer, None), (TOKEN, Some(values()))] {
            for text in [
                format!("export KEY={token}\nsuite"),
                token.to_owned(),
                format!("a ({token}), b"),
                format!("collé-{token}"),
            ] {
                assert!(whole(values.as_ref(), &text).contains(REDACTED));
                assert_as_whole(values.as_ref(), &text);
            }
        }
    }

    #[test]
    fn a_url_password_split_anywhere_is_redacted() {
        let text = "remote https://u:long%21password@host/x (push)";
        assert_eq!(
            whole(None, text),
            format!("remote https://u:{REDACTED}@host/x (push)")
        );
        assert_as_whole(None, text);
    }

    /// Up to the bound, counted from the start of the run that holds the token.
    #[test]
    fn a_token_glued_to_a_run_is_redacted_up_to_the_bound() {
        let glue = "a".repeat(FORMAT_HOLD_BYTES - TOKEN.len());
        let text = format!("x {glue}{TOKEN} y");
        assert_eq!(by_char(None, &text), redact::redact(&text));
    }

    /// The review's case: a token of 1,024 bytes ending in `Bearer`, then ` abc`, which
    /// moves the hold back over the `Bearer`: the token is already a range, masked whole.
    #[test]
    fn a_token_ending_in_bearer_then_a_short_body_is_redacted() {
        let token = format!("sk-ant-{}Bearer", "F".repeat(FORMAT_HOLD_BYTES - 13));
        assert_eq!(token.len(), FORMAT_HOLD_BYTES);
        let text = format!("x {token} abc");
        assert_eq!(whole(None, &text), format!("x {REDACTED} abc"));
        assert_eq!(
            shown(None, &[&format!("x {token}"), " abc"]),
            format!("x {REDACTED} abc")
        );
        assert_eq!(by_char(None, &text), format!("x {REDACTED} abc"));
    }

    /// A private-key header and one unpadded body line in one delta, then the end: masked
    /// whole, as the journal masks a key cut off.
    #[test]
    fn a_private_key_cut_off_in_one_delta_is_masked_whole() {
        let pem = "voici\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAfakefakefake";
        assert_eq!(whole(None, pem), format!("voici\n{REDACTED}"));
        assert_eq!(shown(None, &[pem]), format!("voici\n{REDACTED}"));
        // Split anywhere, the body never shows; the header may show in part, when it was
        // let through before it was a private key's.
        for (a, b) in every_split(pem) {
            let out = shown(None, &[a, b]);
            assert!(!out.contains("MIIE"), "cut at {}: {out}", a.len());
        }
        assert!(!by_char(None, pem).contains("MIIE"));
    }

    /// Body lines stream after the header: masked while the header is within the context
    /// a stream keeps ([`DeltaMasker::context_bytes`]); past it, the next lines show.
    #[test]
    fn a_private_key_streamed_line_by_line_is_masked_while_its_header_is_in_context() {
        let header = "-----BEGIN RSA PRIVATE KEY-----\n";
        let line = format!("{}\n", "M".repeat(63));
        let mut masker = DeltaMasker::default();
        let mut out = due_push(&mut masker, None, DeltaKind::Text, header);
        for _ in 0..10 {
            out.push_str(&due_push(&mut masker, None, DeltaKind::Text, &line));
        }
        assert_eq!(out, REDACTED, "ten lines after the header: one mask");
        for _ in 0..20 {
            out.push_str(&due_push(&mut masker, None, DeltaKind::Text, &line));
        }
        assert!(
            out.contains("MMMM"),
            "not promised: past the context, a line shows"
        );
    }

    /// Not promised, and shown here as it is: a token longer than the context a stream
    /// keeps loses its prefix from the buffer, and its last bytes show.
    #[test]
    fn a_token_longer_than_the_context_shows_its_end() {
        let token = format!("sk-ant-{}", "F".repeat(2 * FORMAT_HOLD_BYTES));
        let text = format!("x {token} y");
        let out = by_char(None, &text);
        assert!(
            out.starts_with(&format!("x {REDACTED}")),
            "its start is masked"
        );
        assert!(out.ends_with("FF y"), "its end shows");
        // In one delta it is redacted, as in the journal.
        assert_eq!(shown(None, &[&text]), format!("x {REDACTED} y"));
    }

    #[test]
    fn text_without_a_secret_comes_out_byte_identical() {
        let text = "Voici le plan : lire `src/main.rs`, puis écrire 3 tests.\n\
                    - étape 1 — 🚀 ok\n\tfin_du_mot. Bearer court sk-learn ghp_x AKIA";
        let values = values();
        for values in [None, Some(&values)] {
            assert_eq!(whole(values, text), text);
            assert_as_whole(values, text);
        }
    }

    /// What waits is bounded: a long run of token characters is shown as it comes, less
    /// the last `FORMAT_HOLD_BYTES` bytes; text ending outside a token waits for nothing.
    #[test]
    fn what_waits_is_bounded() {
        let mut masker = DeltaMasker::default();
        let mut out = String::new();
        let run = "f".repeat(3 * FORMAT_HOLD_BYTES);
        for piece in chars(&run) {
            out.push_str(&due_push(&mut masker, None, DeltaKind::Text, &piece));
        }
        assert_eq!(out.len(), 2 * FORMAT_HOLD_BYTES);
        assert_eq!(
            due_push(&mut masker, None, DeltaKind::Text, " "),
            format!("{} ", &run[..FORMAT_HOLD_BYTES])
        );
        assert_eq!(
            due_push(&mut masker, None, DeltaKind::Text, "Fini, "),
            "Fini, "
        );
        assert_eq!(due_push(&mut masker, None, DeltaKind::Text, "presque"), "");
        assert_eq!(
            masker.finish(None, &Every::default()),
            [(DeltaKind::Text, "presque".to_owned())]
        );
    }

    /// The buffer of a stream stays under its stated bound however long the stream, so
    /// the work of a delta does not grow with it: here a value whose matches overlap,
    /// repeated, the case that once kept the whole stream waiting.
    #[test]
    fn the_buffer_stays_bounded_over_a_long_stream() {
        for (values, piece) in [
            (registry("AbAbAbAb"), "Ab"),
            (values(), "f"),
            (values(), "Zx9-s3cr3t-Value-0123 "),
        ] {
            let bound = DeltaMasker::bound(Some(&values)) + piece.len();
            let mut masker = DeltaMasker::default();
            for _ in 0..20_000 {
                let out = due_push(&mut masker, Some(&values), DeltaKind::Text, piece);
                assert!(!out.contains("AbAbAbAb") && !out.contains(VALUE));
                assert!(masker.buffered(DeltaKind::Text) <= bound, "{piece:?}");
            }
        }
    }

    /// Each stream keeps its own end: a value whose two halves come one in the text and
    /// one in the reasoning is two harmless pieces, each shown in its own stream.
    #[test]
    fn text_and_reasoning_never_mix() {
        let values = values();
        let mut masker = DeltaMasker::default();
        let half = VALUE.len() / 2;
        let mut push = |kind, text: &str| due_push(&mut masker, Some(&values), kind, text);
        assert_eq!(
            push(DeltaKind::Text, &format!("t {}", &VALUE[..half])),
            "t "
        );
        assert_eq!(push(DeltaKind::Reasoning, "r "), "r ");
        assert_eq!(push(DeltaKind::Reasoning, &VALUE[half..]), "");
        // The text's value goes on and ends: masked, the reasoning's end untouched.
        assert_eq!(
            push(DeltaKind::Text, &format!("{} fin", &VALUE[half..])),
            format!("{REDACTED} ")
        );
        assert_eq!(
            masker.finish(Some(&values), &Every::default()),
            // The reasoning's end came before the text's `fin`.
            [
                (DeltaKind::Reasoning, VALUE[half..].to_owned()),
                (DeltaKind::Text, "fin".to_owned()),
            ]
        );
        assert!(masker.finish(Some(&values), &Every::default()).is_empty());
    }

    /// At the end what waits goes, masked: a value or a token complete at the very end
    /// of the stream is masked, a start that turned out to be nothing is shown, and the
    /// next preview starts afresh (a mask ended by `finish` is not extended).
    #[test]
    fn the_end_is_flushed_masked() {
        let values = values();
        let mut masker = DeltaMasker::default();
        let reasoning = format!("x {VALUE}");
        assert_eq!(
            due_push(&mut masker, Some(&values), DeltaKind::Reasoning, &reasoning),
            "x "
        );
        assert_eq!(
            due_push(
                &mut masker,
                Some(&values),
                DeltaKind::Text,
                &format!("y {TOKEN}")
            ),
            "y "
        );
        assert_eq!(
            masker.finish(Some(&values), &Every::default()),
            // The reasoning started to wait first.
            [
                (DeltaKind::Reasoning, REDACTED.to_owned()),
                (DeltaKind::Text, REDACTED.to_owned()),
            ]
        );
        assert!(masker.is_empty());
        assert_eq!(shown(Some(&values), &["fin Zx9-s3"]), "fin Zx9-s3");
        assert_eq!(
            due_push(
                &mut masker,
                Some(&values),
                DeltaKind::Text,
                &format!("{VALUE} ")
            ),
            format!("{REDACTED} ")
        );
    }
    /// A character of four bytes before a long run: the context keeps it whole, within
    /// the 3 bytes the bound allows for that; a large delta leaves no large allocation.
    #[test]
    fn the_bound_holds_across_utf8_and_memory_is_given_back() {
        let mut masker = DeltaMasker::default();
        due_push(&mut masker, None, DeltaKind::Text, "🚀");
        for _ in 0..2047 {
            due_push(&mut masker, None, DeltaKind::Text, "f");
        }
        assert!(masker.buffered(DeltaKind::Text) <= DeltaMasker::bound(None));
        let big = format!("{} ", "word ".repeat(200_000));
        due_push(&mut masker, None, DeltaKind::Text, &big);
        let stream = &masker.streams[0];
        assert!(stream.buffer.len() <= DeltaMasker::bound(None));
        assert!(stream.buffer.capacity() <= 2 * DeltaMasker::bound(None));
    }

    /// Inside one interval only the first delta is scanned; the others wait unscanned and
    /// all of it goes, masked, at the flush.
    #[test]
    fn deltas_inside_one_interval_make_one_scan_and_the_flush_scans_the_rest() {
        let values = values();
        let mut masker = DeltaMasker::default();
        let text = format!("début {VALUE} et {TOKEN} fin");
        let mut out = String::new();
        for piece in chars(&text) {
            out.push_str(&masker.push(Some(&values), DeltaKind::Text, &piece, &Frozen));
        }
        assert_eq!(
            masker.scans(DeltaKind::Text),
            1,
            "only the first delta was due"
        );
        assert_eq!(
            out, "",
            "the first delta, `d`, waits as the start of a word"
        );
        for (_, text) in masker.finish(Some(&values), &Every::default()) {
            out.push_str(&text);
        }
        assert_eq!(out, format!("début {REDACTED} et {REDACTED} fin"));
    }

    /// A slow scan pushes the next one out by the duty factor, a fast one by the interval.
    #[test]
    fn a_slow_scan_moves_the_next_one_out_by_the_duty_factor() {
        let t0 = base() + Duration::from_secs(7200);
        let slow = Duration::from_millis(100);
        let times = [t0, t0 + slow, t0 + slow, t0 + 2 * slow];
        let clock = Script(std::cell::RefCell::new(times.into_iter().collect()));
        let mut masker = DeltaMasker::default();
        masker.push(None, DeltaKind::Text, "a ", &clock);
        assert_eq!(
            masker.due(DeltaKind::Text),
            Some(t0 + slow + slow * SCAN_DUTY)
        );
        // Read before it is due: not scanned, the time is read once.
        assert_eq!(masker.push(None, DeltaKind::Text, "b ", &clock), "");
        assert_eq!(masker.scans(DeltaKind::Text), 1);
        let fast = Script(std::cell::RefCell::new(
            [t0 + slow * 20, t0 + slow * 20].into_iter().collect(),
        ));
        assert_eq!(masker.push(None, DeltaKind::Text, "c ", &fast), "b c ");
        assert_eq!(
            masker.due(DeltaKind::Text),
            Some(t0 + slow * 20 + MIN_SCAN_INTERVAL)
        );
    }
    /// A slow flush is charged: the ordinary scans after it wait the duty factor, even
    /// though the flush ended the preview.
    #[test]
    fn a_slow_flush_delays_the_next_ordinary_scan() {
        let t0 = base() + Duration::from_secs(10_800);
        let ms = Duration::from_millis;
        let slow = ms(100);
        let times = [
            t0,
            t0,
            t0 + ms(1),
            t0 + ms(2),
            t0 + ms(2) + slow,
            t0 + ms(500),
        ];
        let clock = Script(std::cell::RefCell::new(times.into_iter().collect()));
        let mut masker = DeltaMasker::default();
        assert_eq!(masker.push(None, DeltaKind::Text, "a ", &clock), "a ");
        assert_eq!(masker.push(None, DeltaKind::Text, "b", &clock), "");
        let flushed = masker.finish(None, &clock);
        assert_eq!(flushed, [(DeltaKind::Text, "b".to_owned())]);
        assert_eq!(
            masker.due(DeltaKind::Text),
            Some(t0 + ms(2) + slow + slow * SCAN_DUTY)
        );
        let scans = masker.scans(DeltaKind::Text);
        // 500 ms later, before the charged due time: not scanned.
        assert_eq!(masker.push(None, DeltaKind::Text, "c ", &clock), "");
        assert_eq!(masker.scans(DeltaKind::Text), scans);
    }

    /// A fast flush after a slow scan keeps the later due time: flushing a word left
    /// pending never buys the next scan back.
    #[test]
    fn a_fast_flush_keeps_the_due_time_of_a_slow_scan() {
        let t0 = base() + Duration::from_secs(14_400);
        let ms = Duration::from_millis;
        let slow = ms(100);
        // The scan of "a b" takes 100 ms and leaves "b" waiting; the flush takes 1 ms.
        let times = [t0, t0 + slow, t0 + slow + ms(5), t0 + slow + ms(6)];
        let clock = Script(std::cell::RefCell::new(times.into_iter().collect()));
        let mut masker = DeltaMasker::default();
        assert_eq!(masker.push(None, DeltaKind::Text, "a b", &clock), "a ");
        let due = t0 + slow + slow * SCAN_DUTY;
        assert_eq!(masker.due(DeltaKind::Text), Some(due));
        assert_eq!(
            masker.finish(None, &clock),
            [(DeltaKind::Text, "b".to_owned())]
        );
        assert_eq!(masker.due(DeltaKind::Text), Some(due));
    }

    /// Both streams waiting at a flush go in the order they started to wait.
    #[test]
    fn a_flush_shows_the_stream_that_waited_first_first() {
        let mut masker = DeltaMasker::default();
        assert_eq!(
            masker.push(None, DeltaKind::Reasoning, "thinking", &Frozen),
            ""
        );
        assert_eq!(masker.push(None, DeltaKind::Text, "answer", &Frozen), "");
        assert_eq!(
            masker.finish(None, &Frozen),
            [
                (DeltaKind::Reasoning, "thinking".to_owned()),
                (DeltaKind::Text, "answer".to_owned()),
            ]
        );
        // What a scan showed no longer counts: the reasoning shows `old `, its `new` came
        // after the text's `answer`, and goes after it.
        let clock = Every::default();
        assert_eq!(masker.push(None, DeltaKind::Reasoning, "old", &clock), "");
        assert_eq!(masker.push(None, DeltaKind::Text, "answer", &clock), "");
        assert_eq!(
            masker.push(None, DeltaKind::Reasoning, " new", &clock),
            "old "
        );
        assert_eq!(
            masker.finish(None, &clock),
            [
                (DeltaKind::Text, "answer".to_owned()),
                (DeltaKind::Reasoning, "new".to_owned()),
            ]
        );
        // The other way round.
        assert_eq!(
            masker.push(None, DeltaKind::Text, "answer", &Every::default()),
            ""
        );
        assert_eq!(
            masker.push(None, DeltaKind::Reasoning, "thinking", &Every::default()),
            ""
        );
        assert_eq!(
            masker.finish(None, &Every::default()),
            [
                (DeltaKind::Text, "answer".to_owned()),
                (DeltaKind::Reasoning, "thinking".to_owned()),
            ]
        );
    }

    /// Every form `forms.rs` makes of a value whose base64, URL encoding and JSON escaping
    /// all differ from it, split anywhere, shows what the journal would.
    #[test]
    fn every_form_of_a_value_split_anywhere_is_masked() {
        let value = "p@ss \"wörd\"/+?é-42";
        let values = registry(value);
        let forms = super::super::forms::forms(value);
        for form in [
            Form::Raw,
            Form::Reversed,
            Form::Hex,
            Form::Base64,
            Form::Base64Url,
            Form::UrlEncoded,
            Form::Json,
        ] {
            assert!(forms.iter().any(|(f, _)| *f == form), "{form:?} is made");
        }
        for (form, text) in &forms {
            let text = format!("début {text} fin");
            assert!(
                whole(Some(&values), &text).contains(REDACTED),
                "{form:?} is found"
            );
            assert_as_whole(Some(&values), &text);
        }
    }
}

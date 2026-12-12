//! Publication port: events reach the UI only once they are on disk.
use crate::engine::DeltaKind;
use orcharness_kernel_store::journal::Event;

/// Receives events after they are committed to the journal (a client, the CLI…).
pub trait EventSink: Send + Sync {
    /// Publishes one committed journal event to observers.
    fn publish(&self, event: &Event);

    /// Text as the model writes it, the one thing shown before the journal has
    /// it: a preview that the committed event replaces. Masked as a stream before it
    /// gets here (`harness/turn/deltas.rs`), so its pieces need not be the engine's.
    fn delta(&self, _task_id: &str, _kind: DeltaKind, _text: &str) {}
}

/// Event sink for callers that require no live event delivery.
pub struct NullSink;

impl EventSink for NullSink {
    fn publish(&self, _event: &Event) {}
}

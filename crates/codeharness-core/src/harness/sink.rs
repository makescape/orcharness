//! Publication port: events reach the UI only once they are on disk.
use crate::engine::DeltaKind;
use codeharness_store::journal::Event;

/// Receives events after they are committed to the journal (Tauri, CLI…).
pub trait EventSink: Send + Sync {
    fn publish(&self, event: &Event);

    /// Text as the model writes it, the one thing shown before the journal has
    /// it: a preview that the committed event replaces.
    fn delta(&self, _task_id: &str, _kind: DeltaKind, _text: &str) {}
}

pub struct NullSink;

impl EventSink for NullSink {
    fn publish(&self, _event: &Event) {}
}

//! Event storage.
//!
//! - [`index`]: the columnar, interned index of M3 (spec section 6.2), used by the engine.
//! - [`persist`]: per-snapshot index files and their cache keys (spec section 6.3), mapped
//!   read-only through [`mmap`] (ADR-0022).
//! - [`MemoryStore`]: the simple store of M1 (one object per event). It stays as the
//!   reference implementation that tests compare the index against.

pub mod index;
pub mod interner;
pub mod mmap;
pub mod persist;

use logscope_model::{
    Error, EventId, EventRef, EventTime, LineRange, ParseQuality, ParsedEvent, Result, Severity,
    SnapshotId,
};

use crate::formats::EventSink;
use crate::ingest::Snapshot;

/// Owned event (copy of the useful fields of a `ParsedEvent`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    pub id: EventId,
    pub byte_len: u32,
    pub lines: LineRange,
    pub time: EventTime,
    pub severity: Option<Severity>,
    pub component: Option<String>,
    pub message: Vec<u8>,
    pub parse_quality: ParseQuality,
}

/// Read contract of an event store.
pub trait EventStore {
    fn snapshot_id(&self) -> SnapshotId;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Resolves a client reference. `SOURCE_CHANGED` if it targets another snapshot,
    /// `EVENT_NOT_FOUND` if no event starts at that offset.
    fn resolve(&self, reference: &EventRef) -> Result<&StoredEvent>;
}

/// In-memory store, ordered by (offset, segment).
#[derive(Debug, Clone)]
pub struct MemoryStore {
    snapshot: SnapshotId,
    events: Vec<StoredEvent>,
}

impl MemoryStore {
    pub fn new(snapshot: SnapshotId) -> Self {
        Self {
            snapshot,
            events: Vec::new(),
        }
    }

    pub fn events(&self) -> &[StoredEvent] {
        &self.events
    }

    /// Re-reads the original bytes of an event from its snapshot (exact evidence).
    pub fn read_evidence(&self, snapshot: &Snapshot, event: &StoredEvent) -> Result<Vec<u8>> {
        if snapshot.id != self.snapshot || event.id.snapshot != self.snapshot {
            return Err(Error::SourceChanged(
                "event belongs to another snapshot".into(),
            ));
        }
        snapshot.read_range(event.id.byte_start, u64::from(event.byte_len))
    }
}

impl EventSink for MemoryStore {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()> {
        let id = EventId::new(self.snapshot, event.raw.byte_start, event.raw.segment);
        if let Some(last) = self.events.last()
            && (last.id.byte_start, last.id.segment) >= (id.byte_start, id.segment)
        {
            return Err(Error::Internal(format!(
                "parser emitted events out of order ({} after {})",
                id, last.id
            )));
        }
        self.events.push(StoredEvent {
            id,
            byte_len: event.raw.byte_len,
            lines: event.lines,
            time: event.time,
            severity: event.severity,
            component: event.component.map(str::to_owned),
            message: event.message_bytes().to_vec(),
            parse_quality: event.parse_quality,
        });
        Ok(())
    }
}

impl EventStore for MemoryStore {
    fn snapshot_id(&self) -> SnapshotId {
        self.snapshot
    }

    fn len(&self) -> usize {
        self.events.len()
    }

    fn resolve(&self, reference: &EventRef) -> Result<&StoredEvent> {
        if !self.snapshot.matches_prefix(&reference.snapshot_prefix) {
            return Err(Error::SourceChanged(format!(
                "reference {reference} does not belong to snapshot {}",
                self.snapshot
            )));
        }
        let key = (reference.byte_start, reference.segment);
        self.events
            .binary_search_by_key(&key, |e| (e.id.byte_start, e.id.segment))
            .map(|i| &self.events[i])
            .map_err(|_| Error::EventNotFound(format!("no event starts at {reference}")))
    }
}

//! Columnar in-memory event index (spec section 6.2, ADR-0009).
//!
//! One column per field, one row per event, rows in increasing `(byte_start, segment)` order.
//! Messages are not copied: they are re-read from the snapshot by offset. Repeated strings
//! (components, attribute keys and values) are interned, and so are whole attribute sets and
//! time domains, which keeps the per-event cost around 48 bytes for logcat.
//!
//! Filters run as column scans: at the sizes targeted by the MVP (≈ 9 M events per GiB of
//! logcat), scanning a 4-byte column takes a few tens of milliseconds, so postings would cost
//! more memory than they save.

use std::collections::HashMap;

use logscope_model::{
    AttrValue, ClockId, Error, EventId, EventRef, EventTime, LineRange, ParseQuality, ParsedEvent,
    PartialTime, Result, Severity, SnapshotId,
};
use serde::{Deserialize, Serialize};

use super::interner::Interner;
use crate::formats::EventSink;

/// Sentinel for "no value" in `u32` columns.
pub const NONE_U32: u32 = u32::MAX;
/// Sentinel for "no value" in `u16` columns.
pub const NONE_U16: u16 = u16::MAX;
/// Attribute values longer than this are not indexed (still present in the raw bytes).
pub const MAX_INDEXED_ATTR_LEN: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TimeKind {
    Absolute,
    Partial,
    Relative,
}

/// A clock domain as seen by the index: events of one domain are directly comparable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimeDomain {
    pub kind: TimeKind,
    pub clock: u32,
    pub rollover: u16,
    pub has_date: bool,
    pub utc_offset_secs: Option<i32>,
}

impl TimeDomain {
    /// True if both domains share a clock, so their times can be ordered against each other
    /// (partial times of different rollover counts included).
    pub fn comparable_with(&self, other: &TimeDomain) -> bool {
        self.kind == other.kind && self.clock == other.clock && self.has_date == other.has_date
    }

    /// Value that orders times of comparable domains.
    pub fn order_value(&self, key: i64) -> i128 {
        match self.kind {
            TimeKind::Partial => {
                i128::from(self.rollover) * i128::from(logscope_model::time::REFERENCE_YEAR_NANOS)
                    + i128::from(key)
            }
            _ => i128::from(key),
        }
    }
}

/// Severity stored as `u8`: 0 = none, then trace..fatal.
pub fn severity_code(severity: Option<Severity>) -> u8 {
    match severity {
        None => 0,
        Some(Severity::Trace) => 1,
        Some(Severity::Debug) => 2,
        Some(Severity::Info) => 3,
        Some(Severity::Warn) => 4,
        Some(Severity::Error) => 5,
        Some(Severity::Fatal) => 6,
    }
}

pub fn severity_from_code(code: u8) -> Option<Severity> {
    match code {
        1 => Some(Severity::Trace),
        2 => Some(Severity::Debug),
        3 => Some(Severity::Info),
        4 => Some(Severity::Warn),
        5 => Some(Severity::Error),
        6 => Some(Severity::Fatal),
        _ => None,
    }
}

fn quality_code(q: ParseQuality) -> u8 {
    match q {
        ParseQuality::Full => 0,
        ParseQuality::Partial => 1,
        ParseQuality::Unparsed => 2,
        ParseQuality::Fallback => 3,
    }
}

pub fn quality_from_code(code: u8) -> ParseQuality {
    match code {
        0 => ParseQuality::Full,
        1 => ParseQuality::Partial,
        2 => ParseQuality::Unparsed,
        _ => ParseQuality::Fallback,
    }
}

/// Type tags of interned attribute values: the first byte of the stored text, so that the
/// type survives indexing and persistence (spec section 4.1).
pub const ATTR_TAGS: [char; 5] = ['s', 'i', 'f', 'b', 'n'];

/// Stored form of an attribute value: a type tag followed by its text.
pub fn attr_text(value: &AttrValue<'_>) -> String {
    match value {
        AttrValue::Str(s) => format!("s{s}"),
        AttrValue::Int(i) => format!("i{i}"),
        AttrValue::Float(f) => format!("f{f}"),
        AttrValue::Bool(b) => format!("b{b}"),
        AttrValue::Null => "nnull".to_owned(),
    }
}

/// Typed attribute value read back from the index.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StoredAttr<'a> {
    Str(&'a str),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
}

impl<'a> StoredAttr<'a> {
    pub fn decode(stored: &'a str) -> Self {
        let (tag, text) = stored.split_at(
            stored
                .char_indices()
                .nth(1)
                .map_or(stored.len(), |(i, _)| i),
        );
        match tag {
            "i" => text.parse().map_or(StoredAttr::Str(text), StoredAttr::Int),
            "f" => text
                .parse()
                .map_or(StoredAttr::Str(text), StoredAttr::Float),
            "b" => StoredAttr::Bool(text == "true"),
            "n" => StoredAttr::Null,
            _ => StoredAttr::Str(text),
        }
    }

    /// Plain text form, as written in a query filter.
    pub fn text(&self) -> String {
        match self {
            StoredAttr::Str(s) => (*s).to_owned(),
            StoredAttr::Int(i) => i.to_string(),
            StoredAttr::Float(f) => f.to_string(),
            StoredAttr::Bool(b) => b.to_string(),
            StoredAttr::Null => "null".to_owned(),
        }
    }
}

/// Columns of the index. Every column has one entry per event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Columns {
    pub byte_start: Vec<u64>,
    pub byte_len: Vec<u32>,
    pub segment: Vec<u16>,
    pub line_start: Vec<u32>,
    /// Start of the message inside the raw bytes (saturated at `u16::MAX`).
    pub message_offset: Vec<u16>,
    pub time_key: Vec<i64>,
    /// Index into `domains`, or `NONE_U16` when the time is unknown.
    pub time_domain: Vec<u16>,
    pub severity: Vec<u8>,
    pub quality: Vec<u8>,
    pub component: Vec<u32>,
    pub pid: Vec<u32>,
    pub tid: Vec<u32>,
    /// Index into `attr_sets`.
    pub attr_set: Vec<u32>,
}

impl Columns {
    pub fn len(&self) -> usize {
        self.byte_start.len()
    }

    pub fn is_empty(&self) -> bool {
        self.byte_start.is_empty()
    }

    fn heap_bytes(&self) -> usize {
        self.byte_start.capacity() * 8
            + self.byte_len.capacity() * 4
            + self.segment.capacity() * 2
            + self.line_start.capacity() * 4
            + self.message_offset.capacity() * 2
            + self.time_key.capacity() * 8
            + self.time_domain.capacity() * 2
            + self.severity.capacity()
            + self.quality.capacity()
            + self.component.capacity() * 4
            + self.pid.capacity() * 4
            + self.tid.capacity() * 4
            + self.attr_set.capacity() * 4
    }

    fn shrink(&mut self) {
        self.byte_start.shrink_to_fit();
        self.byte_len.shrink_to_fit();
        self.segment.shrink_to_fit();
        self.line_start.shrink_to_fit();
        self.message_offset.shrink_to_fit();
        self.time_key.shrink_to_fit();
        self.time_domain.shrink_to_fit();
        self.severity.shrink_to_fit();
        self.quality.shrink_to_fit();
        self.component.shrink_to_fit();
        self.pid.shrink_to_fit();
        self.tid.shrink_to_fit();
        self.attr_set.shrink_to_fit();
    }
}

/// Columnar event index of one snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct EventIndex {
    pub snapshot: SnapshotId,
    pub columns: Columns,
    pub strings: Interner,
    pub domains: Vec<TimeDomain>,
    /// Interned attribute sets: pairs of (key id, value id) in `strings`.
    pub attr_sets: Vec<Box<[(u32, u32)]>>,
}

impl EventIndex {
    pub fn len(&self) -> usize {
        self.columns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    pub fn event(&self, row: usize) -> EventView<'_> {
        EventView { index: self, row }
    }

    pub fn events(&self) -> impl Iterator<Item = EventView<'_>> {
        (0..self.len()).map(|row| self.event(row))
    }

    /// Resolves a client reference to a row. `SOURCE_CHANGED` for another snapshot,
    /// `EVENT_NOT_FOUND` when no event starts at that offset with that segment.
    pub fn resolve(&self, reference: &EventRef) -> Result<usize> {
        if !self.snapshot.matches_prefix(&reference.snapshot_prefix) {
            return Err(Error::SourceChanged(format!(
                "reference {reference} does not belong to snapshot {}",
                self.snapshot
            )));
        }
        let starts = &self.columns.byte_start;
        let row = starts
            .binary_search(&reference.byte_start)
            .map_err(|_| Error::EventNotFound(format!("no event starts at {reference}")))?;
        if self.columns.segment[row] != reference.segment {
            return Err(Error::EventNotFound(format!(
                "no event starts at {reference}"
            )));
        }
        Ok(row)
    }

    /// Approximate heap usage of the index, for the bytes-per-event measurement.
    pub fn heap_bytes(&self) -> usize {
        let sets: usize = self
            .attr_sets
            .iter()
            .map(|s| 16 + s.len() * 8)
            .sum::<usize>();
        self.columns.heap_bytes()
            + self.strings.heap_bytes()
            + self.domains.capacity() * std::mem::size_of::<TimeDomain>()
            + sets
    }
}

/// Read access to one event of the index.
#[derive(Clone, Copy)]
pub struct EventView<'a> {
    index: &'a EventIndex,
    row: usize,
}

impl<'a> EventView<'a> {
    pub fn row(&self) -> usize {
        self.row
    }

    fn c(&self) -> &'a Columns {
        &self.index.columns
    }

    pub fn id(&self) -> EventId {
        EventId::new(
            self.index.snapshot,
            self.byte_start(),
            self.c().segment[self.row],
        )
    }

    pub fn byte_start(&self) -> u64 {
        self.c().byte_start[self.row]
    }

    pub fn byte_len(&self) -> u32 {
        self.c().byte_len[self.row]
    }

    pub fn line_start(&self) -> u64 {
        u64::from(self.c().line_start[self.row])
    }

    pub fn message_offset(&self) -> usize {
        usize::from(self.c().message_offset[self.row])
    }

    pub fn severity(&self) -> Option<Severity> {
        severity_from_code(self.c().severity[self.row])
    }

    pub fn quality(&self) -> ParseQuality {
        quality_from_code(self.c().quality[self.row])
    }

    pub fn component(&self) -> Option<&'a str> {
        let id = self.c().component[self.row];
        (id != NONE_U32).then(|| self.index.strings.get(id))
    }

    pub fn pid(&self) -> Option<u32> {
        Some(self.c().pid[self.row]).filter(|v| *v != NONE_U32)
    }

    pub fn tid(&self) -> Option<u32> {
        Some(self.c().tid[self.row]).filter(|v| *v != NONE_U32)
    }

    pub fn time_domain(&self) -> Option<&'a TimeDomain> {
        let d = self.c().time_domain[self.row];
        (d != NONE_U16).then(|| &self.index.domains[usize::from(d)])
    }

    pub fn time_key(&self) -> i64 {
        self.c().time_key[self.row]
    }

    pub fn time(&self) -> EventTime {
        let Some(domain) = self.time_domain() else {
            return EventTime::Unknown;
        };
        let key = self.time_key();
        match domain.kind {
            TimeKind::Absolute => EventTime::Absolute { unix_nanos: key },
            TimeKind::Relative => EventTime::Relative {
                nanos: key,
                clock: ClockId(domain.clock),
            },
            TimeKind::Partial => EventTime::Partial(PartialTime {
                clock: ClockId(domain.clock),
                within_year_nanos: key,
                rollover: domain.rollover,
                has_date: domain.has_date,
                utc_offset_secs: domain.utc_offset_secs,
            }),
        }
    }

    pub fn attributes(&self) -> impl Iterator<Item = (&'a str, StoredAttr<'a>)> + 'a {
        let index = self.index;
        index.attr_sets[self.c().attr_set[self.row] as usize]
            .iter()
            .map(move |(k, v)| {
                (
                    index.strings.get(*k),
                    StoredAttr::decode(index.strings.get(*v)),
                )
            })
    }

    /// Line range, given the raw bytes of the event (inner terminators give the line count).
    pub fn lines(&self, raw: &[u8]) -> LineRange {
        let start = self.line_start();
        let inner = memchr::memchr_iter(b'\n', raw).count() as u64;
        LineRange {
            start,
            end: start + inner,
        }
    }
}

/// Builds an [`EventIndex`] from parsed events (an [`EventSink`]).
#[derive(Debug)]
pub struct IndexBuilder {
    index: EventIndex,
    domain_ids: HashMap<TimeDomain, u16>,
    set_ids: HashMap<Box<[(u32, u32)]>, u32>,
    scratch: Vec<(u32, u32)>,
}

impl IndexBuilder {
    pub fn new(snapshot: SnapshotId) -> Self {
        let mut builder = Self {
            index: EventIndex {
                snapshot,
                columns: Columns::default(),
                strings: Interner::new(),
                domains: Vec::new(),
                attr_sets: Vec::new(),
            },
            domain_ids: HashMap::new(),
            set_ids: HashMap::new(),
            scratch: Vec::new(),
        };
        // Attribute set 0 is always the empty set.
        builder.index.attr_sets.push(Box::new([]));
        builder.set_ids.insert(Box::new([]), 0);
        builder
    }

    fn domain(&mut self, time: &EventTime) -> Result<(u16, i64)> {
        let (domain, key) = match time {
            EventTime::Unknown => return Ok((NONE_U16, 0)),
            EventTime::Absolute { unix_nanos } => (
                TimeDomain {
                    kind: TimeKind::Absolute,
                    clock: 0,
                    rollover: 0,
                    has_date: true,
                    utc_offset_secs: None,
                },
                *unix_nanos,
            ),
            EventTime::Relative { nanos, clock } => (
                TimeDomain {
                    kind: TimeKind::Relative,
                    clock: clock.0,
                    rollover: 0,
                    has_date: false,
                    utc_offset_secs: None,
                },
                *nanos,
            ),
            EventTime::Partial(p) => (
                TimeDomain {
                    kind: TimeKind::Partial,
                    clock: p.clock.0,
                    rollover: p.rollover,
                    has_date: p.has_date,
                    utc_offset_secs: p.utc_offset_secs,
                },
                p.within_year_nanos,
            ),
        };
        if let Some(id) = self.domain_ids.get(&domain) {
            return Ok((*id, key));
        }
        let id = u16::try_from(self.index.domains.len())
            .ok()
            .filter(|id| *id != NONE_U16)
            .ok_or_else(|| Error::ResourceLimit("too many time domains".into()))?;
        self.index.domains.push(domain);
        self.domain_ids.insert(domain, id);
        Ok((id, key))
    }

    fn attr_set(&mut self, attributes: &[(&str, AttrValue<'_>)]) -> Result<u32> {
        self.scratch.clear();
        for (key, value) in attributes {
            let text = attr_text(value);
            if text.len() > MAX_INDEXED_ATTR_LEN {
                continue;
            }
            let k = self.index.strings.intern(key)?;
            let v = self.index.strings.intern(&text)?;
            self.scratch.push((k, v));
        }
        if let Some(id) = self.set_ids.get(self.scratch.as_slice()) {
            return Ok(*id);
        }
        let set: Box<[(u32, u32)]> = self.scratch.clone().into_boxed_slice();
        let id = u32::try_from(self.index.attr_sets.len())
            .map_err(|_| Error::ResourceLimit("too many attribute sets".into()))?;
        self.index.attr_sets.push(set.clone());
        self.set_ids.insert(set, id);
        Ok(id)
    }

    pub fn finish(mut self) -> EventIndex {
        self.index.columns.shrink();
        self.index.attr_sets.shrink_to_fit();
        self.index
    }
}

impl EventSink for IndexBuilder {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()> {
        let c = &self.index.columns;
        if let Some(last) = c.byte_start.last()
            && *last >= event.raw.byte_start
        {
            return Err(Error::Internal(format!(
                "parser emitted events out of order (offset {} after {last})",
                event.raw.byte_start
            )));
        }
        let line_start = u32::try_from(event.lines.start)
            .map_err(|_| Error::ResourceLimit("more than 4 billion lines".into()))?;
        let (domain, key) = self.domain(&event.time)?;
        let component = match event.component {
            Some(name) => self.index.strings.intern(name)?,
            None => NONE_U32,
        };
        let attr_set = self.attr_set(event.attributes)?;
        let c = &mut self.index.columns;
        c.byte_start.push(event.raw.byte_start);
        c.byte_len.push(event.raw.byte_len);
        c.segment.push(event.raw.segment);
        c.line_start.push(line_start);
        c.message_offset
            .push(u16::try_from(event.message.start).unwrap_or(u16::MAX));
        c.time_key.push(key);
        c.time_domain.push(domain);
        c.severity.push(severity_code(event.severity));
        c.quality.push(quality_code(event.parse_quality));
        c.component.push(component);
        c.pid.push(event.process_id.unwrap_or(NONE_U32));
        c.tid.push(event.thread_id.unwrap_or(NONE_U32));
        c.attr_set.push(attr_set);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logscope_model::RawSpan;

    fn event<'a>(
        start: u64,
        bytes: &'a [u8],
        attrs: &'a [(&'a str, AttrValue<'a>)],
    ) -> ParsedEvent<'a> {
        let mut e = ParsedEvent::text(
            RawSpan {
                byte_start: start,
                byte_len: bytes.len() as u32,
                segment: 0,
            },
            LineRange::single(start + 1),
            bytes,
            ParseQuality::Full,
        );
        e.attributes = attrs;
        e
    }

    #[test]
    fn builds_columns_and_interns_sets() {
        let snapshot = SnapshotId::from_digest([7; 32]);
        let mut b = IndexBuilder::new(snapshot);
        let attrs = [("android.buffer", AttrValue::Str("main"))];
        let mut e1 = event(0, b"a", &attrs);
        e1.component = Some("ORB");
        e1.severity = Some(Severity::Warn);
        e1.process_id = Some(42);
        e1.time = EventTime::Absolute { unix_nanos: 5 };
        b.accept(&e1).unwrap();
        let e2 = event(2, b"b", &attrs);
        b.accept(&e2).unwrap();
        let e3 = event(4, b"c", &[]);
        b.accept(&e3).unwrap();
        assert!(b.accept(&event(4, b"d", &[])).is_err(), "out of order");
        let index = b.finish();
        assert_eq!(index.len(), 3);
        assert_eq!(index.attr_sets.len(), 2, "empty set + one shared set");
        let v = index.event(0);
        assert_eq!(v.component(), Some("ORB"));
        assert_eq!(v.severity(), Some(Severity::Warn));
        assert_eq!(v.pid(), Some(42));
        assert_eq!(v.tid(), None);
        assert_eq!(v.time(), EventTime::Absolute { unix_nanos: 5 });
        assert_eq!(
            v.attributes().collect::<Vec<_>>(),
            [("android.buffer", StoredAttr::Str("main"))]
        );
        assert_eq!(StoredAttr::decode("i20"), StoredAttr::Int(20));
        assert_eq!(StoredAttr::decode("f5000.5"), StoredAttr::Float(5000.5));
        assert_eq!(StoredAttr::decode("btrue"), StoredAttr::Bool(true));
        assert_eq!(StoredAttr::decode("nnull"), StoredAttr::Null);
        assert_eq!(StoredAttr::decode("s"), StoredAttr::Str(""));
        assert_eq!(StoredAttr::decode("séa").text(), "éa");
        assert_eq!(index.event(2).attributes().count(), 0);
        assert_eq!(index.event(1).time(), EventTime::Unknown);
        let r = index.event(1).id().to_ref();
        assert_eq!(index.resolve(&r).unwrap(), 1);
        let bad = EventRef { byte_start: 3, ..r };
        assert_eq!(index.resolve(&bad).unwrap_err().code(), "EVENT_NOT_FOUND");
    }

    #[test]
    fn partial_domains_order_across_rollover() {
        let d0 = TimeDomain {
            kind: TimeKind::Partial,
            clock: 0,
            rollover: 0,
            has_date: true,
            utc_offset_secs: None,
        };
        let d1 = TimeDomain { rollover: 1, ..d0 };
        assert!(d0.comparable_with(&d1));
        assert!(d0.order_value(i64::from(i32::MAX) * 1000) < d1.order_value(0));
    }
}

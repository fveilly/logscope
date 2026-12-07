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
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use logscope_model::{
    AttrValue, ClockId, Error, EventId, EventRef, EventTime, LineRange, ParseQuality, ParsedEvent,
    PartialTime, Result, Severity, SnapshotId,
};
use serde::{Deserialize, Serialize};

use super::interner::Interner;
use super::mmap::{MappedSlice, Mmap, Pod};
use crate::engine::relevance::message_template;
use crate::formats::{EventSink, IndexFormat};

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

/// Bit of the quality column set for events searched on their fields
/// ([`ParsedEvent::search_fields`]).
const SEARCH_FIELDS: u8 = 0x80;

pub fn quality_from_code(code: u8) -> ParseQuality {
    match code & !SEARCH_FIELDS {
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

/// One column: owned (built in memory) or a view of a mapped index file (ADR-0022). Both read
/// as a slice.
#[derive(Clone)]
pub enum Col<T: Pod> {
    Owned(Vec<T>),
    Mapped(MappedSlice<T>),
}

impl<T: Pod> Default for Col<T> {
    fn default() -> Self {
        Col::Owned(Vec::new())
    }
}

impl<T: Pod> Deref for Col<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        match self {
            Col::Owned(v) => v,
            Col::Mapped(m) => m.as_slice(),
        }
    }
}

impl<'a, T: Pod> IntoIterator for &'a Col<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T: Pod> PartialEq for Col<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Pod> std::fmt::Debug for Col<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            Col::Owned(_) => "owned",
            Col::Mapped(_) => "mapped",
        };
        write!(f, "Col({kind}, {} rows)", self.len())
    }
}

impl<T: Pod> Col<T> {
    fn heap_bytes(&self) -> usize {
        match self {
            Col::Owned(v) => v.capacity() * T::SIZE,
            Col::Mapped(_) => 0,
        }
    }

    fn mapped_bytes(&self) -> usize {
        match self {
            Col::Owned(_) => 0,
            Col::Mapped(m) => m.as_slice().len() * T::SIZE,
        }
    }
}

/// Byte size of each column's element, in file order (persist layout).
pub const COLUMN_SIZES: [usize; 14] = [8, 4, 2, 4, 2, 8, 2, 1, 1, 4, 4, 4, 4, 8];

/// Columns of the index. Every column has one entry per event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Columns {
    pub byte_start: Col<u64>,
    pub byte_len: Col<u32>,
    pub segment: Col<u16>,
    pub line_start: Col<u32>,
    /// Start of the message inside the raw bytes (saturated at `u16::MAX`).
    pub message_offset: Col<u16>,
    pub time_key: Col<i64>,
    /// Index into `domains`, or `NONE_U16` when the time is unknown.
    pub time_domain: Col<u16>,
    pub severity: Col<u8>,
    pub quality: Col<u8>,
    pub component: Col<u32>,
    pub pid: Col<u32>,
    pub tid: Col<u32>,
    /// Index into `attr_sets`.
    pub attr_set: Col<u32>,
    /// [`message_template`] of the decoded message.
    pub template: Col<u64>,
}

impl Columns {
    pub fn len(&self) -> usize {
        self.byte_start.len()
    }

    pub fn is_empty(&self) -> bool {
        self.byte_start.is_empty()
    }

    fn heap_bytes(&self) -> usize {
        self.byte_start.heap_bytes()
            + self.byte_len.heap_bytes()
            + self.segment.heap_bytes()
            + self.line_start.heap_bytes()
            + self.message_offset.heap_bytes()
            + self.time_key.heap_bytes()
            + self.time_domain.heap_bytes()
            + self.severity.heap_bytes()
            + self.quality.heap_bytes()
            + self.component.heap_bytes()
            + self.pid.heap_bytes()
            + self.tid.heap_bytes()
            + self.attr_set.heap_bytes()
            + self.template.heap_bytes()
    }

    fn mapped_bytes(&self) -> usize {
        self.byte_start.mapped_bytes()
            + self.byte_len.mapped_bytes()
            + self.segment.mapped_bytes()
            + self.line_start.mapped_bytes()
            + self.message_offset.mapped_bytes()
            + self.time_key.mapped_bytes()
            + self.time_domain.mapped_bytes()
            + self.severity.mapped_bytes()
            + self.quality.mapped_bytes()
            + self.component.mapped_bytes()
            + self.pid.mapped_bytes()
            + self.tid.mapped_bytes()
            + self.attr_set.mapped_bytes()
            + self.template.mapped_bytes()
    }

    /// Views of the columns of a mapped file: `offsets[i]` is the byte offset of column `i`
    /// (order of [`COLUMN_SIZES`]), each holding `rows` elements.
    pub(crate) fn mapped(map: &Arc<Mmap>, offsets: &[usize; 14], rows: usize) -> Columns {
        let o = offsets;
        Columns {
            byte_start: Col::Mapped(MappedSlice::new(map, o[0], rows)),
            byte_len: Col::Mapped(MappedSlice::new(map, o[1], rows)),
            segment: Col::Mapped(MappedSlice::new(map, o[2], rows)),
            line_start: Col::Mapped(MappedSlice::new(map, o[3], rows)),
            message_offset: Col::Mapped(MappedSlice::new(map, o[4], rows)),
            time_key: Col::Mapped(MappedSlice::new(map, o[5], rows)),
            time_domain: Col::Mapped(MappedSlice::new(map, o[6], rows)),
            severity: Col::Mapped(MappedSlice::new(map, o[7], rows)),
            quality: Col::Mapped(MappedSlice::new(map, o[8], rows)),
            component: Col::Mapped(MappedSlice::new(map, o[9], rows)),
            pid: Col::Mapped(MappedSlice::new(map, o[10], rows)),
            tid: Col::Mapped(MappedSlice::new(map, o[11], rows)),
            attr_set: Col::Mapped(MappedSlice::new(map, o[12], rows)),
            template: Col::Mapped(MappedSlice::new(map, o[13], rows)),
        }
    }

    /// Calls `f` with column `i` (order of [`COLUMN_SIZES`]) as little-endian bytes, in
    /// chunks.
    pub(crate) fn write_column(
        &self,
        i: usize,
        f: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        fn chunks<T: Pod>(v: &[T], f: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
            let mut buf = Vec::with_capacity(1 << 20);
            for chunk in v.chunks((1 << 20) / T::SIZE) {
                buf.clear();
                T::write_le(chunk, &mut buf);
                f(&buf)?;
            }
            Ok(())
        }
        match i {
            0 => chunks(&self.byte_start, f),
            1 => chunks(&self.byte_len, f),
            2 => chunks(&self.segment, f),
            3 => chunks(&self.line_start, f),
            4 => chunks(&self.message_offset, f),
            5 => chunks(&self.time_key, f),
            6 => chunks(&self.time_domain, f),
            7 => chunks(&self.severity, f),
            8 => chunks(&self.quality, f),
            9 => chunks(&self.component, f),
            10 => chunks(&self.pid, f),
            11 => chunks(&self.tid, f),
            12 => chunks(&self.attr_set, f),
            _ => chunks(&self.template, f),
        }
    }
}

/// Columns under construction.
#[derive(Debug, Default)]
struct Bufs {
    byte_start: Vec<u64>,
    byte_len: Vec<u32>,
    segment: Vec<u16>,
    line_start: Vec<u32>,
    message_offset: Vec<u16>,
    time_key: Vec<i64>,
    time_domain: Vec<u16>,
    severity: Vec<u8>,
    quality: Vec<u8>,
    component: Vec<u32>,
    pid: Vec<u32>,
    tid: Vec<u32>,
    attr_set: Vec<u32>,
    template: Vec<u64>,
}

impl Bufs {
    fn into_columns(self) -> Columns {
        fn col<T: Pod>(mut v: Vec<T>) -> Col<T> {
            v.shrink_to_fit();
            Col::Owned(v)
        }
        Columns {
            byte_start: col(self.byte_start),
            byte_len: col(self.byte_len),
            segment: col(self.segment),
            line_start: col(self.line_start),
            message_offset: col(self.message_offset),
            time_key: col(self.time_key),
            time_domain: col(self.time_domain),
            severity: col(self.severity),
            quality: col(self.quality),
            component: col(self.component),
            pid: col(self.pid),
            tid: col(self.tid),
            attr_set: col(self.attr_set),
            template: col(self.template),
        }
    }

    /// Appends every column to its spill file and empties the buffers.
    fn spill(&mut self, files: &mut [BufWriter<File>], scratch: &mut Vec<u8>) -> io::Result<()> {
        fn put<T: Pod>(v: &mut Vec<T>, w: &mut BufWriter<File>, s: &mut Vec<u8>) -> io::Result<()> {
            s.clear();
            T::write_le(v, s);
            v.clear();
            w.write_all(s)
        }
        put(&mut self.byte_start, &mut files[0], scratch)?;
        put(&mut self.byte_len, &mut files[1], scratch)?;
        put(&mut self.segment, &mut files[2], scratch)?;
        put(&mut self.line_start, &mut files[3], scratch)?;
        put(&mut self.message_offset, &mut files[4], scratch)?;
        put(&mut self.time_key, &mut files[5], scratch)?;
        put(&mut self.time_domain, &mut files[6], scratch)?;
        put(&mut self.severity, &mut files[7], scratch)?;
        put(&mut self.quality, &mut files[8], scratch)?;
        put(&mut self.component, &mut files[9], scratch)?;
        put(&mut self.pid, &mut files[10], scratch)?;
        put(&mut self.tid, &mut files[11], scratch)?;
        put(&mut self.attr_set, &mut files[12], scratch)?;
        put(&mut self.template, &mut files[13], scratch)
    }
}

/// Rows buffered in memory before a spilling builder writes them to its column files.
pub const SPILL_ROWS: usize = 1 << 20;

/// Temporary column files of a spilling build, removed when dropped.
#[derive(Debug)]
pub struct Spill {
    pub(crate) paths: Vec<PathBuf>,
    files: Vec<BufWriter<File>>,
}

impl Drop for Spill {
    fn drop(&mut self) {
        self.files.clear();
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Parts of an index whose columns were spilled to disk, ready to be assembled into an index
/// file by the cache.
#[derive(Debug)]
pub struct SpilledIndex {
    pub snapshot: SnapshotId,
    pub rows: usize,
    pub strings: Interner,
    pub domains: Vec<TimeDomain>,
    pub attr_sets: Vec<Box<[(u32, u32)]>>,
    pub spill: Spill,
}

/// Result of a build: in memory, or spilled to column files.
#[derive(Debug)]
pub enum Built {
    Memory(Box<EventIndex>),
    Spilled(SpilledIndex),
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
    /// The backend that built the index, for the events searched on their fields; set by
    /// `open_index`, never persisted.
    pub format: Option<IndexFormat>,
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

    /// Bytes of columns read from a mapped index file (paged in and out by the OS).
    pub fn mapped_bytes(&self) -> usize {
        self.columns.mapped_bytes()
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

    /// [`message_template`] of the decoded message.
    pub fn template(&self) -> u64 {
        self.c().template[self.row]
    }

    pub fn severity(&self) -> Option<Severity> {
        severity_from_code(self.c().severity[self.row])
    }

    pub fn quality(&self) -> ParseQuality {
        quality_from_code(self.c().quality[self.row])
    }

    /// Terms match the decoded message and the attribute values, not the raw record.
    pub fn search_fields(&self) -> bool {
        self.c().quality[self.row] & SEARCH_FIELDS != 0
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

/// Builds an [`EventIndex`] from parsed events (an [`EventSink`]): in memory, or spilling its
/// columns to temporary files every [`SPILL_ROWS`] events so that memory stays bounded
/// whatever the size of the source (ADR-0022).
#[derive(Debug)]
pub struct IndexBuilder {
    snapshot: SnapshotId,
    bufs: Bufs,
    strings: Interner,
    domains: Vec<TimeDomain>,
    attr_sets: Vec<Box<[(u32, u32)]>>,
    domain_ids: HashMap<TimeDomain, u16>,
    set_ids: HashMap<Box<[(u32, u32)]>, u32>,
    scratch: Vec<(u32, u32)>,
    last_start: Option<u64>,
    rows: usize,
    spill: Option<Spill>,
    spill_rows: usize,
    spill_scratch: Vec<u8>,
}

impl IndexBuilder {
    pub fn new(snapshot: SnapshotId) -> Self {
        let mut builder = Self {
            snapshot,
            bufs: Bufs::default(),
            strings: Interner::new(),
            domains: Vec::new(),
            attr_sets: Vec::new(),
            domain_ids: HashMap::new(),
            set_ids: HashMap::new(),
            scratch: Vec::new(),
            last_start: None,
            rows: 0,
            spill: None,
            spill_rows: SPILL_ROWS,
            spill_scratch: Vec::new(),
        };
        // Attribute set 0 is always the empty set.
        builder.attr_sets.push(Box::new([]));
        builder.set_ids.insert(Box::new([]), 0);
        builder
    }

    /// A builder that spills its columns to temporary files in `dir`.
    pub fn spilling(snapshot: SnapshotId, dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let stem = format!(
            "spill.{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let mut spill = Spill {
            paths: Vec::new(),
            files: Vec::new(),
        };
        for i in 0..COLUMN_SIZES.len() {
            let path = dir.join(format!("{stem}.{i}.tmp"));
            let file = File::create(&path)?;
            spill.paths.push(path);
            spill.files.push(BufWriter::with_capacity(256 * 1024, file));
        }
        let mut builder = Self::new(snapshot);
        builder.spill = Some(spill);
        Ok(builder)
    }

    /// Smaller spill batches, so that tests exercise several flushes.
    #[cfg(test)]
    pub(crate) fn with_spill_rows(mut self, rows: usize) -> Self {
        self.spill_rows = rows;
        self
    }

    /// Time domains seen so far (all of them once the input is consumed).
    pub fn domains(&self) -> &[TimeDomain] {
        &self.domains
    }

    fn flush_spill(&mut self) -> Result<()> {
        if let Some(spill) = &mut self.spill {
            self.bufs
                .spill(&mut spill.files, &mut self.spill_scratch)
                .map_err(|e| Error::io(&spill.paths[0], e))?;
        }
        Ok(())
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
        let id = u16::try_from(self.domains.len())
            .ok()
            .filter(|id| *id != NONE_U16)
            .ok_or_else(|| Error::ResourceLimit("too many time domains".into()))?;
        self.domains.push(domain);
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
            let k = self.strings.intern(key)?;
            let v = self.strings.intern(&text)?;
            self.scratch.push((k, v));
        }
        if let Some(id) = self.set_ids.get(self.scratch.as_slice()) {
            return Ok(*id);
        }
        let set: Box<[(u32, u32)]> = self.scratch.clone().into_boxed_slice();
        let id = u32::try_from(self.attr_sets.len())
            .map_err(|_| Error::ResourceLimit("too many attribute sets".into()))?;
        self.attr_sets.push(set.clone());
        self.set_ids.insert(set, id);
        Ok(id)
    }

    /// Ends the build: an in-memory index, or the spilled columns once every buffered row is
    /// written.
    pub fn finish(mut self) -> Result<Built> {
        self.attr_sets.shrink_to_fit();
        if self.spill.is_some() {
            self.flush_spill()?;
            let mut spill = self.spill.take().expect("spilling builder");
            for (file, path) in spill.files.iter_mut().zip(&spill.paths) {
                file.flush().map_err(|e| Error::io(path, e))?;
            }
            spill.files.clear();
            return Ok(Built::Spilled(SpilledIndex {
                snapshot: self.snapshot,
                rows: self.rows,
                strings: self.strings,
                domains: self.domains,
                attr_sets: self.attr_sets,
                spill,
            }));
        }
        Ok(Built::Memory(Box::new(EventIndex {
            snapshot: self.snapshot,
            columns: std::mem::take(&mut self.bufs).into_columns(),
            strings: self.strings,
            domains: self.domains,
            attr_sets: self.attr_sets,
            format: None,
        })))
    }

    /// [`IndexBuilder::finish`] for a builder created with [`IndexBuilder::new`].
    pub fn finish_in_memory(self) -> Result<EventIndex> {
        match self.finish()? {
            Built::Memory(index) => Ok(*index),
            Built::Spilled(_) => Err(Error::Internal(
                "spilling builder finished in memory".into(),
            )),
        }
    }
}

impl EventSink for IndexBuilder {
    fn accept(&mut self, event: &ParsedEvent<'_>) -> Result<()> {
        if let Some(last) = self.last_start
            && last >= event.raw.byte_start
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
            Some(name) => self.strings.intern(name)?,
            None => NONE_U32,
        };
        let attr_set = self.attr_set(event.attributes)?;
        self.last_start = Some(event.raw.byte_start);
        self.rows += 1;
        let c = &mut self.bufs;
        c.byte_start.push(event.raw.byte_start);
        c.byte_len.push(event.raw.byte_len);
        c.segment.push(event.raw.segment);
        c.line_start.push(line_start);
        c.message_offset
            .push(u16::try_from(event.message.start).unwrap_or(u16::MAX));
        c.time_key.push(key);
        c.time_domain.push(domain);
        c.severity.push(severity_code(event.severity));
        let fields = if event.search_fields {
            SEARCH_FIELDS
        } else {
            0
        };
        c.quality.push(quality_code(event.parse_quality) | fields);
        c.component.push(component);
        c.pid.push(event.process_id.unwrap_or(NONE_U32));
        c.tid.push(event.thread_id.unwrap_or(NONE_U32));
        c.attr_set.push(attr_set);
        c.template.push(message_template(event.message_bytes()));
        if self.spill.is_some() && c.byte_start.len() >= self.spill_rows {
            self.flush_spill()?;
        }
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
        let index = b.finish_in_memory().unwrap();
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
    fn templates_are_computed_on_the_decoded_message() {
        // OTLP-like records: the same JSON prefix, the body decoded apart.
        let records: [(&[u8], &str); 3] = [
            (
                br#"{"attributes":[],"body":"decision allow score=0.12"}"#,
                "decision allow score=0.12",
            ),
            (
                br#"{"attributes":[],"body":"decision deny score=0.97"}"#,
                "decision deny score=0.97",
            ),
            (
                br#"{"attributes":[],"body":"decision deny score=0.91"}"#,
                "decision deny score=0.91",
            ),
        ];
        let mut b = IndexBuilder::new(SnapshotId::from_digest([3; 32]));
        let mut start = 0;
        for (raw, body) in records {
            let mut e = event(start, raw, &[]);
            e.decoded_message = Some(body);
            b.accept(&e).unwrap();
            start += raw.len() as u64 + 1;
        }
        let index = b.finish_in_memory().unwrap();
        let t: Vec<u64> = (0..3).map(|row| index.event(row).template()).collect();
        assert_ne!(t[0], t[1], "allow and deny are different templates");
        assert_eq!(t[1], t[2], "numbers do not split a template");
        assert_eq!(t[0], message_template(b"decision allow score=0.12"));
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

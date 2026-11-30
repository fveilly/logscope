//! Buffered reads of raw event bytes from a snapshot.
//!
//! Requests are expected in increasing offset order (index rows are sorted), so a forward
//! block buffer serves most of them without a system call; a far jump seeks instead of
//! reading through.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use logscope_model::{Error, Result};

use crate::ingest::Snapshot;

const BLOCK: usize = 4 << 20;

pub struct RawReader<'s> {
    snapshot: &'s Snapshot,
    file: File,
    buf: Vec<u8>,
    buf_start: u64,
}

impl<'s> RawReader<'s> {
    /// Opens the snapshot after checking its quick key.
    pub fn new(snapshot: &'s Snapshot) -> Result<Self> {
        Ok(Self {
            file: snapshot.open()?,
            snapshot,
            buf: Vec::new(),
            buf_start: 0,
        })
    }

    /// Returns the bytes `[start, start + len)`.
    pub fn read(&mut self, start: u64, len: u32) -> Result<&[u8]> {
        let end = start + u64::from(len);
        if end > self.snapshot.len {
            return Err(Error::SourceChanged(format!(
                "range {start}..{end} is beyond snapshot {}",
                self.snapshot.id
            )));
        }
        let buf_end = self.buf_start + self.buf.len() as u64;
        if !(start >= self.buf_start && end <= buf_end) {
            let size = (len as usize)
                .max(BLOCK)
                .min((self.snapshot.len - start) as usize);
            self.file
                .seek(SeekFrom::Start(start))
                .map_err(|e| Error::io(&self.snapshot.path, e))?;
            self.buf.resize(size, 0);
            self.file
                .read_exact(&mut self.buf)
                .map_err(|e| Error::io(&self.snapshot.path, e))?;
            self.buf_start = start;
        }
        let from = (start - self.buf_start) as usize;
        Ok(&self.buf[from..from + len as usize])
    }

    /// Checks that the file did not change while it was being read.
    pub fn finish(self) -> Result<()> {
        self.snapshot.verify_unchanged()
    }
}

//! Exact evidence: the original bytes of an event plus surrounding lines (spec section 10.1,
//! `read_evidence`). Excerpts are still redacted by default when rendered.

use logscope_model::{EventRef, Result};

use crate::ingest::Snapshot;
use crate::store::index::EventIndex;

/// Maximum context lines on each side.
pub const MAX_CONTEXT_LINES: usize = 50;
/// How far before/after the event context lines are looked for.
const CONTEXT_WINDOW: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct ContextLine {
    pub line: u64,
    pub text: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Evidence {
    pub row: usize,
    pub raw: Vec<u8>,
    pub before: Vec<ContextLine>,
    pub after: Vec<ContextLine>,
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Reads the exact bytes of each referenced event and up to `context` lines around it.
/// Context is only given for whole records (segment 0); a window cut in the middle of a line
/// drops that partial line.
pub fn evidence(
    snapshot: &Snapshot,
    index: &EventIndex,
    refs: &[EventRef],
    context: usize,
) -> Result<Vec<Evidence>> {
    let context = context.min(MAX_CONTEXT_LINES);
    let mut out = Vec::with_capacity(refs.len());
    for reference in refs {
        let row = index.resolve(reference)?;
        let view = index.event(row);
        let start = view.byte_start();
        let end = start + u64::from(view.byte_len());
        let raw = snapshot.read_range(start, u64::from(view.byte_len()))?;
        let lines = view.lines(&raw);
        let (mut before, mut after) = (Vec::new(), Vec::new());
        if context > 0 && reference.segment == 0 {
            let from = start.saturating_sub(CONTEXT_WINDOW);
            let window = snapshot.read_range(from, start - from)?;
            // The window ends with the previous line's terminator.
            let body = window.strip_suffix(b"\n").unwrap_or(&window);
            let mut pieces: Vec<&[u8]> = body.split(|b| *b == b'\n').collect();
            if from > 0 && !pieces.is_empty() {
                pieces.remove(0); // possibly partial first line
            }
            if start > 0 {
                let take = pieces.len().min(context);
                for (i, piece) in pieces[pieces.len() - take..].iter().enumerate() {
                    before.push(ContextLine {
                        line: lines.start - (take - i) as u64,
                        text: strip_cr(piece).to_vec(),
                    });
                }
            }
            let to = (end + CONTEXT_WINDOW).min(snapshot.len);
            let window = snapshot.read_range(end, to - end)?;
            let rest = window
                .strip_prefix(b"\r\n")
                .or_else(|| window.strip_prefix(b"\n"))
                .unwrap_or(&[]);
            let mut pieces: Vec<&[u8]> = rest.split(|b| *b == b'\n').collect();
            if to < snapshot.len {
                pieces.pop(); // possibly partial last line
            } else if pieces.last().is_some_and(|p| p.is_empty()) {
                pieces.pop(); // trailing terminator at end of file
            }
            for (i, piece) in pieces.iter().take(context).enumerate() {
                after.push(ContextLine {
                    line: lines.end + 1 + i as u64,
                    text: strip_cr(piece).to_vec(),
                });
            }
        }
        out.push(Evidence {
            row,
            raw,
            before,
            after,
        });
    }
    Ok(out)
}

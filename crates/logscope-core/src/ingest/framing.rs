//! Découpage d'un flux d'octets en enregistrements (lignes) sans perte.
//!
//! Invariant : la somme, sur tous les enregistrements, de `span.byte_len + terminator_len`
//! est égale au nombre d'octets lus, et les plages se suivent sans trou ni chevauchement.
//! Une ligne plus longue que `max_record_len` est découpée en segments numérotés partageant le
//! même numéro de ligne. Les octets ne sont jamais modifiés : UTF-8 invalide et `\r` isolés
//! sont transmis tels quels.

use std::io::Read;
use std::path::Path;

use logscope_model::{CancelToken, Error, RawSpan, Result};
use serde::Serialize;

/// Options de découpage.
#[derive(Debug, Clone, Copy)]
pub struct FramingOptions {
    /// Taille des blocs lus.
    pub chunk_size: usize,
    /// Longueur maximale d'un enregistrement avant segmentation.
    pub max_record_len: usize,
}

impl Default for FramingOptions {
    fn default() -> Self {
        Self {
            chunk_size: 64 * 1024,
            max_record_len: 64 * 1024,
        }
    }
}

/// Enregistrement : une ligne, ou un segment de ligne trop longue.
#[derive(Debug, Clone, Copy)]
pub struct InputRecord<'a> {
    pub span: RawSpan,
    /// Numéro de ligne (à partir de 1).
    pub line: u64,
    /// Contenu, sans la terminaison.
    pub bytes: &'a [u8],
    /// 0 (fin de flux ou segment intermédiaire), 1 (`\n`) ou 2 (`\r\n`).
    pub terminator_len: u8,
}

/// Statistiques de découpage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FramingStats {
    pub bytes: u64,
    pub records: u64,
    pub lines: u64,
    pub segmented_lines: u64,
    pub crlf_lines: u64,
    pub empty_lines: u64,
    pub invalid_utf8_records: u64,
    pub unterminated_last_line: bool,
}

struct Framer<'f, F> {
    opts: FramingOptions,
    on_record: &'f mut F,
    stats: FramingStats,
    pending: Vec<u8>,
    pending_start: u64,
    segment: u16,
    /// Nombre de lignes terminées ; la ligne en cours porte le numéro `completed_lines + 1`.
    completed_lines: u64,
}

impl<F> Framer<'_, F>
where
    F: FnMut(InputRecord<'_>) -> Result<()>,
{
    fn emit(&mut self, start: u64, bytes: &[u8], terminator_len: u8, segment: u16) -> Result<()> {
        self.stats.records += 1;
        if std::str::from_utf8(bytes).is_err() {
            self.stats.invalid_utf8_records += 1;
        }
        let span = RawSpan {
            byte_start: start,
            byte_len: u32::try_from(bytes.len())
                .map_err(|_| Error::ResourceLimit("record longer than 4 GiB".into()))?,
            segment,
        };
        (self.on_record)(InputRecord {
            span,
            line: self.completed_lines + 1,
            bytes,
            terminator_len,
        })
    }

    /// Ajoute des octets d'une ligne non terminée et émet les segments pleins.
    fn push_partial(&mut self, data: &[u8], data_start: u64) -> Result<()> {
        if self.pending.is_empty() {
            self.pending_start = data_start;
        }
        self.pending.extend_from_slice(data);
        let max = self.opts.max_record_len;
        while self.pending.len() > max {
            let piece: Vec<u8> = self.pending.drain(..max).collect();
            let (start, segment) = (self.pending_start, self.segment);
            self.emit(start, &piece, 0, segment)?;
            self.pending_start += max as u64;
            self.segment = self
                .segment
                .checked_add(1)
                .ok_or_else(|| Error::ResourceLimit("line has more than 65535 segments".into()))?;
            if self.segment == 1 {
                self.stats.segmented_lines += 1;
            }
        }
        Ok(())
    }

    /// Termine la ligne courante dont le dernier fragment est `tail` (déjà hors `pending`).
    fn finish_line(&mut self, tail: &[u8], tail_start: u64) -> Result<()> {
        self.stats.lines += 1;
        if self.pending.is_empty() && self.segment == 0 && tail.len() <= self.opts.max_record_len {
            // Chemin sans copie : la ligne entière est dans le bloc courant.
            let (content, term) = split_cr(tail);
            self.count_line_kind(content, term);
            self.emit(tail_start, content, term, 0)?;
        } else {
            self.push_partial(tail, tail_start)?;
            let pending = std::mem::take(&mut self.pending);
            let (content, term) = split_cr(&pending);
            self.count_line_kind(content, term);
            let (start, segment) = (self.pending_start, self.segment);
            self.emit(start, content, term, segment)?;
            self.pending = pending;
            self.pending.clear();
        }
        self.segment = 0;
        self.completed_lines += 1;
        Ok(())
    }

    fn count_line_kind(&mut self, content: &[u8], term: u8) {
        if term == 2 {
            self.stats.crlf_lines += 1;
        }
        if content.is_empty() && self.segment == 0 {
            self.stats.empty_lines += 1;
        }
    }
}

/// Sépare un `\r` final (terminaison `\r\n`) du contenu d'une ligne terminée par `\n`.
fn split_cr(line: &[u8]) -> (&[u8], u8) {
    match line.last() {
        Some(b'\r') => (&line[..line.len() - 1], 2),
        _ => (line, 1),
    }
}

/// Découpe `reader` en enregistrements, transmis à `on_record` dans l'ordre du flux.
pub fn frame<R, F>(
    mut reader: R,
    opts: FramingOptions,
    cancel: &CancelToken,
    path_for_errors: &Path,
    mut on_record: F,
) -> Result<FramingStats>
where
    R: Read,
    F: FnMut(InputRecord<'_>) -> Result<()>,
{
    if opts.chunk_size == 0 || opts.max_record_len == 0 {
        return Err(Error::InvalidQuery(
            "chunk_size and max_record_len must be > 0".into(),
        ));
    }
    let mut framer = Framer {
        opts,
        on_record: &mut on_record,
        stats: FramingStats::default(),
        pending: Vec::new(),
        pending_start: 0,
        segment: 0,
        completed_lines: 0,
    };
    let mut chunk = vec![0u8; opts.chunk_size];
    let mut base = 0u64;
    loop {
        cancel.check()?;
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::io(path_for_errors, e)),
        };
        let mut pos = 0;
        while pos < n {
            match memchr::memchr(b'\n', &chunk[pos..n]) {
                Some(rel) => {
                    let end = pos + rel;
                    framer.finish_line(&chunk[pos..end], base + pos as u64)?;
                    pos = end + 1;
                }
                None => {
                    framer.push_partial(&chunk[pos..n], base + pos as u64)?;
                    pos = n;
                }
            }
        }
        base += n as u64;
        framer.stats.bytes = base;
    }
    if !framer.pending.is_empty() {
        // Dernière ligne sans terminaison : aucun octet n'est retiré, `\r` compris.
        framer.stats.lines += 1;
        framer.stats.unterminated_last_line = true;
        let pending = std::mem::take(&mut framer.pending);
        let (start, segment) = (framer.pending_start, framer.segment);
        framer.emit(start, &pending, 0, segment)?;
        framer.completed_lines += 1;
    }
    // `push_partial` laisse toujours au moins un octet en attente après segmentation : une
    // ligne segmentée non terminée est donc toujours émise par la branche ci-dessus.
    Ok(framer.stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Owned {
        start: u64,
        len: u32,
        segment: u16,
        line: u64,
        bytes: Vec<u8>,
        term: u8,
    }

    fn run(data: &[u8], chunk_size: usize, max_record_len: usize) -> (Vec<Owned>, FramingStats) {
        let mut out = Vec::new();
        let stats = frame(
            data,
            FramingOptions {
                chunk_size,
                max_record_len,
            },
            &CancelToken::new(),
            Path::new("<test>"),
            |r| {
                out.push(Owned {
                    start: r.span.byte_start,
                    len: r.span.byte_len,
                    segment: r.span.segment,
                    line: r.line,
                    bytes: r.bytes.to_vec(),
                    term: r.terminator_len,
                });
                Ok(())
            },
        )
        .unwrap();
        (out, stats)
    }

    /// Reconstruit le flux à partir des enregistrements.
    fn rebuild(records: &[Owned]) -> Vec<u8> {
        let mut out = Vec::new();
        for r in records {
            out.extend_from_slice(&r.bytes);
            match r.term {
                1 => out.push(b'\n'),
                2 => out.extend_from_slice(b"\r\n"),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn splits_lf_crlf_empty_and_unterminated() {
        let data = b"a\r\nbb\n\nccc";
        let (records, stats) = run(data, 4, 100);
        let lines: Vec<(&[u8], u8, u64)> = records
            .iter()
            .map(|r| (&r.bytes[..], r.term, r.line))
            .collect();
        assert_eq!(
            lines,
            [
                (&b"a"[..], 2, 1),
                (&b"bb"[..], 1, 2),
                (&b""[..], 1, 3),
                (&b"ccc"[..], 0, 4)
            ]
        );
        assert_eq!(records[1].start, 3);
        assert_eq!(stats.crlf_lines, 1);
        assert_eq!(stats.empty_lines, 1);
        assert_eq!(stats.lines, 4);
        assert!(stats.unterminated_last_line);
        assert_eq!(rebuild(&records), data);
    }

    #[test]
    fn segments_long_lines_with_shared_line_number() {
        let (records, stats) = run(b"0123456789\nxy\n", 3, 4);
        let segs: Vec<(u16, u64, &[u8])> = records
            .iter()
            .map(|r| (r.segment, r.line, &r.bytes[..]))
            .collect();
        assert_eq!(
            segs,
            [
                (0, 1, &b"0123"[..]),
                (1, 1, &b"4567"[..]),
                (2, 1, &b"89"[..]),
                (0, 2, &b"xy"[..])
            ]
        );
        assert_eq!(records[1].start, 4);
        assert_eq!(stats.segmented_lines, 1);
    }

    #[test]
    fn keeps_invalid_utf8_and_lone_cr() {
        let data = b"\xff\xfe\rx\n\r";
        let (records, stats) = run(data, 2, 100);
        assert_eq!(records[0].bytes, b"\xff\xfe\rx");
        assert_eq!(records[1].bytes, b"\r");
        assert_eq!(records[1].term, 0);
        assert_eq!(stats.invalid_utf8_records, 1);
        assert_eq!(rebuild(&records), data);
    }

    #[test]
    fn empty_input_has_no_record() {
        let (records, stats) = run(b"", 8, 8);
        assert!(records.is_empty());
        assert_eq!(stats, FramingStats::default());
    }

    #[test]
    fn honours_cancellation() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let result = frame(
            &b"abc\n"[..],
            FramingOptions::default(),
            &cancel,
            Path::new("x"),
            |_| Ok(()),
        );
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(400))]

        /// Aucune perte, aucun chevauchement, quels que soient le contenu, la taille des blocs
        /// et la longueur maximale.
        #[test]
        fn framing_is_lossless_and_contiguous(
            data in proptest::collection::vec(prop_oneof![Just(b'\n'), Just(b'\r'), any::<u8>()], 0..600),
            chunk_size in 1usize..40,
            max_record_len in 1usize..40,
        ) {
            let (records, stats) = run(&data, chunk_size, max_record_len);
            prop_assert_eq!(rebuild(&records), data.clone());
            prop_assert_eq!(stats.bytes, data.len() as u64);
            let mut expected_start = 0u64;
            for r in &records {
                prop_assert_eq!(r.start, expected_start);
                prop_assert_eq!(r.len as usize, r.bytes.len());
                prop_assert!(r.bytes.len() <= max_record_len.max(1) + 1);
                expected_start += u64::from(r.len) + u64::from(r.term);
            }
            prop_assert_eq!(expected_start, data.len() as u64);
        }

        /// Le découpage ne dépend pas de la taille des blocs lus.
        #[test]
        fn framing_is_independent_of_chunk_size(
            data in proptest::collection::vec(prop_oneof![Just(b'\n'), Just(b'\r'), any::<u8>()], 0..400),
            a in 1usize..50,
            b in 1usize..50,
            max_record_len in 1usize..30,
        ) {
            prop_assert_eq!(run(&data, a, max_record_len).0, run(&data, b, max_record_len).0);
        }
    }
}

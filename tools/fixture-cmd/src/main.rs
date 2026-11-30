//! `fixture-cmd` : commandes déterministes servant de référence aux tests de capture.
//!
//! Chaque mode produit des octets stdout/stderr et un code de sortie entièrement déterminés
//! par ses arguments, afin de comparer octet pour octet une capture `logscope run` à une
//! exécution native (spec sections 11.4, 15.2.1 et M5.1). Aucun mode ne lit l'environnement
//! ni l'horloge pour produire ses données.

use std::io::{self, Write};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "fixture-cmd",
    about = "Deterministic command fixtures for capture tests"
)]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Stream {
    Stdout,
    Stderr,
    Both,
}

#[derive(Debug, Subcommand)]
enum Mode {
    /// Alterne des lignes sur stdout et stderr, avec flush après chaque ligne.
    Interleave {
        #[arg(long, default_value_t = 1000)]
        lines: u64,
    },
    /// Produit exactement `bytes` octets de lignes de type logcat sur le(s) flux choisi(s).
    Flood {
        #[arg(long)]
        bytes: u64,
        #[arg(long, value_enum, default_value_t = Stream::Stdout)]
        stream: Stream,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Écrit quelques lignes puis se termine avec le code demandé.
    Exit {
        #[arg(long)]
        code: u8,
        #[arg(long, default_value_t = 3)]
        lines: u64,
    },
    /// Écrit des octets pseudo-aléatoires (NUL, UTF-8 invalide inclus) sur stdout.
    Binary {
        #[arg(long, default_value_t = 4096)]
        bytes: u64,
        #[arg(long, default_value_t = 7)]
        seed: u64,
    },
    /// Écrit une ligne toutes les `interval_ms` millisecondes (tests d'interruption).
    Slow {
        #[arg(long, default_value_t = 100)]
        lines: u64,
        #[arg(long, default_value_t = 100)]
        interval_ms: u64,
    },
    /// Imite FFmpeg : informations et progression avec retours chariot sur stderr, code 0.
    StderrInfo {
        #[arg(long, default_value_t = 50)]
        frames: u64,
    },
    /// Imite `cargo test` avec un test en échec ; code 101.
    FailingTest,
}

/// Générateur SplitMix64 : déterministe et identique sur toutes les plateformes.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const TAGS: &[&str] = &[
    "ActivityManager",
    "MediaCodec",
    "ExoPlayerImpl",
    "WifiStateMachine",
    "vndr_hal",
    "chatty",
];
const LEVELS: &[u8] = b"VDIWE";

fn flood_line(rng: &mut SplitMix64, index: u64) -> String {
    let ms = index * 7 + rng.below(5);
    let (s, ms) = (ms / 1000, ms % 1000);
    let (m, s) = (s / 60, s % 60);
    let (h, m) = (m / 60, m % 60);
    let tag = TAGS[rng.below(TAGS.len() as u64) as usize];
    let level = LEVELS[rng.below(LEVELS.len() as u64) as usize] as char;
    format!(
        "11-20 {:02}:{:02}:{:02}.{:03} {:5} {:5} {} {:<8}: fixture line {} value={}\n",
        10 + h % 14,
        m,
        s,
        ms,
        1000 + rng.below(50),
        1000 + rng.below(400),
        level,
        tag,
        index,
        rng.next() % 1_000_000
    )
}

/// Écrit exactement `total` octets, la dernière ligne étant tronquée si nécessaire.
fn write_flood(out: &mut dyn Write, total: u64, seed: u64) -> io::Result<()> {
    let mut rng = SplitMix64(seed);
    let mut written = 0u64;
    let mut index = 0u64;
    while written < total {
        let line = flood_line(&mut rng, index);
        let remaining = (total - written) as usize;
        let bytes = &line.as_bytes()[..line.len().min(remaining)];
        out.write_all(bytes)?;
        written += bytes.len() as u64;
        index += 1;
    }
    out.flush()
}

fn run(mode: Mode) -> io::Result<u8> {
    let stdout = io::stdout();
    let stderr = io::stderr();
    match mode {
        Mode::Interleave { lines } => {
            let (mut out, mut err) = (stdout.lock(), stderr.lock());
            for i in 0..lines {
                if i % 2 == 0 {
                    writeln!(out, "out {i}")?;
                    out.flush()?;
                } else {
                    writeln!(err, "err {i}")?;
                    err.flush()?;
                }
            }
            Ok(0)
        }
        Mode::Flood {
            bytes,
            stream,
            seed,
        } => {
            match stream {
                Stream::Stdout => write_flood(&mut stdout.lock(), bytes, seed)?,
                Stream::Stderr => write_flood(&mut stderr.lock(), bytes, seed)?,
                Stream::Both => {
                    // Les deux flux sont écrits en parallèle pour exercer le drainage concurrent.
                    let t =
                        thread::spawn(move || write_flood(&mut io::stderr().lock(), bytes, !seed));
                    write_flood(&mut stdout.lock(), bytes, seed)?;
                    t.join()
                        .map_err(|_| io::Error::other("stderr writer panicked"))??;
                }
            }
            Ok(0)
        }
        Mode::Exit { code, lines } => {
            let (mut out, mut err) = (stdout.lock(), stderr.lock());
            for i in 0..lines {
                writeln!(out, "step {i} done")?;
            }
            writeln!(err, "exiting with code {code}")?;
            Ok(code)
        }
        Mode::Binary { bytes, seed } => {
            let mut rng = SplitMix64(seed);
            let mut out = stdout.lock();
            let mut buf = Vec::with_capacity(bytes as usize);
            for i in 0..bytes {
                // Garantit la présence de NUL et de séquences UTF-8 invalides.
                let b = match i % 64 {
                    0 => 0x00,
                    1 => 0xC3,
                    2 => 0x28,
                    3 => 0xFF,
                    _ => (rng.next() & 0xFF) as u8,
                };
                buf.push(b);
            }
            out.write_all(&buf)?;
            out.flush()?;
            Ok(0)
        }
        Mode::Slow { lines, interval_ms } => {
            let mut out = stdout.lock();
            for i in 0..lines {
                writeln!(out, "tick {i}")?;
                out.flush()?;
                thread::sleep(Duration::from_millis(interval_ms));
            }
            Ok(0)
        }
        Mode::StderrInfo { frames } => {
            let mut err = stderr.lock();
            writeln!(err, "ffmpeg version fixture Copyright (c) fixture")?;
            writeln!(err, "Input #0, mpegts, from 'input.ts':")?;
            writeln!(
                err,
                "  Duration: 00:00:10.00, start: 1.400000, bitrate: 4000 kb/s"
            )?;
            for f in 0..frames {
                write!(
                    err,
                    "frame={f:5} fps= 25 q=28.0 size={:8}kB time=00:00:{:02}.{:02} speed=1.0x\r",
                    f * 12,
                    f / 25,
                    (f % 25) * 4
                )?;
            }
            writeln!(err)?;
            writeln!(err, "video:{}kB audio:0kB subtitle:0kB", frames * 12)?;
            err.flush()?;
            Ok(0)
        }
        Mode::FailingTest => {
            let mut out = stdout.lock();
            writeln!(out, "running 3 tests")?;
            writeln!(out, "test parser::tests::parses_threadtime ... ok")?;
            writeln!(out, "test parser::tests::keeps_invalid_utf8 ... FAILED")?;
            writeln!(out, "test store::tests::offsets_are_stable ... ok")?;
            writeln!(out)?;
            writeln!(out, "failures:")?;
            writeln!(out)?;
            writeln!(out, "---- parser::tests::keeps_invalid_utf8 stdout ----")?;
            writeln!(
                out,
                "thread 'parser::tests::keeps_invalid_utf8' panicked at src/parser.rs:42:9:"
            )?;
            writeln!(out, "assertion `left == right` failed")?;
            writeln!(out, "  left: 17")?;
            writeln!(out, " right: 18")?;
            writeln!(out)?;
            writeln!(
                out,
                "test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out"
            )?;
            out.flush()?;
            let mut err = stderr.lock();
            writeln!(err, "error: test failed, to rerun pass `--lib`")?;
            Ok(101)
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.mode) {
        Ok(code) => ExitCode::from(code),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(141),
        Err(err) => {
            let _ = writeln!(io::stderr(), "fixture-cmd: {err}");
            ExitCode::from(2)
        }
    }
}

//! The statement around a source match, for C-like languages (Kotlin, Java, C, C++, Rust): a
//! small tokenizer, the call (or Rust macro) enclosing the matched string literal, the logging
//! API that call belongs to, and the message template of its argument.
//!
//! This is a lexical reading of a window of lines, not a parser: macros, generated code and
//! unusual layouts can defeat it, and the callers report what was recognised.

use logscope_model::Severity;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Kotlin,
    Java,
    C,
    Cpp,
    Rust,
    Other,
}

impl Language {
    pub fn of(path: &str) -> Self {
        let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("kt" | "kts") => Language::Kotlin,
            Some("java") => Language::Java,
            Some("c" | "h") => Language::C,
            Some("cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "inl") => Language::Cpp,
            Some("rs") => Language::Rust,
            _ => Language::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    /// String literal, its raw content between the quotes.
    Str(String),
    Ident(String),
    Punct(&'static str),
    Other,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub start: usize,
    pub end: usize,
}

const PUNCT2: [&str; 4] = ["::", "->", "<<", "?."];
const PUNCT1: &str = "()[]{},;.+=<>:?!&|*/-%^~#@";

/// Tokens of `src`; comments and whitespace are skipped.
pub fn tokenize(src: &str, lang: Language) -> Vec<Token> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"//") {
            i = memchr::memchr(b'\n', &b[i..]).map_or(b.len(), |p| i + p);
            continue;
        }
        if b[i..].starts_with(b"/*") {
            i = memchr::memmem::find(&b[i + 2..], b"*/").map_or(b.len(), |p| i + 2 + p + 2);
            continue;
        }
        if b[i..].starts_with(b"\"\"\"") && lang == Language::Kotlin {
            let end = memchr::memmem::find(&b[i + 3..], b"\"\"\"").map_or(b.len(), |p| i + 3 + p);
            out.push(Token {
                tok: Tok::Str(src[i + 3..end].to_owned()),
                start,
                end: (end + 3).min(b.len()),
            });
            i = (end + 3).min(b.len());
            continue;
        }
        if c == b'"' {
            let end = string_end(b, i + 1, lang);
            out.push(Token {
                tok: Tok::Str(src[i + 1..end].to_owned()),
                start,
                end: (end + 1).min(b.len()),
            });
            i = (end + 1).min(b.len());
            continue;
        }
        if c == b'\'' && lang == Language::Rust {
            // A char literal (`'x'`, `'\n'`), or a lifetime or label (`'a`, `'static`).
            let next = src[i + 1..].chars().next();
            i += 1;
            if b.get(i) == Some(&b'\\') {
                i += 2;
                while i < b.len() && b[i] != b'\'' && b[i] != b'\n' && i - start < 12 {
                    i += 1;
                }
                i = (i + 1).min(b.len());
            } else if let Some(ch) = next
                && b.get(i + ch.len_utf8()) == Some(&b'\'')
            {
                i += ch.len_utf8() + 1;
            } else {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
            }
            out.push(Token {
                tok: Tok::Other,
                start,
                end: i,
            });
            continue;
        }
        if c == b'\'' {
            i += 1;
            while i < b.len() && b[i] != b'\'' && b[i] != b'\n' && i - start < 10 {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
            out.push(Token {
                tok: Tok::Other,
                start,
                end: i,
            });
            continue;
        }
        if lang == Language::Rust
            && let Some((content, end)) = rust_string(src, i)
        {
            out.push(Token {
                tok: Tok::Str(content),
                start,
                end,
            });
            i = end;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            out.push(Token {
                tok: Tok::Ident(src[start..i].to_owned()),
                start,
                end: i,
            });
            continue;
        }
        if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_') {
                i += 1;
            }
            out.push(Token {
                tok: Tok::Other,
                start,
                end: i,
            });
            continue;
        }
        if let Some(p) = PUNCT2.iter().find(|p| b[i..].starts_with(p.as_bytes())) {
            i += 2;
            out.push(Token {
                tok: Tok::Punct(p),
                start,
                end: i,
            });
            continue;
        }
        i += src[i..].chars().next().map_or(1, char::len_utf8);
        let tok = PUNCT1
            .find(c as char)
            .filter(|_| c.is_ascii())
            .map_or(Tok::Other, |p| Tok::Punct(&PUNCT1[p..p + 1]));
        out.push(Token { tok, start, end: i });
    }
    out
}

/// End of a string literal starting at `i` (index of its closing quote, or of the line end
/// when unterminated; Rust strings span lines). Kotlin `${...}` templates may hold quotes.
fn string_end(b: &[u8], mut i: usize, lang: Language) -> usize {
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i,
            b'\n' if lang != Language::Rust => return i,
            b'$' if lang == Language::Kotlin && b.get(i + 1) == Some(&b'{') => {
                let mut depth = 0;
                while i < b.len() && b[i] != b'\n' {
                    match b[i] {
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    b.len().min(i)
}

/// A Rust string with a prefix at `i`: `b"..."`, `c"..."`, or raw `r"..."`, `r#"..."#`,
/// `br"..."`. Returns its content and end. Backslashes of a raw string are doubled, so that
/// [`literal`] keeps them as text.
fn rust_string(src: &str, i: usize) -> Option<(String, usize)> {
    let b = src.as_bytes();
    let mut j = i;
    if matches!(b.get(j), Some(b'b' | b'c')) {
        j += 1;
    }
    let raw = b.get(j) == Some(&b'r');
    if raw {
        j += 1;
    }
    if j == i {
        return None;
    }
    if raw {
        let hashes = b[j..].iter().take_while(|c| **c == b'#').count();
        j += hashes;
        if b.get(j) != Some(&b'"') {
            return None;
        }
        let close = format!("\"{}", "#".repeat(hashes));
        let end =
            memchr::memmem::find(&b[j + 1..], close.as_bytes()).map_or(b.len(), |p| j + 1 + p);
        return Some((
            src[j + 1..end].replace('\\', "\\\\"),
            (end + close.len()).min(b.len()),
        ));
    }
    if b.get(j) != Some(&b'"') {
        return None;
    }
    let end = string_end(b, j + 1, Language::Rust);
    Some((src[j + 1..end].to_owned(), (end + 1).min(b.len())))
}

/// A call: its callee chain (identifiers, outermost first), argument token ranges, and the
/// string literal of a chained `.tag("...")` call (Timber).
#[derive(Debug, Clone)]
pub struct Call {
    pub chain: Vec<String>,
    pub start: usize,
    pub args: Vec<std::ops::Range<usize>>,
    pub chained_tag: Option<String>,
    /// For a C++ stream logger (`LOG(WARNING) << ...`), the index of the first `<<` operand in
    /// `args`, after the logger's own arguments.
    pub stream: Option<usize>,
    /// A Rust macro (`info!(...)`).
    pub bang: bool,
}

impl Call {
    pub fn name(&self) -> String {
        self.chain.join(".")
    }

    pub fn method(&self) -> &str {
        self.chain.last().map_or("", String::as_str)
    }

    pub fn receiver(&self) -> &str {
        self.chain
            .len()
            .checked_sub(2)
            .map_or("", |i| self.chain[i].as_str())
    }
}

fn is(t: &Token, p: &str) -> bool {
    matches!(&t.tok, Tok::Punct(q) if *q == p)
}

/// Keywords that may precede `!(` without naming a macro (`if !(a && b)`).
const NOT_MACROS: [&str; 8] = ["if", "while", "match", "return", "in", "else", "let", "as"];

/// The callee of the `(` at `open`: the identifier before it, or before `!` for a Rust macro.
fn callee(toks: &[Token], open: usize) -> Option<(usize, bool)> {
    let prev = open.checked_sub(1)?;
    if is(&toks[prev], "!")
        && let Some(name) = prev.checked_sub(1)
        && let Tok::Ident(id) = &toks[name].tok
        && !NOT_MACROS.contains(&id.as_str())
    {
        return Some((name, true));
    }
    Some((prev, false))
}

/// Index of the `(` matching the `)` at `close`, walking backwards.
fn open_of(toks: &[Token], close: usize) -> Option<usize> {
    let mut depth = 0;
    for j in (0..=close).rev() {
        if is(&toks[j], ")") {
            depth += 1;
        } else if is(&toks[j], "(") {
            depth -= 1;
            if depth == 0 {
                return Some(j);
            }
        }
    }
    None
}

/// The callee chain ending at token `name` (an identifier before `(`).
fn chain_at(toks: &[Token], name: usize) -> Option<(Vec<String>, usize, Option<String>)> {
    let Tok::Ident(id) = &toks[name].tok else {
        return None;
    };
    let mut chain = vec![id.clone()];
    let mut start = name;
    let mut tag = None;
    let mut k = name;
    while k >= 2 && [".", "::", "->", "?."].iter().any(|p| is(&toks[k - 1], p)) {
        match &toks[k - 2].tok {
            Tok::Ident(id) => {
                chain.insert(0, id.clone());
                k -= 2;
            }
            Tok::Punct(")") => {
                let open = open_of(toks, k - 2)?;
                let Some(Tok::Ident(inner)) = open.checked_sub(1).map(|i| &toks[i].tok) else {
                    break;
                };
                if inner == "tag" {
                    tag = toks[open..k - 2].iter().find_map(|t| match &t.tok {
                        Tok::Str(s) => Some(s.clone()),
                        _ => None,
                    });
                }
                chain.insert(0, inner.clone());
                k = open - 1;
            }
            _ => break,
        }
        start = k;
    }
    Some((chain, start, tag))
}

/// Depth-0 argument ranges between `open` (a `(`) and its `)`, or the window's end.
fn args_of(toks: &[Token], open: usize) -> (Vec<std::ops::Range<usize>>, usize) {
    let mut args = Vec::new();
    let (mut depth, mut from) = (0i32, open + 1);
    for (j, t) in toks.iter().enumerate().skip(open + 1) {
        if is(t, "(") || is(t, "[") || is(t, "{") {
            depth += 1;
        } else if is(t, ")") || is(t, "]") || is(t, "}") {
            if depth == 0 {
                if j > from {
                    args.push(from..j);
                }
                return (args, j);
            }
            depth -= 1;
        } else if depth == 0 && is(t, ",") {
            args.push(from..j);
            from = j + 1;
        }
    }
    if toks.len() > from {
        args.push(from..toks.len());
    }
    (args, toks.len())
}

/// Every call in `toks`, in order (stream loggers excluded).
pub fn calls_in(toks: &[Token]) -> Vec<Call> {
    let mut out = Vec::new();
    for j in 1..toks.len() {
        if is(&toks[j], "(")
            && let Some((name, bang)) = callee(toks, j)
            && let Some((chain, start, chained_tag)) = chain_at(toks, name)
        {
            let (args, _) = args_of(toks, j);
            out.push(Call {
                chain,
                start,
                args,
                chained_tag,
                stream: None,
                bang,
            });
        }
    }
    out
}

/// The calls enclosing token `at`, innermost first, up to the statement's start.
pub fn enclosing_calls(toks: &[Token], at: usize) -> Vec<Call> {
    let mut calls = Vec::new();
    let mut depth = 0;
    let mut j = at;
    while j > 0 {
        j -= 1;
        let t = &toks[j];
        if is(t, ")") || is(t, "]") {
            depth += 1;
        } else if is(t, "[") {
            if depth > 0 {
                depth -= 1;
            }
        } else if is(t, "(") {
            if depth > 0 {
                depth -= 1;
                continue;
            }
            if j == 0 {
                break;
            }
            if let Some((name, bang)) = callee(toks, j)
                && let Some((chain, start, chained_tag)) = chain_at(toks, name)
            {
                let (args, _) = args_of(toks, j);
                calls.push(Call {
                    chain,
                    start,
                    args,
                    chained_tag,
                    stream: None,
                    bang,
                });
                j = start;
            }
        } else if depth == 0 && (is(t, ";") || is(t, "{") || is(t, "}")) {
            break;
        }
    }
    if calls.is_empty() {
        calls.extend(stream_call(toks, j, at));
    }
    calls
}

/// `LOG(WARNING) << "text" << value;` or `std::cerr << ...`: a statement starting at
/// `from` whose `<<` operands hold token `at`.
fn stream_call(toks: &[Token], from: usize, at: usize) -> Option<Call> {
    let from = if is(&toks[from], ";") || is(&toks[from], "{") || is(&toks[from], "}") {
        from + 1
    } else {
        from
    };
    let shift = (from..at).find(|&k| is(&toks[k], "<<"))?;
    // The logger expression before the first `<<`: identifiers, `::` and one call.
    let mut chain = Vec::new();
    let mut args = Vec::new();
    let mut k = from;
    while k < shift {
        match &toks[k].tok {
            Tok::Ident(id) => chain.push(id.clone()),
            Tok::Punct("(") => {
                let (a, close) = args_of(toks, k);
                args = a;
                k = close;
            }
            _ => {}
        }
        k += 1;
    }
    if chain.is_empty() {
        return None;
    }
    let mut operands = Vec::new();
    let mut start = shift + 1;
    let mut depth = 0;
    for (j, t) in toks.iter().enumerate().skip(shift + 1) {
        if is(t, "(") {
            depth += 1;
        } else if is(t, ")") {
            depth -= 1;
        }
        if depth == 0 && (is(t, "<<") || is(t, ";")) {
            operands.push(start..j);
            start = j + 1;
            if is(t, ";") {
                break;
            }
        }
    }
    if start < toks.len() && operands.last().is_none_or(|r| r.end < start) {
        operands.push(start..toks.len());
    }
    // The logger's own arguments come first (the severity of `LOG(WARNING)`).
    let mut all = args;
    let first = all.len();
    all.extend(operands);
    Some(Call {
        chain,
        start: from,
        args: all,
        chained_tag: None,
        stream: Some(first),
        bang: false,
    })
}

/// A recognised logging API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Api {
    pub name: &'static str,
    pub level: Option<Severity>,
    /// Argument holding the tag, when the API takes one.
    pub tag_arg: Option<usize>,
}

fn level_word(w: &str) -> Option<Severity> {
    Some(match w.to_ascii_lowercase().as_str() {
        "v" | "verbose" | "trace" | "finest" | "finer" => Severity::Trace,
        "d" | "debug" | "fine" | "config" => Severity::Debug,
        "i" | "info" | "notice" => Severity::Info,
        "w" | "warn" | "warning" => Severity::Warn,
        "e" | "error" | "err" | "severe" => Severity::Error,
        "wtf" | "fatal" | "critical" | "crit" | "assert" | "emerg" | "alert" | "dfatal" => {
            Severity::Fatal
        }
        _ => return None,
    })
}

/// The identifiers of an argument.
fn idents<'a>(toks: &'a [Token], range: &std::ops::Range<usize>) -> impl Iterator<Item = &'a str> {
    toks[range.clone()].iter().filter_map(|t| match &t.tok {
        Tok::Ident(s) => Some(s.as_str()),
        _ => None,
    })
}

/// Level named by a priority constant in an argument (`ANDROID_LOG_WARN`, `LOG_ERR`,
/// `Level.WARNING`, `WARNING`).
fn level_arg(toks: &[Token], call: &Call, i: usize) -> Option<Severity> {
    let range = call.args.get(i)?;
    let last = idents(toks, range).last()?;
    let word = last
        .trim_start_matches("ANDROID_LOG_")
        .trim_start_matches("LOG_");
    level_word(word)
}

fn logger_like(receiver: &str) -> bool {
    let r = receiver.to_ascii_lowercase();
    r.ends_with("log") || r.ends_with("logger")
}

/// The logging API of a call, if it is one.
pub fn classify(toks: &[Token], call: &Call) -> Option<Api> {
    let method = call.method();
    let receiver = call.receiver();
    let api = |name, level, tag_arg| {
        Some(Api {
            name,
            level,
            tag_arg,
        })
    };
    if call.bang {
        // Rust: the `log` and `tracing` macros, bare or qualified, and the print macros.
        let crate_name = if receiver == "tracing" {
            "tracing"
        } else {
            "log"
        };
        if call.chain.len() == 1 || matches!(receiver, "log" | "tracing") {
            if matches!(method, "trace" | "debug" | "info" | "warn" | "error") {
                return api(crate_name, level_word(method), None);
            }
            if method == "event" || method == "log" {
                return api(crate_name, level_arg(toks, call, 0), None);
            }
        }
        return match method {
            "println" | "eprintln" | "print" | "eprint" => api("print", None, None),
            "panic" => api("panic", None, None),
            _ => None,
        };
    }
    if call.stream.is_some() {
        return match call.chain.first().map(String::as_str) {
            Some("LOG" | "PLOG" | "DLOG" | "DPLOG" | "LOG_IF" | "LOG_EVERY_N") => {
                api("LOG", level_arg(toks, call, 0), None)
            }
            Some("VLOG" | "DVLOG") => api("LOG", Some(Severity::Debug), None),
            Some("std") if matches!(method, "cerr" | "cout" | "clog") => api("stream", None, None),
            _ => None,
        };
    }
    if matches!(receiver, "Log" | "Slog" | "Rlog")
        && matches!(method, "v" | "d" | "i" | "w" | "e" | "wtf")
    {
        return api("android.util.Log", level_word(method), Some(0));
    }
    if receiver == "Log" && method == "println" {
        return api("android.util.Log", level_arg(toks, call, 0), Some(1));
    }
    if call.chain.first().is_some_and(|c| c == "Timber")
        && matches!(method, "v" | "d" | "i" | "w" | "e" | "wtf")
    {
        return api("Timber", level_word(method), None);
    }
    if call.chain.len() == 1 {
        let level = method
            .strip_prefix("ALOG")
            .or_else(|| method.strip_prefix("SLOG"))
            .or_else(|| method.strip_prefix("RLOG"))
            .filter(|l| l.len() == 1)
            .and_then(level_word);
        if level.is_some() {
            return api("ALOG", level, None);
        }
        return match method {
            "__android_log_print" | "__android_log_write" | "__android_log_vprint" => {
                api("__android_log_print", level_arg(toks, call, 0), Some(1))
            }
            "syslog" => api("syslog", level_arg(toks, call, 0), None),
            "printf" | "fprintf" | "puts" | "println" | "print" | "NSLog" => {
                api("print", None, None)
            }
            _ => None,
        };
    }
    if matches!(receiver, "out" | "err") && call.chain.first().is_some_and(|c| c == "System") {
        return api("print", None, None);
    }
    if receiver == "spdlog" || logger_like(receiver) {
        if method == "log" {
            return api("logger", level_arg(toks, call, 0), None);
        }
        if let Some(level) = level_word(method).filter(|_| method.len() > 1) {
            return api("logger", Some(level), None);
        }
    }
    None
}

/// Calls whose first string argument is the message's format.
pub fn is_formatter(call: &Call) -> bool {
    matches!(
        call.method(),
        "format" | "format_args" | "StringPrintf" | "StrFormat" | "sprintf" | "snprintf"
    )
}

/// A part of a message template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Hole,
}

/// The template of the argument tokens `range`: string literals as text, everything else
/// (and placeholders inside literals) as holes.
pub fn template(toks: &[Token], range: std::ops::Range<usize>, lang: Language) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut depth = 0;
    let mut hole = false;
    let mut j = range.start;
    while j < range.end {
        let t = &toks[j];
        if is(t, "(") {
            depth += 1;
        } else if is(t, ")") {
            depth -= 1;
        } else if depth == 0 {
            match &t.tok {
                Tok::Str(raw) => {
                    if hole {
                        pieces.push(Piece::Hole);
                        hole = false;
                    }
                    pieces.extend(literal(raw, lang));
                }
                Tok::Ident(id) if id.starts_with("PRI") => {
                    // `"%" PRId64`: the conversion is split by the format macro.
                    if let Some(Piece::Text(text)) = pieces.last_mut()
                        && text.ends_with('%')
                    {
                        text.pop();
                    }
                    hole = true;
                }
                Tok::Ident(_) => {
                    // An identifier chain, a call when `(` follows.
                    let mut end = j + 1;
                    while end + 1 < range.end
                        && [".", "::", "->", "?."].iter().any(|p| is(&toks[end], p))
                        && matches!(toks[end + 1].tok, Tok::Ident(_))
                    {
                        end += 2;
                    }
                    // `format!(...)`: a Rust macro.
                    let bang =
                        end + 1 < range.end && is(&toks[end], "!") && is(&toks[end + 1], "(");
                    let open = if bang { end + 1 } else { end };
                    if open < range.end && is(&toks[open], "(") {
                        let (args, close) = args_of(toks, open);
                        let chain = toks[j..end]
                            .iter()
                            .filter_map(|t| match &t.tok {
                                Tok::Ident(s) => Some(s.clone()),
                                _ => None,
                            })
                            .collect();
                        let call = Call {
                            chain,
                            start: j,
                            args: Vec::new(),
                            chained_tag: None,
                            stream: None,
                            bang,
                        };
                        // A formatter's first string argument is the format.
                        let format = args
                            .into_iter()
                            .find(|a| toks[a.clone()].iter().any(|t| matches!(t.tok, Tok::Str(_))));
                        match format.filter(|_| is_formatter(&call)) {
                            Some(format) => {
                                if hole {
                                    pieces.push(Piece::Hole);
                                    hole = false;
                                }
                                pieces.extend(template(toks, format, lang));
                            }
                            None => hole = true,
                        }
                        j = close + 1;
                    } else {
                        hole = true;
                        j = end;
                    }
                    continue;
                }
                Tok::Punct("+" | "<<") => {}
                Tok::Punct(".") => {
                    // `"...".format(x)` (Kotlin), `"...".formatted(x)` (Java): skip the call.
                    if let Some(Tok::Ident(_)) = toks.get(j + 1).map(|t| &t.tok)
                        && toks.get(j + 2).is_some_and(|t| is(t, "("))
                    {
                        let (_, close) = args_of(toks, j + 2);
                        j = close + 1;
                        continue;
                    }
                    hole = true;
                }
                _ => hole = true,
            }
        }
        j += 1;
    }
    if hole {
        pieces.push(Piece::Hole);
    }
    merge(pieces)
}

fn merge(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for p in pieces {
        match (out.last_mut(), p) {
            (Some(Piece::Text(a)), Piece::Text(b)) => a.push_str(&b),
            (Some(Piece::Hole), Piece::Hole) => {}
            (_, Piece::Text(t)) if t.is_empty() => {}
            (_, p) => out.push(p),
        }
    }
    out
}

/// A string literal's content: escapes decoded, placeholders as holes (printf `%d`,
/// slf4j `{}`, fmt `{:x}` in C++ and Rust, Kotlin `$name` and `${expr}`).
pub fn literal(raw: &str, lang: Language) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let flush = |text: &mut String, pieces: &mut Vec<Piece>| {
        pieces.push(Piece::Text(std::mem::take(text)));
        pieces.push(Piece::Hole);
    };
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\\' => {
                i += 1;
                match next {
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some('r') => text.push('\r'),
                    Some('0') => text.push('\0'),
                    Some('u') if lang == Language::Rust => {
                        // `\u{1F600}`
                        if chars.get(i + 1) == Some(&'{')
                            && let Some(n) = chars[i + 1..].iter().position(|c| *c == '}')
                        {
                            let hex: String = chars[i + 2..i + 1 + n].iter().collect();
                            if let Some(ch) =
                                u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                            {
                                text.push(ch);
                            }
                            i += n + 1;
                        }
                    }
                    Some('x') if lang == Language::Rust => {
                        let hex: String = chars.iter().skip(i + 1).take(2).collect();
                        if let Some(ch) = u8::from_str_radix(&hex, 16).ok().map(char::from) {
                            text.push(ch);
                            i += 2;
                        }
                    }
                    Some('\n') if lang == Language::Rust => {
                        // A line continuation drops the next line's indentation.
                        while chars.get(i + 1).is_some_and(|c| c.is_whitespace()) {
                            i += 1;
                        }
                    }
                    Some('u') => {
                        let hex: String = chars.iter().skip(i + 1).take(4).collect();
                        if let Some(ch) =
                            u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                        {
                            text.push(ch);
                            i += 4;
                        }
                    }
                    Some(ch) => text.push(ch),
                    None => {}
                }
            }
            '$' if lang == Language::Kotlin && next == Some('{') => {
                let mut depth = 0;
                while i < chars.len() {
                    match chars[i] {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                flush(&mut text, &mut pieces);
            }
            '$' if lang == Language::Kotlin
                && next.is_some_and(|n| n.is_alphabetic() || n == '_') =>
            {
                i += 1;
                while chars
                    .get(i + 1)
                    .is_some_and(|n| n.is_alphanumeric() || *n == '_')
                {
                    i += 1;
                }
                flush(&mut text, &mut pieces);
            }
            '%' if next == Some('%') && lang != Language::Rust => {
                text.push('%');
                i += 1;
            }
            '%' if lang != Language::Rust => match printf_len(&chars[i + 1..]) {
                Some(n) => {
                    flush(&mut text, &mut pieces);
                    i += n;
                }
                None => text.push('%'),
            },
            '{' if next == Some('}') && lang != Language::C => {
                flush(&mut text, &mut pieces);
                i += 1;
            }
            '{' | '}' if matches!(lang, Language::Cpp | Language::Rust) && next == Some(c) => {
                text.push(c);
                i += 1;
            }
            '{' if matches!(lang, Language::Cpp | Language::Rust) => {
                let close = chars[i + 1..].iter().take(16).position(|c| *c == '}');
                match close {
                    Some(n)
                        if chars[i + 1..i + 1 + n]
                            .iter()
                            .all(|c| c.is_ascii_alphanumeric() || ":.<>^+#- _?$*".contains(*c)) =>
                    {
                        flush(&mut text, &mut pieces);
                        i += n + 1;
                    }
                    _ => text.push('{'),
                }
            }
            _ => text.push(c),
        }
        i += 1;
    }
    pieces.push(Piece::Text(text));
    merge(pieces)
}

/// Length of a printf conversion after `%`: flags, width, precision, length, conversion.
fn printf_len(s: &[char]) -> Option<usize> {
    let mut i = 0;
    while s.get(i).is_some_and(|c| "-+ #0'".contains(*c)) {
        i += 1;
    }
    while s
        .get(i)
        .is_some_and(|c| c.is_ascii_digit() || *c == '*' || *c == '.')
    {
        i += 1;
    }
    while s.get(i).is_some_and(|c| "hlLqjzt".contains(*c)) {
        i += 1;
    }
    s.get(i)
        .filter(|c| "diouxXeEfFgGaAcspn@b".contains(**c))
        .map(|_| i + 1)
}

/// How a message matches a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum TemplateMatch {
    /// The whole message has the template's form.
    Full,
    /// Only some of the template's texts (of 3 bytes or more) appear, in order.
    Partial { matched: usize, total: usize },
}

pub fn matches(pieces: &[Piece], message: &str) -> TemplateMatch {
    let message = message.trim();
    let mut pattern = String::from("(?s)^");
    for p in pieces {
        match p {
            Piece::Text(t) => pattern.push_str(&regex::escape(t)),
            Piece::Hole => pattern.push_str(".*?"),
        }
    }
    pattern.push('$');
    if pieces.iter().any(|p| matches!(p, Piece::Text(_)))
        && regex::RegexBuilder::new(&pattern)
            .size_limit(1 << 20)
            .build()
            .is_ok_and(|r| r.is_match(message))
    {
        return TemplateMatch::Full;
    }
    let texts: Vec<&str> = pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Text(t) if t.trim().len() >= 3 => Some(t.trim()),
            _ => None,
        })
        .collect();
    let mut at = 0;
    let mut matched = 0;
    for t in &texts {
        if let Some(p) = message[at..].find(t) {
            at += p + t.len();
            matched += 1;
        }
    }
    TemplateMatch::Partial {
        matched,
        total: texts.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_around(src: &str, lang: Language, needle: &str) -> (Vec<Token>, Vec<Call>, usize) {
        let toks = tokenize(src, lang);
        let at = src.find(needle).unwrap();
        let i = toks
            .iter()
            .position(|t| t.start <= at && at < t.end)
            .unwrap();
        let calls = enclosing_calls(&toks, i);
        (toks, calls, i)
    }

    fn arg_template(src: &str, lang: Language, needle: &str) -> (Option<Api>, Vec<Piece>) {
        let (toks, calls, i) = call_around(src, lang, needle);
        let inner = &calls[0];
        let arg = inner.args.iter().find(|a| a.contains(&i)).unwrap().clone();
        let api = calls.iter().find_map(|c| classify(&toks, c));
        (api, template(&toks, arg, lang))
    }

    use Piece::{Hole, Text};

    #[test]
    fn android_log_with_kotlin_template() {
        let (api, t) = arg_template(
            "Log.w(TAG, \"Request failed url=$url ${err.name} retry=${n}/3\")",
            Language::Kotlin,
            "Request",
        );
        let api = api.unwrap();
        assert_eq!(
            (api.name, api.level),
            ("android.util.Log", Some(Severity::Warn))
        );
        assert_eq!(
            t,
            [
                Text("Request failed url=".into()),
                Hole,
                Text(" ".into()),
                Hole,
                Text(" retry=".into()),
                Hole,
                Text("/3".into())
            ]
        );
        assert_eq!(
            matches(
                &t,
                "Request failed url=https://x/seg_15.m4s TIMEOUT retry=1/3"
            ),
            TemplateMatch::Full
        );
    }

    #[test]
    fn java_concatenation_and_string_format() {
        let (api, t) = arg_template(
            "logger.warn(\"pool \" + name + \" exhausted\", e);",
            Language::Java,
            "exhausted",
        );
        assert_eq!(api.unwrap().level, Some(Severity::Warn));
        assert_eq!(t, [Text("pool ".into()), Hole, Text(" exhausted".into())]);
        let (api, t) = arg_template(
            "Log.e(TAG, String.format(Locale.US, \"bad key %08x (%d)\", key, n));",
            Language::Java,
            "bad key",
        );
        assert_eq!(api.unwrap().name, "android.util.Log");
        assert_eq!(
            t,
            [
                Text("bad key ".into()),
                Hole,
                Text(" (".into()),
                Hole,
                Text(")".into())
            ]
        );
        assert_eq!(matches(&t, "bad key 0000beef (3)"), TemplateMatch::Full);
        assert_eq!(
            matches(&t, "bad value"),
            TemplateMatch::Partial {
                matched: 0,
                total: 1
            }
        );
    }

    #[test]
    fn native_macros_and_streams() {
        let (api, t) = arg_template(
            "    ALOGW(\"dequeueOutputBuffer timed out after %\" PRId64 \"ms\", ms);",
            Language::Cpp,
            "dequeue",
        );
        assert_eq!(api.unwrap().name, "ALOG");
        assert_eq!(
            t,
            [
                Text("dequeueOutputBuffer timed out after ".into()),
                Hole,
                Text("ms".into())
            ]
        );
        let (toks, calls, _) = call_around(
            "LOG(ERROR) << \"GPU process exited: \" << code;",
            Language::Cpp,
            "GPU",
        );
        let api = classify(&toks, &calls[0]).unwrap();
        assert_eq!((api.name, api.level), ("LOG", Some(Severity::Error)));
        let (api, _) = arg_template(
            "__android_log_print(ANDROID_LOG_WARN, \"Drm\", \"no key for %s\", id);",
            Language::C,
            "no key",
        );
        let api = api.unwrap();
        assert_eq!((api.level, api.tag_arg), (Some(Severity::Warn), Some(1)));
    }

    #[test]
    fn timber_chained_tag_and_fmt_braces() {
        let (_, calls, _) = call_around(
            "Timber.tag(\"Player\").w(\"stalled at %d\", pos)",
            Language::Kotlin,
            "stalled",
        );
        assert_eq!(calls[0].chained_tag.as_deref(), Some("Player"));
        assert_eq!(calls[0].chain, ["Timber", "tag", "w"]);
        assert_eq!(
            literal("x={} y={:.2f} {{z}}", Language::Cpp),
            [
                Text("x=".into()),
                Hole,
                Text(" y=".into()),
                Hole,
                Text(" {z}".into())
            ]
        );
    }

    #[test]
    fn rust_strings_lifetimes_and_chars() {
        let src = "fn f<'a>(x: &'a str) -> char { let c = '('; let q = '\\''; \
                   log::warn!(r#\"raw \"quoted\" {}\"#, x); b\"bytes\"; 'x' }";
        let toks = tokenize(src, Language::Rust);
        let strs: Vec<&str> = toks
            .iter()
            .filter_map(|t| match &t.tok {
                Tok::Str(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(strs, ["raw \"quoted\" {}", "bytes"]);
        // The lifetime and the `'('` char literal leave the parentheses balanced.
        let (_, calls, _) = call_around(src, Language::Rust, "raw");
        assert_eq!(
            (calls[0].chain.join("::"), calls[0].bang),
            ("log::warn".into(), true)
        );
        let multi = "info!(\"first line\n  second {n}\", n = 2);";
        let (api, t) = arg_template(multi, Language::Rust, "first");
        assert_eq!(api.unwrap().name, "log");
        assert_eq!(t, [Text("first line\n  second ".into()), Hole]);
    }

    #[test]
    fn rust_logging_macros() {
        for (src, name, level) in [
            (
                "tracing::warn!(?err, peer = %addr, \"handshake failed\");",
                "tracing",
                Some(Severity::Warn),
            ),
            (
                "error!(target: \"net\", \"handshake failed\");",
                "log",
                Some(Severity::Error),
            ),
            (
                "log::log!(Level::Debug, \"handshake failed\");",
                "log",
                Some(Severity::Debug),
            ),
            (
                "tracing::event!(Level::INFO, \"handshake failed\");",
                "tracing",
                Some(Severity::Info),
            ),
            ("eprintln!(\"handshake failed: {e}\");", "print", None),
        ] {
            let (api, _) = arg_template(src, Language::Rust, "handshake");
            let api = api.unwrap_or_else(|| panic!("{src}"));
            assert_eq!((api.name, api.level), (name, level), "{src}");
        }
        // Not macros: `if !(...)`, a function named like a level.
        let (_, calls, _) = call_around(
            "if !(ok) { warn(\"handshake failed\") }",
            Language::Rust,
            "handshake",
        );
        let toks = tokenize("if !(ok) { warn(\"handshake failed\") }", Language::Rust);
        assert!(calls.iter().all(|c| classify(&toks, c).is_none()));
        let (api, t) = arg_template(
            "debug!(\"{}\", format!(\"queue {name} at {:>3}% of {cap}\", pct));",
            Language::Rust,
            "queue",
        );
        assert_eq!(api.unwrap().level, Some(Severity::Debug));
        assert_eq!(
            t,
            [
                Text("queue ".into()),
                Hole,
                Text(" at ".into()),
                Hole,
                Text("% of ".into()),
                Hole
            ]
        );
    }

    #[test]
    fn rust_format_strings() {
        assert_eq!(
            literal("{x:?} 50% {{done}} \\u{41}\\x42 {0:#?}", Language::Rust),
            [Hole, Text(" 50% {done} AB ".into()), Hole]
        );
        assert_eq!(literal("a\\\n     b", Language::Rust), [Text("ab".into())]);
    }
}

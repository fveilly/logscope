//! Read-only Git metadata, read from the files of the Git directory without running `git`
//! (a repository's configuration can make `git` run commands): the revision of `HEAD` and
//! the blob ids of the index, to tell whether a working-tree file is the version Git knows.
//!
//! Read files: `.git` (a directory, or a `gitdir:` file for worktrees and submodules),
//! `commondir`, `HEAD`, loose refs, `packed-refs`, `config` (object format only) and
//! `index`. SHA-256 repositories get a revision but no file status.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Largest `packed-refs`, `config` or `HEAD` file read.
const MAX_META_BYTES: u64 = 16 * 1024 * 1024;
/// Largest index read.
const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;

/// The revision a working tree is checked out at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Revision {
    /// Commit id of `HEAD`; `None` before the first commit.
    pub commit: Option<String>,
    /// Branch of `HEAD`; `None` when detached.
    pub branch: Option<String>,
}

/// State of a working-tree file against the Git index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// Same content as the index entry (after CRLF to LF conversion when needed).
    Unchanged,
    /// Different content from the index entry.
    Modified,
    /// No index entry for this path.
    Untracked,
    /// Not inside a Git working tree of the searched root.
    NoRepository,
    /// The index could not be read (missing, too large, SHA-256 or unknown version).
    Unknown,
}

/// A working tree and what was read of its Git directory.
#[derive(Debug)]
pub struct Repository {
    pub workdir: PathBuf,
    pub revision: Revision,
    /// Blob ids of the stage-0 index entries, by path relative to the working tree.
    index: Option<HashMap<Vec<u8>, [u8; 20]>>,
}

fn read_small(path: &Path, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > max {
        return None;
    }
    let mut out = Vec::new();
    file.take(max).read_to_end(&mut out).ok()?;
    Some(out)
}

fn read_text(path: &Path) -> Option<String> {
    String::from_utf8(read_small(path, MAX_META_BYTES)?).ok()
}

fn is_hex_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Repository {
    /// The repository whose working tree is `dir` (it holds `.git`), if any.
    pub fn open(dir: &Path) -> Option<Self> {
        let dot_git = dir.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else {
            let text = read_text(&dot_git)?;
            let target = text.trim().strip_prefix("gitdir:")?.trim();
            dir.join(target)
        };
        let common_dir = match read_text(&git_dir.join("commondir")) {
            Some(rel) => git_dir.join(rel.trim()),
            None => git_dir.clone(),
        };
        let revision = head(&git_dir, &common_dir)?;
        let index = if sha256(&common_dir) {
            None
        } else {
            read_small(&git_dir.join("index"), MAX_INDEX_BYTES).and_then(|b| parse_index(&b))
        };
        Some(Self {
            workdir: dir.to_path_buf(),
            revision,
            index,
        })
    }

    /// Status of a working-tree file of this repository, with its content, and the blob id
    /// Git has for it when unchanged (else the id of the content as read).
    pub fn status(&self, path: &Path, content: &[u8]) -> (FileStatus, String) {
        let id = blob_id(content);
        let Some(index) = &self.index else {
            return (FileStatus::Unknown, hex(&id));
        };
        let Some(rel) = relative_key(&self.workdir, path) else {
            return (FileStatus::Unknown, hex(&id));
        };
        let Some(entry) = index.get(&rel) else {
            return (FileStatus::Untracked, hex(&id));
        };
        if *entry == id
            || (memchr::memmem::find(content, b"\r\n").is_some() && *entry == blob_id(&lf(content)))
        {
            (FileStatus::Unchanged, hex(entry))
        } else {
            (FileStatus::Modified, hex(&id))
        }
    }
}

/// `path` relative to `workdir`, with `/` separators, as the index stores it.
fn relative_key(workdir: &Path, path: &Path) -> Option<Vec<u8>> {
    let rel = path.strip_prefix(workdir).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    Some(parts.join("/").into_bytes())
}

fn lf(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len());
    let mut rest = content;
    while let Some(p) = memchr::memmem::find(rest, b"\r\n") {
        out.extend_from_slice(&rest[..p]);
        out.push(b'\n');
        rest = &rest[p + 2..];
    }
    out.extend_from_slice(rest);
    out
}

/// Git's SHA-1 blob id: `blob <len>\0` then the content.
fn blob_id(content: &[u8]) -> [u8; 20] {
    let mut h = sha1_smol::Sha1::new();
    h.update(format!("blob {}\0", content.len()).as_bytes());
    h.update(content);
    h.digest().bytes()
}

fn hex(id: &[u8]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// `extensions.objectFormat = sha256` in the repository's `config`.
fn sha256(common_dir: &Path) -> bool {
    read_text(&common_dir.join("config")).is_some_and(|c| {
        c.lines().any(|l| {
            let l = l.trim().to_ascii_lowercase();
            l.starts_with("objectformat") && l.ends_with("sha256")
        })
    })
}

fn head(git_dir: &Path, common_dir: &Path) -> Option<Revision> {
    let text = read_text(&git_dir.join("HEAD"))?;
    let text = text.trim();
    if is_hex_id(text) {
        return Some(Revision {
            commit: Some(text.to_owned()),
            branch: None,
        });
    }
    let name = text.strip_prefix("ref:")?.trim();
    Some(Revision {
        commit: resolve(git_dir, common_dir, name),
        branch: Some(name.strip_prefix("refs/heads/").unwrap_or(name).to_owned()),
    })
}

/// Commit id of a ref: loose file (symbolic refs followed a few times), then `packed-refs`.
fn resolve(git_dir: &Path, common_dir: &Path, name: &str) -> Option<String> {
    let mut name = name.to_owned();
    for _ in 0..5 {
        if name.contains(['\\', ':']) || name.split('/').any(|p| p.is_empty() || p == "..") {
            return None;
        }
        let loose = [git_dir, common_dir]
            .iter()
            .find_map(|d| read_text(&d.join(&name)));
        match loose {
            Some(text) => {
                let text = text.trim();
                if is_hex_id(text) {
                    return Some(text.to_owned());
                }
                name = text.strip_prefix("ref:")?.trim().to_owned();
            }
            None => {
                let packed = read_text(&common_dir.join("packed-refs"))?;
                return packed.lines().find_map(|l| {
                    let (id, r) = l.split_once(' ')?;
                    (r == name && is_hex_id(id)).then(|| id.to_owned())
                });
            }
        }
    }
    None
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Stage-0 entries of a SHA-1 index (versions 2 to 4): path and blob id.
fn parse_index(b: &[u8]) -> Option<HashMap<Vec<u8>, [u8; 20]>> {
    if b.get(..4)? != b"DIRC" {
        return None;
    }
    let version = be32(b, 4)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let count = be32(b, 8)? as usize;
    let mut out = HashMap::with_capacity(count.min(1 << 20));
    let mut at = 12;
    let mut previous: Vec<u8> = Vec::new();
    for _ in 0..count {
        let start = at;
        let id: [u8; 20] = b.get(at + 40..at + 60)?.try_into().ok()?;
        let flags = u16::from_be_bytes(b.get(at + 60..at + 62)?.try_into().ok()?);
        at += 62;
        if version >= 3 && flags & 0x4000 != 0 {
            at += 2;
        }
        let path = if version == 4 {
            // Number of bytes to drop from the previous path (Git's offset varint).
            let mut c = *b.get(at)?;
            at += 1;
            let mut strip = u64::from(c & 0x7f);
            while c & 0x80 != 0 {
                c = *b.get(at)?;
                at += 1;
                strip = ((strip + 1) << 7) | u64::from(c & 0x7f);
            }
            let keep = previous.len().checked_sub(usize::try_from(strip).ok()?)?;
            let end = at + memchr::memchr(0, b.get(at..)?)?;
            let mut path = previous[..keep].to_vec();
            path.extend_from_slice(&b[at..end]);
            at = end + 1;
            path
        } else {
            let end = at + memchr::memchr(0, b.get(at..)?)?;
            let path = b[at..end].to_vec();
            // Entries are padded with 1 to 8 NUL bytes to a multiple of 8.
            at = start + ((end - start + 8) & !7);
            path
        };
        if flags & 0x3000 == 0 {
            out.insert(path.clone(), id);
        }
        previous = path;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_ids_match_git() {
        // `printf 'hello\n' | git hash-object --stdin`
        assert_eq!(
            hex(&blob_id(b"hello\n")),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        assert_eq!(lf(b"a\r\nb\r\n\r"), b"a\nb\n\r");
    }

    fn entry(path: &[u8], id: u8, v4_strip: Option<u8>) -> Vec<u8> {
        let mut e = vec![0u8; 40];
        e.extend_from_slice(&[id; 20]);
        e.extend_from_slice(&(path.len() as u16).to_be_bytes());
        match v4_strip {
            Some(strip) => {
                e.push(strip);
                e.extend_from_slice(path);
                e.push(0);
            }
            None => {
                e.extend_from_slice(path);
                let len = e.len();
                e.resize((len + 8) & !7, 0);
            }
        }
        e
    }

    fn index(version: u32, entries: &[Vec<u8>]) -> Vec<u8> {
        let mut b = b"DIRC".to_vec();
        b.extend_from_slice(&version.to_be_bytes());
        b.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for e in entries {
            b.extend_from_slice(e);
        }
        b
    }

    #[test]
    fn index_versions_2_and_4() {
        let v2 = index(2, &[entry(b"a.c", 1, None), entry(b"src/main.rs", 2, None)]);
        let map = parse_index(&v2).unwrap();
        assert_eq!(map[&b"src/main.rs".to_vec()], [2; 20]);
        assert_eq!(map[&b"a.c".to_vec()], [1; 20]);
        // v4: `src/lib.rs` drops `main.rs` (7 bytes) from `src/main.rs` and adds `lib.rs`.
        let v4 = index(
            4,
            &[
                entry(b"src/main.rs", 3, Some(0)),
                entry(b"lib.rs", 4, Some(7)),
            ],
        );
        let map = parse_index(&v4).unwrap();
        assert_eq!(map[&b"src/lib.rs".to_vec()], [4; 20]);
        assert!(parse_index(b"DIRC\0\0\0\x09\0\0\0\0").is_none());
    }
}

//! M11: bounded literal search in source roots, ignore rules and Git versions.

use std::path::{Path, PathBuf};
use std::process::Command;

use logscope_core::code::git::FileStatus;
use logscope_core::code::{CodeQuery, Limit, search};
use logscope_model::CancelToken;

const LITERAL: &str = "Playback stalled";

fn write(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn tree() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    write(&root, ".gitignore", b"build/\n*.log\n");
    write(
        &root,
        "src/player.c",
        b"int x;\nvoid f(void) {\n    LOGW(\"Playback stalled at %d\", pos);\n}\n",
    );
    write(
        &root,
        "src/Player.kt",
        b"Log.w(TAG, \"playback STALLED\")\n",
    );
    write(&root, "build/gen.c", b"/* Playback stalled */\n");
    write(&root, "run.log", b"Playback stalled\n");
    write(&root, ".cache/x.c", b"Playback stalled\n");
    write(&root, "assets/blob.bin", b"\0\x01Playback stalled\n");
    let mut big = vec![b'a'; 3 * 1024 * 1024];
    big.extend_from_slice(b"Playback stalled\n");
    write(&root, "assets/huge.txt", &big);
    (dir, root)
}

#[test]
fn literal_search_respects_ignore_rules_and_skips() {
    let (_dir, root) = tree();
    let found = search(
        std::slice::from_ref(&root),
        &CodeQuery::new(LITERAL),
        &CancelToken::new(),
    )
    .unwrap();
    let paths: Vec<&str> = found.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["src/player.c"]);
    let file = &found.files[0];
    assert_eq!(
        (file.lines[0].line, file.lines[0].column),
        (3, 11),
        "{:?}",
        file.lines
    );
    assert_eq!(
        file.lines[0].excerpt,
        "    LOGW(\"Playback stalled at %d\", pos);"
    );
    assert_eq!(file.status, FileStatus::NoRepository);
    assert_eq!((found.skipped_binary, found.skipped_large), (1, 1));
    assert_eq!(found.limit, None);
    assert!(found.roots[0].revision.is_none());

    let mut query = CodeQuery::new(LITERAL);
    query.ignore_case = true;
    let found = search(std::slice::from_ref(&root), &query, &CancelToken::new()).unwrap();
    let paths: Vec<&str> = found.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["src/Player.kt", "src/player.c"]);
}

#[test]
fn bounds_stop_the_search_and_say_so() {
    let (_dir, root) = tree();
    let mut query = CodeQuery::new(LITERAL);
    query.ignore_case = true;
    query.max_matches = 1;
    let found = search(std::slice::from_ref(&root), &query, &CancelToken::new()).unwrap();
    assert_eq!((found.matches, found.limit), (1, Some(Limit::Matches)));

    let mut query = CodeQuery::new(LITERAL);
    query.max_files = 1;
    let found = search(std::slice::from_ref(&root), &query, &CancelToken::new()).unwrap();
    assert_eq!(found.limit, Some(Limit::Files));

    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(
        search(
            std::slice::from_ref(&root),
            &CodeQuery::new(LITERAL),
            &cancel
        )
        .is_err()
    );
    for bad in ["", "  ", "a\nb"] {
        assert!(
            search(
                std::slice::from_ref(&root),
                &CodeQuery::new(bad),
                &CancelToken::new()
            )
            .is_err()
        );
    }
    // A root inside another one is searched once.
    let found = search(
        &[root.clone(), root.join("src")],
        &CodeQuery::new(LITERAL),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!((found.roots.len(), found.matches), (1, 1));
}

fn blob_id(content: &[u8]) -> [u8; 20] {
    let mut h = sha1_smol::Sha1::new();
    h.update(format!("blob {}\0", content.len()).as_bytes());
    h.update(content);
    h.digest().bytes()
}

/// A version 2 index with stage-0 entries.
fn index(entries: &[(&str, [u8; 20])]) -> Vec<u8> {
    let mut b = b"DIRC\0\0\0\x02".to_vec();
    b.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (path, id) in entries {
        let start = b.len();
        b.extend_from_slice(&[0; 40]);
        b.extend_from_slice(id);
        b.extend_from_slice(&(path.len() as u16).to_be_bytes());
        b.extend_from_slice(path.as_bytes());
        let len = b.len() - start;
        b.resize(start + ((len + 8) & !7), 0);
    }
    b
}

#[test]
fn files_are_compared_with_the_git_index() {
    let (_dir, root) = tree();
    let player = std::fs::read(root.join("src/player.c")).unwrap();
    let commit = "4e1c2ab0d6f5a3c2e9b8f7a6d5c4b3a2f1e0d9c8";
    write(&root, ".git/HEAD", b"ref: refs/heads/main\n");
    write(
        &root,
        ".git/packed-refs",
        format!("# pack-refs with: peeled fully-peeled sorted\n{commit} refs/heads/main\n")
            .as_bytes(),
    );
    write(
        &root,
        ".git/index",
        &index(&[("src/player.c", blob_id(b"older content\n"))]),
    );
    // A nested repository (a submodule's working tree) has its own index.
    write(&root, "third_party/lib/.git/HEAD", commit.as_bytes());
    let lib = b"warn(\"Playback stalled\");\r\n";
    write(&root, "third_party/lib/src/lib.c", lib);
    let lf: Vec<u8> = String::from_utf8_lossy(lib)
        .replace("\r\n", "\n")
        .into_bytes();
    write(
        &root,
        "third_party/lib/.git/index",
        &index(&[("src/lib.c", blob_id(&lf))]),
    );
    write(&root, "src/new.c", b"// Playback stalled\n");

    let found = search(
        std::slice::from_ref(&root),
        &CodeQuery::new(LITERAL),
        &CancelToken::new(),
    )
    .unwrap();
    let revision = found.roots[0].revision.as_ref().unwrap();
    assert_eq!(revision.commit.as_deref(), Some(commit));
    assert_eq!(revision.branch.as_deref(), Some("main"));
    let status: Vec<(&str, FileStatus)> = found
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.status))
        .collect();
    assert_eq!(
        status,
        [
            ("src/new.c", FileStatus::Untracked),
            ("src/player.c", FileStatus::Modified),
            ("third_party/lib/src/lib.c", FileStatus::Unchanged),
        ]
    );
    let lib_file = &found.files[2];
    let expected: String = blob_id(&lf).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        lib_file.blob, expected,
        "the index's blob id when unchanged"
    );
    let player_file = &found.files[1];
    let read: String = blob_id(&player)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(player_file.blob, read);
}

/// Against a real repository, when `git` is installed.
#[test]
fn real_git_index_and_head() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let git = |args: &[&str]| {
        Command::new("git")
            .args(["-c", "core.autocrlf=false", "-c", "user.name=t"])
            .args([
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&root)
            .output()
    };
    if !git(&["init", "-q", "-b", "trunk"]).is_ok_and(|o| o.status.success()) {
        eprintln!("git not available: skipped");
        return;
    }
    write(&root, "a/one.c", b"// Playback stalled\n");
    write(&root, "a/two.c", b"// Playback stalled too\n");
    assert!(git(&["add", "."]).unwrap().status.success());
    assert!(
        git(&["commit", "-q", "-m", "init"])
            .unwrap()
            .status
            .success()
    );
    write(&root, "a/two.c", b"// Playback stalled, changed\n");
    let head = git(&["rev-parse", "HEAD"]).unwrap().stdout;
    let head = String::from_utf8(head).unwrap();

    let found = search(
        std::slice::from_ref(&root),
        &CodeQuery::new(LITERAL),
        &CancelToken::new(),
    )
    .unwrap();
    let revision = found.roots[0].revision.as_ref().unwrap();
    assert_eq!(revision.commit.as_deref(), Some(head.trim()));
    assert_eq!(revision.branch.as_deref(), Some("trunk"));
    let status: Vec<FileStatus> = found.files.iter().map(|f| f.status).collect();
    assert_eq!(status, [FileStatus::Unchanged, FileStatus::Modified]);
    let one = git(&["hash-object", "a/one.c"]).unwrap().stdout;
    assert_eq!(found.files[0].blob, String::from_utf8(one).unwrap().trim());
}

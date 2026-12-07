//! Release files of the `logscope` binary for one target (M13, ADR-0057): a CycloneDX 1.5 SBOM
//! and the third-party license notices. Both come from `cargo metadata` (normal dependencies of
//! `logscope-cli` on that target) and `Cargo.lock` (checksums); nothing is downloaded beyond what
//! `cargo metadata` itself needs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

const ROOT: &str = "logscope-cli";
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";
/// Licenses a dependency may be used under (one alternative of its expression must fit).
const ALLOWED: &[&str] = &[
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "ISC",
    "MIT",
    "MIT-0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
];
const ALLOWED_EXCEPTIONS: &[&str] = &["LLVM-exception"];

#[derive(Parser)]
#[command(about = "SBOM and license notices of the logscope binary for one target")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// CycloneDX 1.5 JSON SBOM.
    Sbom {
        #[arg(long)]
        target: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Third-party license texts, each once; fails on a license outside the allowed list.
    Notices {
        #[arg(long)]
        target: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

struct Package {
    name: String,
    version: String,
    license: Option<String>,
    license_file: Option<String>,
    dir: PathBuf,
    source: Option<String>,
    checksum: Option<String>,
}

impl Package {
    fn bom_ref(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

struct Graph {
    root: String,
    /// Packages reachable from the root through normal dependencies, by package id.
    packages: BTreeMap<String, Package>,
    deps: BTreeMap<String, BTreeSet<String>>,
}

fn main() -> Result<()> {
    let (text, out) = match Cli::parse().command {
        Cmd::Sbom { target, out } => {
            let sbom = sbom(&graph(&target)?, &target);
            (serde_json::to_string_pretty(&sbom)? + "\n", out)
        }
        Cmd::Notices { target, out } => (notices(&graph(&target)?, &target)?, out),
    };
    match out {
        Some(path) => std::fs::write(&path, text).with_context(|| path.display().to_string()),
        None => Ok(std::io::Write::write_all(
            &mut std::io::stdout(),
            text.as_bytes(),
        )?),
    }
}

fn graph(target: &str) -> Result<Graph> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(["--filter-platform", target])
        .output()
        .context("cargo metadata")?;
    if !out.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let meta: Value = serde_json::from_slice(&out.stdout)?;
    let str_of = |v: &Value, k: &str| v[k].as_str().map(str::to_owned);

    let root_dir = PathBuf::from(str_of(&meta, "workspace_root").context("workspace_root")?);
    let lock: toml::Value = toml::from_str(&std::fs::read_to_string(root_dir.join("Cargo.lock"))?)?;
    let mut checksums = BTreeMap::new();
    for p in lock["package"].as_array().context("Cargo.lock")? {
        if let Some(sum) = p.get("checksum").and_then(|c| c.as_str()) {
            let key = (p["name"].as_str(), p["version"].as_str());
            checksums.insert(
                (
                    key.0.unwrap_or("").to_owned(),
                    key.1.unwrap_or("").to_owned(),
                ),
                sum.to_owned(),
            );
        }
    }

    let mut all = BTreeMap::new();
    for p in meta["packages"].as_array().context("packages")? {
        let (name, version) = (str_of(p, "name"), str_of(p, "version"));
        let (Some(id), Some(name), Some(version), Some(manifest)) =
            (str_of(p, "id"), name, version, str_of(p, "manifest_path"))
        else {
            bail!("incomplete package in cargo metadata");
        };
        let source = str_of(p, "source");
        let checksum = source
            .as_ref()
            .and_then(|_| checksums.get(&(name.clone(), version.clone())).cloned());
        all.insert(
            id,
            Package {
                name,
                version,
                license: str_of(p, "license"),
                license_file: str_of(p, "license_file"),
                dir: Path::new(&manifest).parent().context("manifest")?.into(),
                source,
                checksum,
            },
        );
    }
    let root = meta["workspace_members"]
        .as_array()
        .context("workspace_members")?
        .iter()
        .filter_map(Value::as_str)
        .find(|id| all.get(*id).is_some_and(|p| p.name == ROOT))
        .context("logscope-cli not in the workspace")?
        .to_owned();

    let mut edges = BTreeMap::new();
    for node in meta["resolve"]["nodes"].as_array().context("resolve")? {
        let normal = node["deps"].as_array().into_iter().flatten().filter(|d| {
            d["dep_kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k["kind"].is_null()))
        });
        let ids: BTreeSet<String> = normal.filter_map(|d| str_of(d, "pkg")).collect();
        edges.insert(str_of(node, "id").context("node id")?, ids);
    }
    let mut packages = BTreeMap::new();
    let mut deps = BTreeMap::new();
    let mut stack = vec![root.clone()];
    while let Some(id) = stack.pop() {
        if packages.contains_key(&id) {
            continue;
        }
        let to = edges.get(&id).cloned().unwrap_or_default();
        stack.extend(to.iter().cloned());
        deps.insert(id.clone(), to);
        packages.insert(id.clone(), all.remove(&id).context("unknown package")?);
    }
    Ok(Graph {
        root,
        packages,
        deps,
    })
}

/// SPDX expression of the manifest; `MIT/Apache-2.0` is the old cargo spelling of `OR`.
fn expression(license: &str) -> String {
    license
        .split('/')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn component(p: &Package, kind: &str) -> Value {
    let mut c = json!({"type": kind, "bom-ref": p.bom_ref(), "name": p.name, "version": p.version});
    if p.source.as_deref() == Some(CRATES_IO) {
        c["purl"] = json!(format!("pkg:cargo/{}@{}", p.name, p.version));
    }
    if let Some(l) = &p.license {
        c["licenses"] = json!([{"expression": expression(l)}]);
    }
    if let Some(sum) = &p.checksum {
        c["hashes"] = json!([{"alg": "SHA-256", "content": sum}]);
    }
    c
}

fn sbom(g: &Graph, target: &str) -> Value {
    let root = &g.packages[&g.root];
    let mut main = component(root, "application");
    main["name"] = json!("logscope");
    main["description"] = json!(format!("logscope binary for {target}"));
    let mut others: Vec<&Package> = g
        .packages
        .iter()
        .filter(|(id, _)| **id != g.root)
        .map(|(_, p)| p)
        .collect();
    others.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    let mut dependencies: Vec<Value> = g
        .deps
        .iter()
        .map(|(id, to)| {
            let mut on: Vec<String> = to.iter().map(|d| g.packages[d].bom_ref()).collect();
            on.sort();
            json!({"ref": g.packages[id].bom_ref(), "dependsOn": on})
        })
        .collect();
    dependencies.sort_by(|a, b| a["ref"].as_str().cmp(&b["ref"].as_str()));
    json!({
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "tools": {"components": [{
                "type": "application",
                "name": "logscope-release",
                "version": env!("CARGO_PKG_VERSION"),
            }]},
            "component": main,
        },
        "components": others.iter().map(|p| component(p, "library")).collect::<Vec<_>>(),
        "dependencies": dependencies,
    })
}

/// Whether one alternative of an SPDX expression uses only allowed licenses.
fn allowed(license: &str) -> bool {
    let spaced = expression(license).replace('(', " ( ").replace(')', " ) ");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    let mut pos = 0;
    or_expr(&tokens, &mut pos) == Some(true) && pos == tokens.len()
}

fn or_expr(t: &[&str], pos: &mut usize) -> Option<bool> {
    let mut ok = and_expr(t, pos)?;
    while t.get(*pos) == Some(&"OR") {
        *pos += 1;
        ok |= and_expr(t, pos)?;
    }
    Some(ok)
}

fn and_expr(t: &[&str], pos: &mut usize) -> Option<bool> {
    let mut ok = atom(t, pos)?;
    while t.get(*pos) == Some(&"AND") {
        *pos += 1;
        ok &= atom(t, pos)?;
    }
    Some(ok)
}

fn atom(t: &[&str], pos: &mut usize) -> Option<bool> {
    let token = *t.get(*pos)?;
    *pos += 1;
    match token {
        "(" => {
            let ok = or_expr(t, pos)?;
            (t.get(*pos) == Some(&")")).then(|| *pos += 1)?;
            Some(ok)
        }
        ")" | "AND" | "OR" | "WITH" => None,
        id => {
            let mut ok = ALLOWED.contains(&id);
            if t.get(*pos) == Some(&"WITH") {
                let exception = *t.get(*pos + 1)?;
                *pos += 2;
                ok &= ALLOWED_EXCEPTIONS.contains(&exception);
            }
            Some(ok)
        }
    }
}

/// License files at the root of a package (and in a `LICENSES` directory), plus its
/// `license-file`, by file name.
fn license_files(p: &Package) -> Result<BTreeMap<String, String>> {
    let wanted = |name: &str| {
        let n = name.to_ascii_lowercase();
        ["licen", "unlicen", "copying", "copyright", "notice"]
            .iter()
            .any(|w| n.starts_with(w))
    };
    let read = |path: &Path| -> Result<String> {
        let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
        Ok(String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .trim_end()
            .to_owned())
    };
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(&p.dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !wanted(&name) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            for inner in std::fs::read_dir(entry.path())? {
                let inner = inner?;
                if inner.file_type()?.is_file() {
                    let inner_name = inner.file_name().to_string_lossy().into_owned();
                    files.insert(format!("{name}/{inner_name}"), read(&inner.path())?);
                }
            }
        } else {
            files.insert(name, read(&entry.path())?);
        }
    }
    if let Some(file) = &p.license_file {
        let path = p.dir.join(file);
        let name = path
            .file_name()
            .map_or(file.clone(), |n| n.to_string_lossy().into_owned());
        if let std::collections::btree_map::Entry::Vacant(e) = files.entry(name) {
            e.insert(read(&path)?);
        }
    }
    Ok(files)
}

fn notices(g: &Graph, target: &str) -> Result<String> {
    let mut third: Vec<&Package> = g.packages.values().filter(|p| p.source.is_some()).collect();
    third.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    let refused: Vec<String> = third
        .iter()
        .filter(|p| !p.license.as_deref().is_some_and(allowed))
        .map(|p| {
            format!(
                "{} {} ({})",
                p.name,
                p.version,
                p.license.as_deref().unwrap_or("no license")
            )
        })
        .collect();
    if !refused.is_empty() {
        bail!("licenses outside the allowed list: {}", refused.join(", "));
    }

    let root = &g.packages[&g.root];
    let mut out = format!(
        "Third-party licenses of logscope {} ({target})\n\n\
         LogScope is licensed under the Apache License 2.0 (LICENSE). The binary includes the\n\
         crates below, each under the license expression of its manifest. Each license text\n\
         follows once, with the crates that ship it.\n\nCrates:\n",
        root.version
    );
    // Same text, shipped by several crates: printed once.
    let mut texts: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let mut without = Vec::new();
    for p in &third {
        let line = format!("{} {}", p.name, p.version);
        out += &format!(
            "  {line}  {}\n",
            expression(p.license.as_deref().unwrap_or(""))
        );
        let files = license_files(p)?;
        if files.is_empty() {
            without.push(line.clone());
        }
        for (name, text) in files {
            texts
                .entry(text)
                .or_insert_with(|| (name, Vec::new()))
                .1
                .push(line.clone());
        }
    }
    if !without.is_empty() {
        out += "\nCrates that ship no license file (license per their manifest only):\n";
        for line in &without {
            out += &format!("  {line}\n");
        }
    }
    if third.iter().any(|p| p.name == "libsqlite3-sys") {
        out += "\nlibsqlite3-sys includes the SQLite library, whose author disclaims copyright\n\
                (public domain, see the header of sqlite3.c and https://sqlite.org/copyright.html).\n";
    }
    let mut blocks: Vec<(String, Vec<String>, String)> = texts
        .into_iter()
        .map(|(text, (name, crates))| (name, crates, text))
        .collect();
    blocks.sort();
    for (name, crates, text) in blocks {
        out += &format!(
            "\n{}\n{name} of: {}\n{}\n{text}\n",
            "=".repeat(78),
            crates.join(", "),
            "-".repeat(78)
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn license_expressions_are_checked_against_the_allowed_list() {
        for ok in [
            "MIT",
            "MIT/Apache-2.0",
            "Unlicense/MIT",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "GPL-3.0-only OR MIT",
            "CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception",
            "Apache-2.0 WITH LLVM-exception",
        ] {
            assert!(allowed(ok), "{ok}");
        }
        for refused in [
            "GPL-3.0-only",
            "MIT AND GPL-3.0-only",
            "LGPL-2.1 WITH LLVM-exception",
            "MIT WITH Classpath-exception-2.0",
            "MIT OR",
            "(MIT",
            "MIT)",
            "",
        ] {
            assert!(!allowed(refused), "{refused}");
        }
    }

    fn host() -> &'static str {
        if cfg!(windows) {
            "x86_64-pc-windows-msvc"
        } else {
            "x86_64-unknown-linux-gnu"
        }
    }

    /// The workspace itself: normal dependencies only, checksums from `Cargo.lock`, every
    /// reference resolved, and notices that pass the license check.
    #[test]
    fn the_workspace_sbom_and_notices_are_complete() {
        let g = graph(host()).unwrap();
        let bom = sbom(&g, host());
        assert_eq!(bom["metadata"]["component"]["name"], "logscope");
        let components = bom["components"].as_array().unwrap();
        let names: BTreeSet<&str> = components
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        for dev_only in ["proptest", "tempfile", "fixture-cmd"] {
            assert!(!names.contains(dev_only), "{dev_only}");
        }
        assert!(names.contains(if cfg!(windows) { "windows-sys" } else { "libc" }));
        let serde = components.iter().find(|c| c["name"] == "serde").unwrap();
        let version = serde["version"].as_str().unwrap();
        assert_eq!(serde["purl"], format!("pkg:cargo/serde@{version}"));
        let lock = std::fs::read_to_string("../../Cargo.lock").unwrap();
        let sum = serde["hashes"][0]["content"].as_str().unwrap();
        assert!(lock.contains(&format!(
            "name = \"serde\"\nversion = \"{version}\"\nsource = \"{CRATES_IO}\"\nchecksum = \"{sum}\""
        )));
        let refs: BTreeSet<&str> = components
            .iter()
            .chain([&bom["metadata"]["component"]])
            .map(|c| c["bom-ref"].as_str().unwrap())
            .collect();
        for d in bom["dependencies"].as_array().unwrap() {
            assert!(refs.contains(d["ref"].as_str().unwrap()));
            for on in d["dependsOn"].as_array().unwrap() {
                assert!(refs.contains(on.as_str().unwrap()), "{on}");
            }
        }
        assert_eq!(bom["dependencies"].as_array().unwrap().len(), refs.len());

        let text = notices(&g, host()).unwrap();
        assert!(text.contains("Apache License"));
        assert!(text.contains(&format!("  serde {version}  MIT OR Apache-2.0\n")));
        assert!(!text.contains("ship no license file"));
    }
}

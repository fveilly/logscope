//! User configuration (`config.toml`, spec sections 9.1 and 14).
//!
//! Read from `LOGSCOPE_CONFIG`, otherwise `$XDG_CONFIG_HOME/logscope/config.toml`
//! (`~/.config/...`) on Unix and `%APPDATA%\LogScope\config.toml` on Windows. A missing file
//! means the defaults; an invalid file is an error, never silently ignored (a hard budget cap
//! or a redaction rule that does not apply would be worse than a refusal to start).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use logscope_model::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::render::{DEFAULT_TARGET_TOKENS, POLICY_MAX_TOKENS};

/// Environment variable naming the configuration file.
pub const CONFIG_ENV: &str = "LOGSCOPE_CONFIG";
/// Default soft budget of an investigation.
pub const DEFAULT_INVESTIGATION_TOKENS: u64 = 40_000;
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
/// Extra redaction rules accepted.
pub const MAX_EXTRA_RULES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetConfig {
    /// Soft budget of a new investigation, in estimated tokens.
    pub investigation_soft_tokens: u64,
    /// Hard cap of a new investigation (`BUDGET_EXHAUSTED` beyond); none by default.
    pub investigation_hard_tokens: Option<u64>,
    /// Default output target of one call; never above the policy cap.
    pub call_target_tokens: u64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            investigation_soft_tokens: DEFAULT_INVESTIGATION_TOKENS,
            investigation_hard_tokens: None,
            call_target_tokens: DEFAULT_TARGET_TOKENS,
        }
    }
}

/// An additional redaction rule. `keep_group` names the capture group kept before the
/// marker (0: replace the whole match).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleConfig {
    pub name: String,
    pub pattern: String,
    #[serde(default)]
    pub keep_group: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RedactionConfig {
    /// Replace each secret with a marker that is the same for the same value
    /// (`[REDACTED:auth#3f9a12]`), keyed by a private per-installation salt.
    pub stable_substitutions: bool,
    pub rules: Vec<RuleConfig>,
}

impl Default for RedactionConfig {
    fn default() -> Self {
        Self {
            stable_substitutions: true,
            rules: Vec::new(),
        }
    }
}

/// Claude Code hooks (spec section 11.5): `off` does nothing, `observe` imports large Bash
/// outputs after the fact, `wrap` also rewrites allowlisted commands to `logscope run -- ...`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransparentMode {
    #[default]
    Off,
    Observe,
    Wrap,
}

/// Size from which `observe` imports an output (either threshold is enough).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Thresholds {
    pub min_output_bytes: u64,
    pub min_output_lines: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            min_output_bytes: 8192,
            min_output_lines: 200,
        }
    }
}

/// A command `wrap` may rewrite: exact program name and leading arguments. Not an
/// execution permission (spec section 11.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WrapCandidate {
    pub program: String,
    #[serde(default)]
    pub args_prefix: Vec<String>,
}

/// `logscope run` limits (spec section 11.4) and the transparent mode (section 11.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureConfig {
    /// Bytes kept per stream; beyond, output is drained and discarded (partial capture).
    pub max_stream_bytes: u64,
    /// Default timeout in seconds; none by default.
    pub timeout_secs: Option<u64>,
    /// Time between SIGTERM and SIGKILL, and given to descendants holding the output.
    pub grace_ms: u64,
    /// Captures of the project older than this are purged at the next run (0: never).
    pub retention_days: u64,
    pub transparent_mode: TransparentMode,
    pub thresholds: Thresholds,
    pub wrap_candidates: Vec<WrapCandidate>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            max_stream_bytes: 1 << 30,
            timeout_secs: None,
            grace_ms: 2_000,
            retention_days: 14,
            transparent_mode: TransparentMode::Off,
            thresholds: Thresholds::default(),
            wrap_candidates: Vec::new(),
        }
    }
}

/// Characters allowed in a wrap candidate's program and arguments: the unquoted words of
/// the conservative command parser, so that a candidate can actually match.
pub fn is_plain_word(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
}

/// Persisted index files (spec section 6.3, ADR-0023). Index files are derived data: removing
/// one only costs a rebuild.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IndexConfig {
    /// Total size of the index cache; beyond, the least recently used files are removed.
    pub max_cache_bytes: u64,
    /// Index files not used for this many days are removed (0: never).
    pub retention_days: u64,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            max_cache_bytes: 8 << 30,
            retention_days: 30,
        }
    }
}

/// Paths the MCP server may read besides the project (spec section 10.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccessConfig {
    /// Absolute directories; those that do not exist are ignored.
    pub allowed_roots: Vec<PathBuf>,
}

/// Live ADB sessions started from the MCP server (spec section 13.4, ADR-0051). Off by
/// default: the `adb_live` tool is listed only when the user enables it here, where an
/// assistant cannot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdbConfig {
    /// Lists the `adb_live` MCP tool.
    pub mcp_tool: bool,
    /// Absolute path of the adb program; `adb` from PATH by default. The MCP tool never
    /// takes a program or a command from the client.
    pub program: Option<PathBuf>,
    /// Longest session the MCP tool may start, in seconds.
    pub max_duration_secs: u64,
    /// Bytes kept in the segments of a session started by the MCP tool.
    pub max_bytes: u64,
}

impl Default for AdbConfig {
    fn default() -> Self {
        Self {
            mcp_tool: false,
            program: None,
            max_duration_secs: 3_600,
            max_bytes: 256 << 20,
        }
    }
}

/// Remote live sources over SSH (ADR-0055).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SshConfig {
    /// Absolute path of the ssh program; `ssh` from PATH by default.
    pub program: Option<PathBuf>,
}

/// Named sources accepted.
pub const MAX_NAMED_SOURCES: usize = 64;

/// A remote live source declared once by the user, started with `logscope live source NAME`
/// (ADR-0055). The host, path and unit are checked like those of `logscope live ssh` when
/// the source starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedSource {
    /// Letters, digits, `.`, `_` and `-`.
    pub name: String,
    /// The host: an alias of `~/.ssh/config` or `[user@]host`.
    pub ssh: String,
    /// An absolute path on the host, followed from its end.
    #[serde(default)]
    pub file: Option<String>,
    /// The host's systemd journal instead of a file.
    #[serde(default)]
    pub journal: bool,
    /// One unit of the journal.
    #[serde(default)]
    pub unit: Option<String>,
    /// Format id of a file's segments; detected when omitted.
    #[serde(default)]
    pub format: Option<String>,
}

/// Live sessions (spec section 13.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LiveConfig {
    pub sources: Vec<NamedSource>,
    /// Lists the `source_live` MCP tool, which starts the named sources only (ADR-0055).
    pub mcp_tool: bool,
    /// Longest session the MCP tool may start, in seconds.
    pub max_duration_secs: u64,
    /// Bytes kept in the segments of a session started by the MCP tool.
    pub max_bytes: u64,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            mcp_tool: false,
            max_duration_secs: 3_600,
            max_bytes: 256 << 20,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub budget: BudgetConfig,
    pub redaction: RedactionConfig,
    pub capture: CaptureConfig,
    pub index: IndexConfig,
    pub access: AccessConfig,
    pub adb: AdbConfig,
    pub ssh: SshConfig,
    pub live: LiveConfig,
}

impl Config {
    fn validate(&self, origin: &str) -> Result<()> {
        let bad = |m: String| Err(Error::InvalidQuery(format!("{origin}: {m}")));
        let b = &self.budget;
        if b.investigation_soft_tokens < 1_000 {
            return bad("budget.investigation_soft_tokens must be at least 1000".into());
        }
        if b.investigation_hard_tokens.is_some_and(|h| h < 1_000) {
            return bad("budget.investigation_hard_tokens must be at least 1000".into());
        }
        if !(500..=POLICY_MAX_TOKENS).contains(&b.call_target_tokens) {
            return bad(format!(
                "budget.call_target_tokens must be between 500 and {POLICY_MAX_TOKENS}"
            ));
        }
        let c = &self.capture;
        if c.max_stream_bytes < 1 << 20 {
            return bad("capture.max_stream_bytes must be at least 1048576".into());
        }
        if c.timeout_secs == Some(0) || c.grace_ms > 60_000 {
            return bad(
                "capture.timeout_secs must be positive and capture.grace_ms at most 60000".into(),
            );
        }
        for w in &c.wrap_candidates {
            if !is_plain_word(&w.program)
                || w.program.contains('/')
                || w.program == "logscope"
                || !w.args_prefix.iter().all(|a| is_plain_word(a))
            {
                return bad(format!(
                    "capture.wrap_candidates: `{}` must be a program name (no path, not logscope) with plain arguments",
                    w.program
                ));
            }
        }
        if self.index.max_cache_bytes < 64 << 20 {
            return bad("index.max_cache_bytes must be at least 67108864".into());
        }
        if let Some(p) = self.access.allowed_roots.iter().find(|p| !p.is_absolute()) {
            return bad(format!(
                "access.allowed_roots must be absolute paths: `{}`",
                p.display()
            ));
        }
        let a = &self.adb;
        if a.program.as_ref().is_some_and(|p| !p.is_absolute()) {
            return bad("adb.program must be an absolute path".into());
        }
        if !(60..=86_400).contains(&a.max_duration_secs) {
            return bad("adb.max_duration_secs must be between 60 and 86400".into());
        }
        if a.max_bytes < 32 << 20 {
            return bad("adb.max_bytes must be at least 33554432".into());
        }
        if self.ssh.program.as_ref().is_some_and(|p| !p.is_absolute()) {
            return bad("ssh.program must be an absolute path".into());
        }
        let l = &self.live;
        if !(60..=86_400).contains(&l.max_duration_secs) {
            return bad("live.max_duration_secs must be between 60 and 86400".into());
        }
        if l.max_bytes < 32 << 20 {
            return bad("live.max_bytes must be at least 33554432".into());
        }
        let sources = &l.sources;
        if sources.len() > MAX_NAMED_SOURCES {
            return bad(format!("at most {MAX_NAMED_SOURCES} live.sources"));
        }
        for (i, n) in sources.iter().enumerate() {
            let name_ok = !n.name.is_empty()
                && n.name.len() <= 64
                && n.name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
            if !name_ok {
                return bad(format!(
                    "live.sources: name `{}` must be 1 to 64 letters, digits, . _ or -",
                    n.name
                ));
            }
            if sources[..i].iter().any(|o| o.name == n.name) {
                return bad(format!("live.sources: `{}` is declared twice", n.name));
            }
            if n.file.is_some() == n.journal {
                return bad(format!(
                    "live.sources `{}`: give either file or journal = true",
                    n.name
                ));
            }
            if n.unit.is_some() && !n.journal || n.format.is_some() && n.journal {
                return bad(format!(
                    "live.sources `{}`: unit goes with journal, format with file",
                    n.name
                ));
            }
        }
        validate_rules(&self.redaction.rules, origin)
    }
}

/// Checks extra redaction rules: names, bounded patterns, existing groups.
pub fn validate_rules(rules: &[RuleConfig], origin: &str) -> Result<()> {
    if rules.len() > MAX_EXTRA_RULES {
        return Err(Error::InvalidQuery(format!(
            "{origin}: at most {MAX_EXTRA_RULES} redaction rules"
        )));
    }
    for r in rules {
        crate::render::redact::compile_rule(r)
            .map_err(|e| Error::InvalidQuery(format!("{origin}: {e}")))?;
    }
    Ok(())
}

/// User configuration directory: `$XDG_CONFIG_HOME/logscope` (`~/.config/logscope`) on Unix,
/// `%APPDATA%\LogScope` on Windows.
pub fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("LogScope"));
    }
    match std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        Some(d) => Some(PathBuf::from(d).join("logscope")),
        None => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/logscope")),
    }
}

/// Configuration file path (`LOGSCOPE_CONFIG` or the default location).
pub fn config_path() -> Option<PathBuf> {
    match std::env::var_os(CONFIG_ENV).filter(|p| !p.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None => config_dir().map(|d| d.join("config.toml")),
    }
}

/// Parses a configuration text.
pub fn parse(text: &str, origin: &str) -> Result<Config> {
    let config: Config =
        toml::from_str(text).map_err(|e| Error::InvalidQuery(format!("{origin}: {e}")))?;
    config.validate(origin)?;
    Ok(config)
}

/// Reads a bounded TOML file; `None` when it does not exist.
pub fn read_bounded(path: &Path) -> Result<Option<String>> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(path, e)),
        Ok(m) if m.len() > MAX_CONFIG_BYTES => Err(Error::InvalidQuery(format!(
            "{} is larger than {MAX_CONFIG_BYTES} bytes",
            path.display()
        ))),
        Ok(_) => std::fs::read_to_string(path)
            .map(Some)
            .map_err(|e| Error::io(path, e)),
    }
}

/// Loads the configuration at `path` (defaults when absent).
pub fn load(path: Option<&Path>) -> Result<Config> {
    let Some(path) = path else {
        return Ok(Config::default());
    };
    match read_bounded(path)? {
        None => Ok(Config::default()),
        Some(text) => parse(&text, &path.display().to_string()),
    }
}

/// Project redaction rules (`.logscope/redaction.toml` at the project root). They can only
/// add masking, never remove any, so they are loaded without further authorisation.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProjectRedaction {
    rules: Vec<RuleConfig>,
}

/// Path of the project redaction rules.
pub fn project_rules_path(project: &Path) -> PathBuf {
    project.join(".logscope").join("redaction.toml")
}

/// Loads the project's additional redaction rules, if any.
pub fn load_project_rules(project: &Path) -> Result<Vec<RuleConfig>> {
    let path = project_rules_path(project);
    let Some(text) = read_bounded(&path)? else {
        return Ok(Vec::new());
    };
    let origin = ".logscope/redaction.toml";
    let parsed: ProjectRedaction =
        toml::from_str(&text).map_err(|e| Error::InvalidQuery(format!("{origin}: {e}")))?;
    validate_rules(&parsed.rules, origin)?;
    Ok(parsed.rules)
}

/// Installs the configuration and the redaction policy of this process: the configured and
/// project rules (additive) and, when stable substitutions are enabled, the salt.
pub fn install_process(
    config: Config,
    project_rules: &[RuleConfig],
    salt: Option<[u8; 32]>,
) -> Result<()> {
    let mut extra = Vec::new();
    for r in config.redaction.rules.iter().chain(project_rules) {
        extra.push(crate::render::redact::compile_rule(r).map_err(Error::InvalidQuery)?);
    }
    let salt = if config.redaction.stable_substitutions {
        salt
    } else {
        None
    };
    crate::render::redact::install(crate::render::redact::Policy { extra, salt });
    install(config);
    Ok(())
}

static CURRENT: OnceLock<Config> = OnceLock::new();

/// Installs the process-wide configuration (first call wins).
pub fn install(config: Config) {
    let _ = CURRENT.set(config);
}

/// The installed configuration, or the defaults.
pub fn current() -> &'static Config {
    CURRENT.get_or_init(Config::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        assert_eq!(parse("", "t").unwrap(), Config::default());
        let c = parse(
            "[budget]\ninvestigation_hard_tokens = 60000\ncall_target_tokens = 1500\n[redaction]\nstable_substitutions = false\n[[redaction.rules]]\nname = \"host\"\npattern = 'internal\\.[a-z]+\\.corp'\n",
            "t",
        )
        .unwrap();
        assert_eq!(c.budget.investigation_hard_tokens, Some(60_000));
        assert!(!c.redaction.stable_substitutions);
        let c = parse(
            "[capture]\ntransparent_mode = \"wrap\"\n[[capture.wrap_candidates]]\nprogram = \"adb\"\nargs_prefix = [\"logcat\", \"-d\"]\n",
            "t",
        )
        .unwrap();
        assert_eq!(c.capture.transparent_mode, TransparentMode::Wrap);
        assert_eq!(c.capture.wrap_candidates[0].args_prefix, ["logcat", "-d"]);
        let c = parse(
            "[index]\nmax_cache_bytes = 1073741824\nretention_days = 0\n",
            "t",
        )
        .unwrap();
        assert_eq!(c.index.max_cache_bytes, 1 << 30);
        assert_eq!(c.index.retention_days, 0);
        let c = parse(
            "[[live.sources]]\nname = \"api\"\nssh = \"web-1\"\nfile = \"/var/log/api.log\"\nformat = \"syslog\"\n[[live.sources]]\nname = \"db\"\nssh = \"admin@db-1\"\njournal = true\nunit = \"postgresql.service\"\n",
            "t",
        )
        .unwrap();
        assert_eq!(c.live.sources.len(), 2);
        assert_eq!(
            c.live.sources[1].unit.as_deref(),
            Some("postgresql.service")
        );
        let c = parse("[live]\nmcp_tool = true\nmax_duration_secs = 600\n", "t").unwrap();
        assert!(c.live.mcp_tool);
        assert_eq!(c.live.max_duration_secs, 600);
        assert_eq!(c.live.max_bytes, 256 << 20);
        let c = parse("[adb]\nmcp_tool = true\nmax_duration_secs = 600\n", "t").unwrap();
        assert!(c.adb.mcp_tool);
        assert_eq!(c.adb.max_duration_secs, 600);
        for bad in [
            "[adb]\nprogram = \"adb\"\n",
            "[adb]\nmax_duration_secs = 10\n",
            "[adb]\nmax_bytes = 1000\n",
            "[adb]\ncommand = \"shell\"\n",
            "[ssh]\nprogram = \"ssh\"\n",
            "[live]\nmax_duration_secs = 86401\n",
            "[live]\nmax_bytes = 1000\n",
            "[[live.sources]]\nname = \"a b\"\nssh = \"box\"\njournal = true\n",
            "[[live.sources]]\nname = \"a\"\nssh = \"box\"\n",
            "[[live.sources]]\nname = \"a\"\nssh = \"box\"\njournal = true\nfile = \"/x\"\n",
            "[[live.sources]]\nname = \"a\"\nssh = \"box\"\nfile = \"/x\"\nunit = \"u\"\n",
            "[[live.sources]]\nname = \"a\"\nssh = \"box\"\njournal = true\nformat = \"syslog\"\n",
            "[[live.sources]]\nname = \"a\"\nssh = \"box\"\njournal = true\n[[live.sources]]\nname = \"a\"\nssh = \"box\"\njournal = true\n",
            "[[live.sources]]\nname = \"a\"\nssh = \"box\"\njournal = true\ncommand = \"rm\"\n",
            "[ssh]\nhost = \"box\"\n",
            "[budget]\ncall_target_tokens = 99999\n",
            "[capture]\nmax_stream_bytes = 10\n",
            "[index]\nmax_cache_bytes = 1000\n",
            "[capture]\ntimeout_secs = 0\n",
            "[budget]\ninvestigation_soft_tokens = 10\n",
            "[budgets]\n",
            "[access]\nallowed_roots = [\"logs\"]\n",
            "[capture]\ntransparent_mode = \"always\"\n",
            "[[capture.wrap_candidates]]\nprogram = \"/usr/bin/cargo\"\n",
            "[[capture.wrap_candidates]]\nprogram = \"cargo\"\nargs_prefix = [\"test;\"]\n",
            "[[capture.wrap_candidates]]\nprogram = \"logscope\"\n",
            "[[redaction.rules]]\nname = \"x\"\npattern = '('\n",
            "[[redaction.rules]]\nname = \"x\"\npattern = 'a(b)'\nkeep_group = 2\n",
            "[[redaction.rules]]\nname = \"bad name\"\npattern = 'a'\n",
        ] {
            assert!(parse(bad, "t").is_err(), "{bad}");
        }
    }

    #[test]
    fn missing_file_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load(Some(&dir.path().join("none.toml"))).unwrap(),
            Config::default()
        );
        assert!(load_project_rules(dir.path()).unwrap().is_empty());
        std::fs::create_dir_all(dir.path().join(".logscope")).unwrap();
        std::fs::write(
            project_rules_path(dir.path()),
            "[[rules]]\nname = \"ticket\"\npattern = 'TICKET-[0-9]+'\n",
        )
        .unwrap();
        assert_eq!(load_project_rules(dir.path()).unwrap().len(), 1);
    }
}

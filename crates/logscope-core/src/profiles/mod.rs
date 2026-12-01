//! Domain profiles (spec section 12): versioned TOML, local, composable, no scripts.
//!
//! A profile brings component patterns, weighted terms, protected fields, typed metrics and
//! bounded relations to other profiles. Profiles are score inputs only: they never exclude a
//! component (spec section 7.3). Built-in profiles are compiled in; user profiles are read
//! from a directory and override a built-in profile with the same id.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use logscope_model::{Error, Result};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

pub const PROFILE_SCHEMA_VERSION: u32 = 1;
const MAX_PATTERNS: usize = 64;
const MAX_TERMS: usize = 200;
const MAX_RELATED: usize = 8;
const MAX_PATTERN_LEN: usize = 512;
const MAX_TERM_LEN: usize = 128;
const REGEX_SIZE_LIMIT: usize = 1 << 20;
/// Largest profile file read.
const MAX_PROFILE_BYTES: u64 = 256 * 1024;

/// Environment variable naming the user profile directory.
pub const PROFILES_DIR_ENV: &str = "LOGSCOPE_PROFILES_DIR";

const BUILTIN: &[(&str, &str)] = &[
    (
        "android-playback.toml",
        include_str!("../../profiles/android-playback.toml"),
    ),
    (
        "android-drm.toml",
        include_str!("../../profiles/android-drm.toml"),
    ),
    (
        "android-chromium.toml",
        include_str!("../../profiles/android-chromium.toml"),
    ),
    (
        "android-hbbtv.toml",
        include_str!("../../profiles/android-hbbtv.toml"),
    ),
    (
        "android-network.toml",
        include_str!("../../profiles/android-network.toml"),
    ),
    (
        "android-crash.toml",
        include_str!("../../profiles/android-crash.toml"),
    ),
    (
        "android-system.toml",
        include_str!("../../profiles/android-system.toml"),
    ),
    (
        "android-hdmi.toml",
        include_str!("../../profiles/android-hdmi.toml"),
    ),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermSpec {
    pub value: String,
    #[serde(default = "default_weight")]
    pub weight: f64,
}

fn default_weight() -> f64 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricSpec {
    pub name: String,
    #[serde(default)]
    pub unit: Option<String>,
    /// Regex with a named group `value`.
    pub pattern: String,
    /// Values below this are critical (first critical point and count reported).
    #[serde(default)]
    pub critical_below: Option<f64>,
    /// Values above this are critical.
    #[serde(default)]
    pub critical_above: Option<f64>,
}

/// A categorical state whose changes are reported (spec section 8.4): the pattern's `value`
/// group is the state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionSpec {
    pub name: String,
    pub pattern: String,
    /// States whose entries are critical transitions (exact values).
    #[serde(default)]
    pub critical: Vec<String>,
}

/// A profile as written in TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSpec {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub component_patterns: Vec<String>,
    #[serde(default)]
    pub related_profiles: Vec<String>,
    #[serde(default)]
    pub protected_fields: Vec<String>,
    #[serde(default)]
    pub terms: Vec<TermSpec>,
    #[serde(default)]
    pub metrics: Vec<MetricSpec>,
    #[serde(default)]
    pub transitions: Vec<TransitionSpec>,
}

/// Where a profile comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileOrigin {
    Builtin,
    User,
}

/// A validated profile with compiled patterns.
#[derive(Debug, Clone)]
pub struct Profile {
    pub spec: ProfileSpec,
    pub origin: ProfileOrigin,
    /// True when a user profile replaced the built-in one with the same id.
    pub overrides_builtin: bool,
    pub component_patterns: Vec<Regex>,
    /// Compiled metric patterns, in `spec.metrics` order.
    pub metrics: Vec<Regex>,
    /// Compiled transition patterns, in `spec.transitions` order.
    pub transitions: Vec<Regex>,
}

impl Profile {
    pub fn id(&self) -> &str {
        &self.spec.id
    }

    /// Whether a component name matches one of the profile's patterns.
    pub fn matches_component(&self, name: &str) -> bool {
        self.component_patterns.iter().any(|r| r.is_match(name))
    }
}

fn bounded_regex(pattern: &str, what: &str) -> Result<Regex> {
    if pattern.len() > MAX_PATTERN_LEN {
        return Err(Error::InvalidQuery(format!(
            "{what}: pattern longer than {MAX_PATTERN_LEN} bytes"
        )));
    }
    RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| Error::InvalidQuery(format!("{what}: invalid pattern: {e}")))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

/// Parses and validates one profile (strict schema, bounded regexes and sizes).
pub fn parse_profile(text: &str, origin: ProfileOrigin) -> Result<Profile> {
    let spec: ProfileSpec =
        toml::from_str(text).map_err(|e| Error::InvalidQuery(format!("profile: {e}")))?;
    let bad = |m: String| Err(Error::InvalidQuery(format!("profile `{}`: {m}", spec.id)));
    if spec.schema_version != PROFILE_SCHEMA_VERSION {
        return bad(format!(
            "unsupported schema_version {}",
            spec.schema_version
        ));
    }
    if !valid_id(&spec.id) {
        return bad("id must be 1 to 64 characters among a-z 0-9 . _ -".into());
    }
    if spec.component_patterns.len() > MAX_PATTERNS
        || spec.terms.len() > MAX_TERMS
        || spec.related_profiles.len() > MAX_RELATED
    {
        return bad(format!(
            "at most {MAX_PATTERNS} patterns, {MAX_TERMS} terms and {MAX_RELATED} related profiles"
        ));
    }
    for t in &spec.terms {
        if t.value.trim().is_empty() || t.value.len() > MAX_TERM_LEN {
            return bad(format!("terms must be 1 to {MAX_TERM_LEN} bytes"));
        }
        if !(t.weight > 0.0 && t.weight <= 3.0) {
            return bad(format!("term `{}`: weight must be in (0, 3]", t.value));
        }
    }
    if let Some(r) = spec.related_profiles.iter().find(|r| !valid_id(r)) {
        return bad(format!("invalid related profile id `{r}`"));
    }
    if spec.metrics.len() + spec.transitions.len() > MAX_PATTERNS {
        return bad(format!("at most {MAX_PATTERNS} metrics and transitions"));
    }
    let mut metrics = Vec::new();
    for m in &spec.metrics {
        let regex = bounded_regex(&m.pattern, &format!("metric {}", m.name))?;
        if !regex.capture_names().any(|n| n == Some("value")) {
            return bad(format!("metric `{}` needs a named group `value`", m.name));
        }
        metrics.push(regex);
    }
    let mut transitions = Vec::new();
    for t in &spec.transitions {
        let regex = bounded_regex(&t.pattern, &format!("transition {}", t.name))?;
        if !regex.capture_names().any(|n| n == Some("value")) {
            return bad(format!(
                "transition `{}` needs a named group `value`",
                t.name
            ));
        }
        if t.critical.len() > MAX_TERMS || t.critical.iter().any(|s| s.trim().is_empty()) {
            return bad(format!(
                "transition `{}`: at most {MAX_TERMS} non-empty critical states",
                t.name
            ));
        }
        transitions.push(regex);
    }
    if let Some(m) = spec.metrics.iter().find(|m| {
        [m.critical_below, m.critical_above]
            .iter()
            .flatten()
            .any(|v| !v.is_finite())
    }) {
        return bad(format!(
            "metric `{}`: critical thresholds must be finite",
            m.name
        ));
    }
    let component_patterns = spec
        .component_patterns
        .iter()
        .map(|p| bounded_regex(p, &format!("profile `{}`", spec.id)))
        .collect::<Result<_>>()?;
    Ok(Profile {
        spec,
        origin,
        overrides_builtin: false,
        component_patterns,
        metrics,
        transitions,
    })
}

/// Default user profile directory: `LOGSCOPE_PROFILES_DIR`, otherwise
/// `$XDG_CONFIG_HOME/logscope/profiles` (`~/.config/...`) on Unix and
/// `%APPDATA%\LogScope\profiles` on Windows.
pub fn default_profiles_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(PROFILES_DIR_ENV).filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    crate::config::config_dir().map(|d| d.join("profiles"))
}

/// The profiles available to a query.
#[derive(Debug, Clone, Default)]
pub struct ProfileSet {
    profiles: BTreeMap<String, Profile>,
    /// Problems with user profiles (skipped, never fatal).
    pub warnings: Vec<String>,
}

impl ProfileSet {
    /// Built-in profiles only.
    pub fn builtin() -> Self {
        let mut set = Self::default();
        for (name, text) in BUILTIN {
            let profile = parse_profile(text, ProfileOrigin::Builtin)
                .unwrap_or_else(|e| panic!("built-in profile {name} is invalid: {e}"));
            set.profiles.insert(profile.spec.id.clone(), profile);
        }
        set
    }

    /// Built-in profiles, then the `*.toml` files of `dir` (if it exists), which override
    /// built-in profiles with the same id. Invalid user files are reported and skipped.
    pub fn load(dir: Option<&Path>) -> Self {
        let mut set = Self::builtin();
        let Some(dir) = dir else { return set };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return set;
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        for path in files {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let text = match std::fs::metadata(&path) {
                Ok(m) if m.len() > MAX_PROFILE_BYTES => {
                    set.warnings.push(format!(
                        "user profile {name}: larger than {MAX_PROFILE_BYTES} bytes, skipped"
                    ));
                    continue;
                }
                Ok(_) => std::fs::read_to_string(&path),
                Err(e) => Err(e),
            };
            let parsed = text
                .map_err(|e| Error::io(&name, e))
                .and_then(|t| parse_profile(&t, ProfileOrigin::User));
            match parsed {
                Ok(mut profile) => {
                    profile.overrides_builtin = set
                        .profiles
                        .get(profile.id())
                        .is_some_and(|p| p.origin == ProfileOrigin::Builtin);
                    set.profiles.insert(profile.spec.id.clone(), profile);
                }
                Err(e) => set
                    .warnings
                    .push(format!("user profile {name} skipped: {e}")),
            }
        }
        set
    }

    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.profiles.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Profile> {
        self.profiles.values()
    }

    pub fn ids(&self) -> Vec<&str> {
        self.profiles.keys().map(String::as_str).collect()
    }

    /// The requested profiles plus their direct relations (one level, bounded): relations
    /// are suggestions, not recursive dependencies. Unknown requested ids are an error;
    /// unknown related ids are ignored.
    pub fn resolve(&self, requested: &[String]) -> Result<Vec<&Profile>> {
        let mut out: Vec<&Profile> = Vec::new();
        for id in requested {
            let profile = self.get(id).ok_or_else(|| {
                Error::InvalidQuery(format!(
                    "unknown profile `{id}` (available: {})",
                    self.ids().join(", ")
                ))
            })?;
            if !out.iter().any(|p| p.id() == profile.id()) {
                out.push(profile);
            }
        }
        let direct: Vec<&Profile> = out.clone();
        for profile in direct {
            for related in &profile.spec.related_profiles {
                if let Some(r) = self.get(related)
                    && !out.iter().any(|p| p.id() == r.id())
                {
                    out.push(r);
                }
            }
        }
        Ok(out)
    }

    /// Profiles with at least one component pattern matching one of `components`.
    pub fn matching<'a>(&self, components: impl Iterator<Item = &'a str> + Clone) -> Vec<&str> {
        self.profiles
            .values()
            .filter(|p| components.clone().any(|c| p.matches_component(c)))
            .map(|p| p.id())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_profiles_are_valid_and_related_ids_exist() {
        let set = ProfileSet::builtin();
        assert_eq!(set.ids().len(), BUILTIN.len());
        for p in set.iter() {
            for r in &p.spec.related_profiles {
                assert!(set.get(r).is_some(), "{} relates to unknown {r}", p.id());
            }
        }
        let playback = set.get("android.playback").unwrap();
        assert!(playback.matches_component("ExoPlayerImplInternal"));
        assert!(playback.matches_component("MediaCodec"));
        assert!(!playback.matches_component("bt_hci"));
    }

    #[test]
    fn corpus_vendor_tag_is_unknown_to_every_profile() {
        // The i03 incident relies on a vendor tag that no profile names (spec section 16, M4
        // acceptance): profiles must not be tuned to the corpus answers.
        let set = ProfileSet::builtin();
        assert!(set.iter().all(|p| !p.matches_component("vhal_dpx")));
    }

    #[test]
    fn resolve_adds_direct_relations_once() {
        let set = ProfileSet::builtin();
        let resolved = set.resolve(&["android.playback".into()]).unwrap();
        assert_eq!(resolved[0].id(), "android.playback");
        assert!(resolved.len() > 1);
        let mut ids: Vec<&str> = resolved.iter().map(|p| p.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), resolved.len());
        assert!(set.resolve(&["nope".into()]).is_err());
    }

    #[test]
    fn strict_validation() {
        let ok = "schema_version = 1\nid = \"x.y\"\nname = \"X\"\n";
        assert!(parse_profile(ok, ProfileOrigin::User).is_ok());
        for bad in [
            "schema_version = 2\nid = \"x\"\nname = \"X\"\n",
            "schema_version = 1\nid = \"X Y\"\nname = \"X\"\n",
            "schema_version = 1\nid = \"x\"\nname = \"X\"\nunknown = 1\n",
            "schema_version = 1\nid = \"x\"\nname = \"X\"\ncomponent_patterns = [\"(\"]\n",
            "schema_version = 1\nid = \"x\"\nname = \"X\"\n[[terms]]\nvalue = \"a\"\nweight = 9.0\n",
            "schema_version = 1\nid = \"x\"\nname = \"X\"\n[[metrics]]\nname = \"m\"\npattern = \"[0-9]+\"\n",
        ] {
            assert!(parse_profile(bad, ProfileOrigin::User).is_err(), "{bad}");
        }
    }

    #[test]
    fn user_profiles_override_and_bad_files_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("playback.toml"),
            "schema_version = 1\nid = \"android.playback\"\nname = \"Mine\"\ncomponent_patterns = ['(?i)myplayer']\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.toml"), "id = ").unwrap();
        let set = ProfileSet::load(Some(dir.path()));
        let p = set.get("android.playback").unwrap();
        assert_eq!(p.spec.name, "Mine");
        assert!(p.overrides_builtin);
        assert_eq!(set.warnings.len(), 1);
    }
}

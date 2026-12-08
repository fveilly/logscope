//! Global component ranking (spec sections 7.2 and 7.3, `rank_components`).
//!
//! One pass over every event of the source scores each component (or process) with
//! normalised features: content (terms from the client and the profiles, capped per message
//! template against the chatty-tag bias), component relevance (profile patterns, names),
//! time concentration around known anchors, activity bursts and severity. Absent features
//! are left out of the weighted mean. Part of the top-k is reserved for exploratory
//! candidates unknown to the profiles, each with the clue that justifies it. A score is a
//! relevance order, never a probability of causality.

use std::collections::{BTreeMap, HashMap};

use logscope_model::{CancelToken, Error, EventRef, Result};
use regex::bytes::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use serde::{Deserialize, Serialize};

use super::correlate::{common_limit, id_tokens, tokens_of};
use super::raw::RawReader;
use super::relevance::{combine, severity_weight, template_key};
use crate::ingest::Snapshot;
use crate::profiles::{Profile, ProfileSet};
use crate::store::index::{EventIndex, NONE_U16, NONE_U32, severity_from_code};
use logscope_model::Severity;

pub const DEFAULT_TOP_K: usize = 12;
pub const MAX_TOP_K: usize = 50;
pub const DEFAULT_WINDOW_MS: u64 = 30_000;
const MAX_CLIENT_TERMS: usize = 32;
const MAX_TERM_LEN: usize = 512;
const MAX_ANCHORS: usize = 10;
const MAX_ALL_TERMS: usize = 256;
/// Weight of the client's own terms against profile terms.
const CLIENT_TERM_WEIGHT: f64 = 1.5;
/// Occurrences of one template counted in the content score.
const TEMPLATE_CAP: u32 = 3;
/// Templates tracked per group; beyond, new templates count once each.
const MAX_TEMPLATES_PER_GROUP: usize = 4_096;
const BUCKET_NANOS: i128 = 10_000_000_000;
const MAX_BUCKETS_PER_GROUP: usize = 100_000;
const REFS_PER_GROUP: usize = 3;
const EXPLORATORY_SHARE: f64 = 0.2;

const W_CONTENT: f64 = 0.30;
const W_COMPONENT: f64 = 0.15;
const W_TEMPORAL: f64 = 0.25;
const W_ANOMALY: f64 = 0.15;
const W_SEVERITY: f64 = 0.05;
/// Shared identifiers with the anchors (M7, ADR-0019); absent without anchors or without a
/// usable identifier.
const W_CORRELATION: f64 = 0.10;

/// What groups are ranked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    #[default]
    Component,
    Pid,
}

/// Ranking request (spec section 7.2): the client turns the symptom into terms, profiles and
/// anchors; the engine does no language interpretation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RankSpec {
    /// Symptoms and keywords (literal, case-insensitive).
    pub terms: Vec<String>,
    /// Profile ids; their direct relations are added.
    pub profiles: Vec<String>,
    /// Event ids known to be part of the incident.
    pub anchors: Vec<String>,
    /// Half-width of the window around each anchor.
    pub window_ms: u64,
    pub group_by: GroupBy,
    pub top_k: usize,
    /// Reserve part of the top-k for candidates unknown to the profiles.
    pub include_unknown: bool,
}

impl Default for RankSpec {
    fn default() -> Self {
        Self {
            terms: Vec::new(),
            profiles: Vec::new(),
            anchors: Vec::new(),
            window_ms: DEFAULT_WINDOW_MS,
            group_by: GroupBy::Component,
            top_k: DEFAULT_TOP_K,
            include_unknown: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RankedGroup {
    /// Component name, `(none)`, or the process id.
    pub key: String,
    pub score: f64,
    pub features: BTreeMap<&'static str, f64>,
    pub matched_events: u64,
    pub total_events: u64,
    pub warn: u64,
    pub error: u64,
    pub fatal: u64,
    /// Selected profiles whose patterns match the component.
    pub profiles: Vec<String>,
    /// Most frequent components of a process (group by pid).
    pub components: Vec<String>,
    /// Rows of representative events.
    pub refs: Vec<usize>,
    pub reasons: Vec<String>,
    pub exploratory: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RankOutcome {
    pub groups: Vec<RankedGroup>,
    /// Groups scored (all of them: the pass is complete).
    pub groups_total: usize,
    pub profiles_used: Vec<String>,
    pub terms_used: usize,
    pub warnings: Vec<String>,
}

struct Term {
    label: String,
    weight: f64,
}

#[derive(Default)]
struct Acc {
    total: u64,
    warn: u64,
    error: u64,
    fatal: u64,
    matched: u64,
    capped_weight: f64,
    hit: Vec<bool>,
    templates: HashMap<u64, u32>,
    /// (event score, row, template) of the best events, distinct templates.
    best: Vec<(f64, usize, u64)>,
    in_window: u64,
    buckets: HashMap<i128, u32>,
    /// Current run of events in one bucket, added to `buckets` when the bucket changes.
    run: Option<(i128, u32)>,
    timed: u64,
    components: HashMap<u32, u64>,
    first_row: usize,
    /// Occurrences and first row of each template of the group (at most
    /// `MAX_TEMPLATES_PER_GROUP`), to fill the representatives with its one-off events.
    all_templates: HashMap<u64, (u32, usize)>,
    /// Events per set of anchor identifiers they contain (bit i: identifier i).
    id_masks: HashMap<u64, u32>,
}

/// Anchor identifiers kept after the base-rate check, for the correlation feature.
struct Correlation {
    valid: u64,
    /// Share of the source's events that carry a valid identifier.
    base_rate: f64,
    tokens: Vec<String>,
}

impl Acc {
    fn count_bucket(&mut self, bucket: i128) {
        match &mut self.run {
            Some((b, n)) if *b == bucket => *n += 1,
            _ => {
                self.flush_run();
                self.run = Some((bucket, 1));
            }
        }
    }

    /// No other bucket of the group was counted during the run, so one cap check for the
    /// whole run gives the same counts as one per event.
    fn flush_run(&mut self) {
        if let Some((bucket, n)) = self.run.take()
            && (self.buckets.len() < MAX_BUCKETS_PER_GROUP || self.buckets.contains_key(&bucket))
        {
            *self.buckets.entry(bucket).or_default() += n;
        }
    }

    fn offer(&mut self, score: f64, row: usize, template: u64) {
        // A template keeps its first event, the start of the pattern, with its best score.
        if let Some(existing) = self.best.iter_mut().find(|b| b.2 == template) {
            existing.0 = existing.0.max(score);
        } else if self.best.len() < REFS_PER_GROUP {
            self.best.push((score, row, template));
        } else if let Some(worst) = self
            .best
            .iter_mut()
            .min_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)))
            && score > worst.0
        {
            *worst = (score, row, template);
        }
    }
}

fn validate(spec: &RankSpec) -> Result<()> {
    let bad = |m: String| Err(Error::InvalidQuery(m));
    if spec.top_k == 0 || spec.top_k > MAX_TOP_K {
        return bad(format!("top_k must be between 1 and {MAX_TOP_K}"));
    }
    if spec.terms.len() > MAX_CLIENT_TERMS {
        return bad(format!("at most {MAX_CLIENT_TERMS} terms"));
    }
    if spec
        .terms
        .iter()
        .any(|t| t.trim().is_empty() || t.len() > MAX_TERM_LEN)
    {
        return bad(format!("terms must be 1 to {MAX_TERM_LEN} bytes"));
    }
    if spec.anchors.len() > MAX_ANCHORS {
        return bad(format!("at most {MAX_ANCHORS} anchors"));
    }
    Ok(())
}

/// Client terms first, then profile terms; case-insensitive duplicates keep the highest
/// weight.
fn collect_terms(spec: &RankSpec, profiles: &[&Profile]) -> Vec<Term> {
    let mut terms: Vec<Term> = Vec::new();
    let mut add = |label: &str, weight: f64| {
        let label = label.trim();
        if let Some(t) = terms
            .iter_mut()
            .find(|t| t.label.eq_ignore_ascii_case(label))
        {
            t.weight = t.weight.max(weight);
        } else if terms.len() < MAX_ALL_TERMS {
            terms.push(Term {
                label: label.to_owned(),
                weight,
            });
        }
    };
    for t in &spec.terms {
        add(t, CLIENT_TERM_WEIGHT);
    }
    for p in profiles {
        for t in &p.spec.terms {
            add(&t.value, t.weight);
        }
    }
    terms
}

/// Pattern of a term: literal, from a word start (`AIT` does not match "wait", `throttl`
/// still matches "throttled"), and whole when it ends with a digit (`502` not in "5023").
fn term_pattern(label: &str) -> String {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut pattern = String::new();
    if word(label.chars().next()) {
        pattern.push_str(r"\b");
    }
    pattern.push_str(&regex::escape(label));
    if label.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        pattern.push_str(r"\b");
    }
    pattern
}

/// The term set, behind a single regex of the same patterns: most messages match no term,
/// and the regex rejects them with literal search and an early exit, which the set cannot.
fn term_set(terms: &[Term]) -> Result<Option<(Regex, RegexSet)>> {
    if terms.is_empty() {
        return Ok(None);
    }
    let patterns: Vec<String> = terms.iter().map(|t| term_pattern(&t.label)).collect();
    let error = |e: regex::Error| Error::InvalidQuery(format!("terms: {e}"));
    let any = RegexBuilder::new(
        &patterns
            .iter()
            .map(|p| format!("(?:{p})"))
            .collect::<Vec<_>>()
            .join("|"),
    )
    .case_insensitive(true)
    .size_limit(8 << 20)
    .dfa_size_limit(8 << 20)
    .build()
    .map_err(error)?;
    let set = RegexSetBuilder::new(&patterns)
        .case_insensitive(true)
        .size_limit(8 << 20)
        .dfa_size_limit(8 << 20)
        .build()
        .map_err(error)?;
    Ok(Some((any, set)))
}

/// Ranks the components (or processes) of an indexed snapshot.
pub fn rank(
    snapshot: &Snapshot,
    index: &EventIndex,
    profile_set: &ProfileSet,
    spec: &RankSpec,
    cancel: &CancelToken,
) -> Result<RankOutcome> {
    validate(spec)?;
    let profiles = profile_set.resolve(&spec.profiles)?;
    let terms = collect_terms(spec, &profiles);
    let set = term_set(&terms)?;
    let c = &index.columns;

    let mut anchors = Vec::new();
    let mut anchor_rows = Vec::new();
    let mut untimed = Vec::new();
    for a in &spec.anchors {
        let reference: EventRef = a.parse()?;
        let row = index.resolve(&reference)?;
        anchor_rows.push(row);
        let d = c.time_domain[row];
        // Without a timestamp the anchor still brings its identifiers; time proximity is
        // left out (spec section 7.3).
        if d == NONE_U16 {
            untimed.push(a.as_str());
            continue;
        }
        anchors.push((
            d,
            index.domains[usize::from(d)].order_value(c.time_key[row]),
        ));
    }
    let half = i128::from(spec.window_ms) * 1_000_000;
    // At most 64 identifiers, one bit each.
    let id_tokens_list = if anchor_rows.is_empty() {
        Vec::new()
    } else {
        tokens_of(snapshot, index, &anchor_rows, 64)?
    };
    let id_position: HashMap<&[u8], usize> = id_tokens_list
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_slice(), i))
        .collect();
    let mut id_events = vec![0u64; id_tokens_list.len()];

    let mut groups: HashMap<u32, Acc> = HashMap::new();
    let mut all_in_window = 0u64;
    let mut reader = RawReader::new(snapshot)?;
    let mut hits = Vec::new();
    for row in 0..index.len() {
        if row % 65_536 == 0 {
            cancel.check()?;
        }
        let view = index.event(row);
        let key = match spec.group_by {
            GroupBy::Component => c.component[row],
            GroupBy::Pid => c.pid[row],
        };
        let acc = groups.entry(key).or_insert_with(|| Acc {
            hit: vec![false; terms.len()],
            first_row: row,
            ..Acc::default()
        });
        acc.total += 1;
        let sev = severity_from_code(c.severity[row]);
        match sev {
            Some(Severity::Warn) => acc.warn += 1,
            Some(Severity::Error) => acc.error += 1,
            Some(Severity::Fatal) => acc.fatal += 1,
            _ => {}
        }
        if spec.group_by == GroupBy::Pid {
            *acc.components.entry(c.component[row]).or_default() += 1;
        }
        let d = c.time_domain[row];
        // Distance to the nearest anchor, for events within an anchor's window.
        let mut nearest: Option<i128> = None;
        if d != NONE_U16 {
            let domain = &index.domains[usize::from(d)];
            let v = domain.order_value(c.time_key[row]);
            acc.timed += 1;
            let bucket = v.div_euclid(BUCKET_NANOS);
            acc.count_bucket(bucket);
            nearest = anchors
                .iter()
                .filter(|(ad, _)| domain.comparable_with(&index.domains[usize::from(*ad)]))
                .map(|(_, centre)| (v - centre).abs())
                .filter(|distance| *distance <= half)
                .min();
            if nearest.is_some() {
                acc.in_window += 1;
                all_in_window += 1;
            }
        }

        let raw = reader.read(view.byte_start(), view.byte_len())?;
        let message = &raw[view.message_offset().min(raw.len())..];
        let template = template_key(c.component[row], c.template[row]);
        if acc.all_templates.len() < MAX_TEMPLATES_PER_GROUP
            || acc.all_templates.contains_key(&template)
        {
            acc.all_templates.entry(template).or_insert((0, row)).0 += 1;
        }
        if !id_position.is_empty() && !anchor_rows.contains(&row) {
            let mut mask = 0u64;
            for t in id_tokens(message) {
                if let Some(&i) = id_position.get(t) {
                    mask |= 1 << i;
                }
            }
            if mask != 0 {
                *acc.id_masks.entry(mask).or_default() += 1;
                for (i, n) in id_events.iter_mut().enumerate() {
                    if mask & (1 << i) != 0 {
                        *n += 1;
                    }
                }
            }
        }
        let mut weight = 0.0;
        // Content is the messages only: a term in the component name is the component
        // feature, not a match of every event of that component.
        if let Some((any, set)) = &set
            && any.is_match(message)
        {
            hits.clear();
            hits.extend(set.matches(message));
            for &i in &hits {
                acc.hit[i] = true;
                weight += terms[i].weight;
            }
        }
        if weight > 0.0 {
            acc.matched += 1;
            let seen = if acc.templates.len() < MAX_TEMPLATES_PER_GROUP
                || acc.templates.contains_key(&template)
            {
                let n = acc.templates.entry(template).or_default();
                *n += 1;
                *n
            } else {
                1
            };
            if seen <= TEMPLATE_CAP {
                acc.capped_weight += weight;
            }
        }
        // Representative events: matching, at least a warning, or near an anchor. With
        // anchors, half of an event's score is its proximity to the nearest one.
        let sev_w = severity_weight(c.severity[row]);
        if weight > 0.0 || sev.is_some_and(|s| s >= Severity::Warn) || nearest.is_some() {
            let mut event_score = 0.5 * (weight / 2.0).min(1.0) + 0.5 * sev_w;
            if !anchors.is_empty() {
                let proximity = nearest.map_or(0.0, |n| 1.0 - n as f64 / half.max(1) as f64);
                event_score = 0.5 * event_score + 0.5 * proximity;
            }
            acc.offer(event_score, row, template);
        }
    }
    reader.finish()?;

    let total_events = index.len() as u64;
    let base_rate = if total_events == 0 {
        0.0
    } else {
        all_in_window as f64 / total_events as f64
    };
    let client_terms = spec.terms.len();
    // Base-rate check: an identifier in no other event, or in too many, is not used.
    let limit = common_limit(index.len());
    let valid = id_events
        .iter()
        .enumerate()
        .filter(|(_, n)| (1..=limit).contains(*n))
        .fold(0u64, |m, (i, _)| m | (1 << i));
    let correlation = (valid != 0).then(|| {
        let carrying: u64 = groups
            .values()
            .flat_map(|a| a.id_masks.iter())
            .filter(|(m, _)| **m & valid != 0)
            .map(|(_, n)| u64::from(*n))
            .sum();
        Correlation {
            valid,
            base_rate: carrying as f64 / total_events.max(1) as f64,
            tokens: id_tokens_list
                .iter()
                .map(|t| String::from_utf8_lossy(t).into_owned())
                .collect(),
        }
    });
    let mut ranked: Vec<RankedGroup> = groups
        .into_iter()
        .map(|(key, mut acc)| {
            acc.flush_run();
            score_group(
                index,
                &terms,
                client_terms,
                &profiles,
                spec,
                anchors.is_empty(),
                base_rate,
                correlation.as_ref(),
                key,
                acc,
            )
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(b.matched_events.cmp(&a.matched_events))
            .then(a.key.cmp(&b.key))
    });
    let groups_total = ranked.len();
    let selected = select(ranked, spec, profile_set, &profiles);
    let mut warnings = Vec::new();
    if !untimed.is_empty() {
        warnings.push(format!(
            "anchor(s) without a timestamp, time proximity left out: {}",
            untimed.join(", ")
        ));
    }
    if !anchors.is_empty() && all_in_window == 0 {
        warnings.push("no event falls within the anchor windows".into());
    }
    Ok(RankOutcome {
        groups: selected,
        groups_total,
        profiles_used: profiles.iter().map(|p| p.id().to_owned()).collect(),
        terms_used: terms.len(),
        warnings,
    })
}

fn group_name(index: &EventIndex, spec: &RankSpec, key: u32) -> String {
    match spec.group_by {
        _ if key == NONE_U32 => "(none)".into(),
        GroupBy::Component => index.strings.get(key).to_owned(),
        GroupBy::Pid => key.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn score_group(
    index: &EventIndex,
    terms: &[Term],
    client_terms: usize,
    profiles: &[&Profile],
    spec: &RankSpec,
    no_anchor: bool,
    base_rate: f64,
    correlation: Option<&Correlation>,
    key: u32,
    acc: Acc,
) -> RankedGroup {
    let name = group_name(index, spec, key);
    let mut components: Vec<(u32, u64)> = acc.components.into_iter().collect();
    components.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let components: Vec<String> = components
        .iter()
        .take(3)
        .map(|(id, _)| {
            if *id == NONE_U32 {
                "(none)".to_owned()
            } else {
                index.strings.get(*id).to_owned()
            }
        })
        .collect();
    // Name used for profile and term matching: the component, or a process's main one.
    let match_names: Vec<&str> = match spec.group_by {
        GroupBy::Component => vec![name.as_str()],
        GroupBy::Pid => components.iter().map(String::as_str).collect(),
    };
    let matching_profiles: Vec<String> = profiles
        .iter()
        .filter(|p| match_names.iter().any(|n| p.matches_component(n)))
        .map(|p| p.id().to_owned())
        .collect();

    let mut reasons = Vec::new();
    let hit_terms: Vec<&Term> = terms
        .iter()
        .zip(&acc.hit)
        .filter(|(_, h)| **h)
        .map(|(t, _)| t)
        .collect();
    let content = (!terms.is_empty()).then(|| {
        let distinct: f64 = hit_terms.iter().map(|t| t.weight).sum();
        let coverage = 1.0 - (-distinct / 2.0).exp();
        let volume = 1.0 - (-acc.capped_weight / 3.0).exp();
        0.5 * coverage + 0.5 * volume
    });
    if !hit_terms.is_empty() {
        let labels: Vec<&str> = hit_terms.iter().take(4).map(|t| t.label.as_str()).collect();
        reasons.push(format!(
            "{} event(s) match {} term(s): {}{}",
            acc.matched,
            hit_terms.len(),
            labels.join(", "),
            if hit_terms.len() > 4 { ", ..." } else { "" }
        ));
    }
    let lower_names: Vec<String> = match_names.iter().map(|n| n.to_lowercase()).collect();
    let named = terms[..client_terms.min(terms.len())].iter().any(|t| {
        lower_names
            .iter()
            .any(|n| n.contains(&t.label.to_lowercase()))
    });
    let component_value = if !matching_profiles.is_empty() {
        1.0
    } else if named {
        0.8
    } else {
        0.0
    };
    let component = (!profiles.is_empty() || client_terms > 0).then_some(component_value);
    if !matching_profiles.is_empty() {
        reasons.push(format!("in profile {}", matching_profiles.join(", ")));
    } else if named {
        reasons.push("name matches a term".into());
    }
    let temporal = (!no_anchor).then(|| {
        if acc.in_window == 0 || base_rate == 0.0 {
            return 0.0;
        }
        let lift = (acc.in_window as f64 / acc.total as f64) / base_rate;
        ((lift - 1.0) / (lift + 1.0)).clamp(0.0, 1.0)
    });
    if let Some(t) = temporal
        && t > 0.0
    {
        reasons.push(format!(
            "{} of {} event(s) near the anchors",
            acc.in_window, acc.total
        ));
    }
    let anomaly = (acc.timed >= 5 && !acc.buckets.is_empty()).then(|| {
        let first = acc.buckets.keys().min().copied().unwrap_or(0);
        let last = acc.buckets.keys().max().copied().unwrap_or(0);
        let span = (last - first + 1) as f64;
        let max = acc.buckets.values().max().copied().unwrap_or(0) as f64;
        let mean = acc.timed as f64 / span;
        let burst = if mean > 0.0 { max / mean } else { 1.0 };
        (burst.ln() / 20f64.ln()).clamp(0.0, 1.0)
    });
    if let Some(a) = anomaly
        && a >= 0.5
    {
        reasons.push("bursty activity".into());
    }
    let correlated = correlation.map(|cor| {
        let (mut shared, mut bits) = (0u64, 0u64);
        for (mask, n) in &acc.id_masks {
            if mask & cor.valid != 0 {
                shared += u64::from(*n);
                bits |= mask & cor.valid;
            }
        }
        let value = if shared == 0 || cor.base_rate == 0.0 {
            0.0
        } else {
            let lift = (shared as f64 / acc.total as f64) / cor.base_rate;
            ((lift - 1.0) / (lift + 1.0)).clamp(0.0, 1.0)
        };
        if shared > 0 {
            let first = cor.tokens[bits.trailing_zeros() as usize].clone();
            reasons.push(format!(
                "{shared} event(s) share an identifier with the anchors ({first})"
            ));
        }
        value
    });
    let severity = Some(
        if acc.error + acc.fatal > 0 { 0.7 } else { 0.0 } + if acc.warn > 0 { 0.3 } else { 0.0 },
    );
    if acc.error + acc.fatal + acc.warn > 0 {
        reasons.push(format!(
            "{} warning(s), {} error(s), {} fatal",
            acc.warn, acc.error, acc.fatal
        ));
    }
    let score = combine(&[
        (W_CONTENT, content),
        (W_COMPONENT, component),
        (W_TEMPORAL, temporal),
        (W_ANOMALY, anomaly),
        (W_CORRELATION, correlated),
        (W_SEVERITY, severity),
    ]);
    let round = |x: f64| (x * 1000.0).round() / 1000.0;
    let mut features = BTreeMap::new();
    for (name, value) in [
        ("content", content),
        ("component", component),
        ("temporal", temporal),
        ("anomaly", anomaly),
        ("correlation", correlated),
        ("severity", severity),
    ] {
        if let Some(v) = value {
            features.insert(name, round(v));
        }
    }
    let mut best = acc.best;
    best.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut refs: Vec<usize> = best.iter().map(|b| b.1).collect();
    // Free slots: the group's one-off events (a template seen once), in file order.
    let mut once: Vec<usize> = acc
        .all_templates
        .iter()
        .filter(|(t, (n, _))| *n == 1 && !best.iter().any(|b| b.2 == **t))
        .map(|(_, (_, row))| *row)
        .collect();
    once.sort_unstable();
    refs.extend(once.iter().take(REFS_PER_GROUP.saturating_sub(refs.len())));
    if refs.is_empty() {
        refs.push(acc.first_row);
    }
    RankedGroup {
        key: name,
        score: round(score),
        features,
        matched_events: acc.matched,
        total_events: acc.total,
        warn: acc.warn,
        error: acc.error,
        fatal: acc.fatal,
        profiles: matching_profiles,
        components,
        refs,
        reasons,
        exploratory: false,
    }
}

/// Top-k with an exploratory reserve: candidates unknown to the profiles, with a clue.
fn select(
    ranked: Vec<RankedGroup>,
    spec: &RankSpec,
    profile_set: &ProfileSet,
    selected_profiles: &[&Profile],
) -> Vec<RankedGroup> {
    let reserve = if spec.include_unknown && spec.top_k >= 2 {
        ((spec.top_k as f64 * EXPLORATORY_SHARE).round() as usize).max(1)
    } else {
        0
    };
    let main = spec.top_k - reserve;
    let mut out: Vec<RankedGroup> = Vec::with_capacity(spec.top_k);
    let mut rest = Vec::new();
    for (i, g) in ranked.into_iter().enumerate() {
        if i < main {
            out.push(g);
        } else {
            rest.push(g);
        }
    }
    // Unknown: no selected profile matches (or, without profiles, no profile at all).
    let unknown = |g: &RankedGroup| {
        if selected_profiles.is_empty() {
            g.key != "(none)" && profile_set.iter().all(|p| !p.matches_component(&g.key))
        } else {
            g.profiles.is_empty()
        }
    };
    let clue = |g: &RankedGroup| g.matched_events > 0 || g.error + g.fatal + g.warn > 0;
    let mut candidates: Vec<usize> = (0..rest.len())
        .filter(|&i| unknown(&rest[i]) && clue(&rest[i]))
        .collect();
    candidates.sort_by(|&a, &b| {
        let (ga, gb) = (&rest[a], &rest[b]);
        (gb.matched_events > 0)
            .cmp(&(ga.matched_events > 0))
            .then(ga.total_events.cmp(&gb.total_events))
            .then(gb.score.total_cmp(&ga.score))
            .then(ga.key.cmp(&gb.key))
    });
    let mut taken = vec![false; rest.len()];
    for &i in candidates.iter().take(reserve) {
        let g = &mut rest[i];
        g.exploratory = true;
        let mut clue = Vec::new();
        if g.matched_events > 0 {
            clue.push(format!("{} matching event(s)", g.matched_events));
        }
        if g.error + g.fatal > 0 {
            clue.push(format!("{} error(s)", g.error + g.fatal));
        } else if g.warn > 0 {
            clue.push(format!("{} warning(s)", g.warn));
        }
        g.reasons.insert(
            0,
            format!(
                "exploratory: unknown to the profiles, {} event(s) in total, {}",
                g.total_events,
                clue.join(", ")
            ),
        );
        taken[i] = true;
    }
    let mut exploratory: Vec<RankedGroup> = Vec::new();
    let mut leftovers: Vec<RankedGroup> = Vec::new();
    for (i, g) in rest.into_iter().enumerate() {
        if taken[i] {
            exploratory.push(g);
        } else {
            leftovers.push(g);
        }
    }
    // Not enough exploratory candidates: the next best groups fill the reserve.
    let missing = reserve - exploratory.len();
    out.extend(leftovers.into_iter().take(missing));
    out.extend(exploratory);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_runs_count_like_one_check_per_event() {
        let mut events: Vec<i128> = (0..MAX_BUCKETS_PER_GROUP as i128).collect();
        events.extend([-1, -1, 7, 7, 7, -2, 7, -1]);
        let mut naive: HashMap<i128, u32> = HashMap::new();
        let mut acc = Acc::default();
        for &bucket in &events {
            if naive.len() < MAX_BUCKETS_PER_GROUP || naive.contains_key(&bucket) {
                *naive.entry(bucket).or_default() += 1;
            }
            acc.count_bucket(bucket);
        }
        acc.flush_run();
        assert_eq!(acc.buckets, naive);
        assert_eq!(acc.buckets[&7], 5);
        assert!(!acc.buckets.contains_key(&-1));
    }

    #[test]
    fn the_prefilter_rejects_only_messages_without_a_term() {
        let terms: Vec<Term> = ["timeout", "AIT", "502", "no key"]
            .iter()
            .map(|t| Term {
                label: (*t).to_owned(),
                weight: 1.0,
            })
            .collect();
        let (any, set) = term_set(&terms).unwrap().unwrap();
        for message in [
            "request TIMEOUT after 5 s",
            "wait for it",
            "AIT done",
            "status 5023",
            "status 502",
            "No Key for session",
            "nothing here",
        ] {
            assert_eq!(
                any.is_match(message.as_bytes()),
                set.matches(message.as_bytes()).matched_any(),
                "{message}"
            );
        }
    }
}

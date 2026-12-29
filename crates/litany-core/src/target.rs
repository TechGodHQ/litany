//! Pure supplied-UTC evaluation for flexible period targets.
//!
//! This module implements slice B of `docs/flexible-targets.md`: the data-only
//! UTC boundary value types shared with the future server resolver, plus a pure
//! evaluator. Everything that can vary with a clock, the operating system
//! timezone database, a network service or the local filesystem is supplied by
//! the caller: the immutable policy, the resolved half-open UTC window, the
//! occurrence facts and the explicit evidence scope.
//!
//! The evaluator performs no I/O, reads no clock, performs no timezone
//! discovery and does no local rendering. It validates interval order,
//! half-open clipping, identity/version consistency and exact bucket coverage,
//! then derives the known qualifying lower bound (`K`), the possible upper
//! bound (`U`), remaining bounds and a verdict using the literal precedence
//! from the contract.
//!
//! Typed numeric inputs reject non-integers by construction; the
//! [`validate_count_value`] and [`validate_duration_value`] helpers provide the
//! same typed range/type rejection for untrusted wire values at a resolver
//! boundary.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A UTC instant preserving nanoseconds exactly (chrono representation).
pub type Timestamp = DateTime<Utc>;

macro_rules! id_type {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub struct $name(String);

        impl $name {
            /// Construct an opaque identity from any string-like value.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// Borrow the identity as a string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Consume the identity and return the owned string.
            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id_type!(PolicyVersionId, "Immutable target-policy version identity.");
id_type!(
    CalendarContextId,
    "Calendar/rules context identity bound to a policy version."
);
id_type!(
    RulesManifestId,
    "Immutable bundled calendar-rules manifest identity."
);
id_type!(BucketId, "Context-bound opaque local-day bucket identity.");
id_type!(SnapshotId, "Occurrence/evidence snapshot identity.");
id_type!(FactId, "Stable occurrence fact identity.");

/// Half-open UTC interval `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtcInterval {
    /// Inclusive start instant.
    pub start: Timestamp,
    /// Exclusive end instant.
    pub end: Timestamp,
}

impl UtcInterval {
    /// Construct a half-open interval.
    pub fn new(start: Timestamp, end: Timestamp) -> Self {
        Self { start, end }
    }

    /// True when the interval contains no instant.
    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }

    /// Half-open membership: exact start is included; exact end is excluded.
    pub fn contains(&self, instant: Timestamp) -> bool {
        self.start <= instant && instant < self.end
    }

    /// Clip this interval to `[low, high)`, returning `None` when empty.
    pub fn clipped(&self, low: Timestamp, high: Timestamp) -> Option<Self> {
        let start = self.start.max(low);
        let end = self.end.min(high);
        (start < end).then_some(Self { start, end })
    }
}

/// How qualifying occurrences are counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountMode {
    /// Count qualifying occurrence IDs.
    Completion,
    /// Count distinct resolved local-day buckets.
    DistinctDay,
}

/// Whether the selected period is anchored or a rolling lookback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    /// Nonoverlapping anchored periods.
    Anchored,
    /// Rolling lookback closed at the caller's cutoff.
    Rolling,
}

/// Period shape. `Days` carries the arbitrary positive day span; `Week`,
/// `Month` and `Year` are calendar periods resolved by the future server
/// resolver. The evaluator consumes the resolver's supplied UTC bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeriodKind {
    /// An arbitrary positive number of local calendar dates.
    Days {
        /// Positive day span.
        span: u32,
    },
    /// A calendar week.
    Week,
    /// A calendar month.
    Month,
    /// A calendar year.
    Year,
}

/// Immutable target period definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetPeriod {
    /// Anchored or rolling.
    pub mode: WindowMode,
    /// Day/week/month/year shape.
    pub kind: PeriodKind,
}

/// Why the nominal period was clipped by its policy version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Partiality {
    /// Adoption/startup clipping: the policy version starts inside the period.
    StartupPartial,
    /// Version clipping at an immutable policy version boundary.
    VersionBoundary,
}

/// Final target verdict, using the contract's literal names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetVerdict {
    /// Known qualifying count reached the target.
    Satisfied,
    /// Evidence cannot yet prove either way.
    Unknown,
    /// Exact, below target, inside an open anchored period.
    NotYetSatisfied,
    /// Exact, below target, in a complete closed anchored period or rolling window.
    Unsatisfied,
}

/// Immutable policy version supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetPolicy {
    /// Immutable policy-version identity.
    pub policy_version_id: PolicyVersionId,
    /// Calendar/rules context identity bound to this version.
    pub calendar_context_id: CalendarContextId,
    /// IANA zone identity retained by the version (resolver-owned mapping).
    pub zone_id: String,
    /// Immutable bundled rules-manifest identity.
    pub rules_manifest_id: RulesManifestId,
    /// Completion-ID or distinct-day counting.
    pub count_mode: CountMode,
    /// Target count `N`, 1 through 4,294,967,295.
    pub target: u32,
    /// Period definition.
    pub period: TargetPeriod,
    /// Optional per-occurrence duration threshold in integer seconds.
    pub duration_threshold_seconds: Option<u32>,
    /// First instant at which this version is effective.
    pub effective_start: Timestamp,
    /// Exclusive instant at which this version stops being effective.
    pub effective_end: Option<Timestamp>,
}

/// Requested selector, echoed by the resolved window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WindowSelector {
    /// Anchored period that contains the cutoff.
    AnchoredContainingCutoff,
    /// Explicit anchored period index bound to exact identities.
    AnchoredPeriod {
        /// Policy-version identity bound by the request.
        policy_version_id: PolicyVersionId,
        /// Calendar-context identity bound by the request.
        calendar_context_id: CalendarContextId,
        /// Requested period index (may be negative when representable).
        period_index: i64,
    },
    /// Rolling lookback closed at the cutoff.
    RollingLookback,
}

/// One ordered UTC day bucket with a context-bound opaque identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtcBucket {
    /// Opaque context-bound bucket identity.
    pub bucket_id: BucketId,
    /// Inclusive bucket start.
    pub start: Timestamp,
    /// Exclusive bucket end.
    pub end: Timestamp,
}

/// Resolver-supplied immutable UTC window. The futures server resolver owns
/// calendar arithmetic; the evaluator only validates and consumes this value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedTargetWindow {
    /// Selected policy-version identity.
    pub policy_version_id: PolicyVersionId,
    /// Selected calendar-context identity.
    pub calendar_context_id: CalendarContextId,
    /// Selected rules-manifest identity.
    pub rules_manifest_id: RulesManifestId,
    /// Requested selector (with exact identities when explicit).
    pub selector: WindowSelector,
    /// Resolved anchored period index, when applicable.
    pub period_index: Option<i64>,
    /// Caller-supplied evaluation cutoff.
    pub cutoff: Timestamp,
    /// Nominal period start before version clipping.
    pub nominal_start: Timestamp,
    /// Nominal period end before cutoff/version clipping.
    pub nominal_end: Timestamp,
    /// Version-effective start.
    pub effective_start: Timestamp,
    /// Version-effective exclusive end.
    pub effective_end: Option<Timestamp>,
    /// Evaluated slice start (half-open).
    pub evaluated_start: Timestamp,
    /// Evaluated slice end (half-open).
    pub evaluated_end: Timestamp,
    /// Ordered, contiguous UTC day buckets exactly covering the evaluated slice.
    pub buckets: Vec<UtcBucket>,
    /// Nominal distinct-day capacity (full period, not the observed slice).
    pub capacity: u32,
    /// Reason the nominal period is clipped by its version, when it is.
    pub partiality: Option<Partiality>,
}

/// One stable occurrence fact. Due-date attribution is deliberately separate
/// from the target evaluator and is not part of this value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OccurrenceFact {
    /// Stable occurrence identity.
    pub id: FactId,
    /// Task identity retained for provenance/diagnostics.
    pub task_id: i64,
    /// True completion instant.
    pub completed_at: Timestamp,
    /// Optional per-occurrence duration evidence, in integer seconds.
    pub duration_seconds: Option<u32>,
}

/// Snapshot-bound storage evidence supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceScope {
    /// Snapshot identity binding facts, coverage, policy and calendar context.
    pub snapshot_id: SnapshotId,
    /// Actually covered UTC intervals. Clipped to the evaluated slice.
    pub covered: Vec<UtcInterval>,
    /// Exclusive completeness watermark: history is complete through this
    /// instant except for declared gaps or uncovered intervals.
    pub complete_through: Timestamp,
    /// Explicit uncovered gaps; a gap overrides a coverage claim.
    pub gaps: Vec<UtcInterval>,
}

/// Result of one pure target evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetEvaluation {
    /// Policy-version identity.
    pub policy_version_id: PolicyVersionId,
    /// Calendar-context identity.
    pub calendar_context_id: CalendarContextId,
    /// Rules-manifest identity.
    pub rules_manifest_id: RulesManifestId,
    /// Snapshot identity.
    pub snapshot_id: SnapshotId,
    /// Count mode.
    pub count_mode: CountMode,
    /// Target `N`.
    pub target: u32,
    /// Caller-supplied cutoff.
    pub cutoff: Timestamp,
    /// Nominal bounds.
    pub nominal_start: Timestamp,
    /// Nominal exclusive end.
    pub nominal_end: Timestamp,
    /// Version-effective start.
    pub effective_start: Timestamp,
    /// Version-effective exclusive end.
    pub effective_end: Option<Timestamp>,
    /// Evaluated slice start.
    pub evaluated_start: Timestamp,
    /// Evaluated slice end.
    pub evaluated_end: Timestamp,
    /// Resolved anchored period index, when applicable.
    pub period_index: Option<i64>,
    /// Nominal distinct-day capacity.
    pub capacity: u32,
    /// Known qualifying lower bound `K`.
    pub known_count: u64,
    /// Possible upper bound `U`; `None` means unbounded.
    pub upper_count: Option<u64>,
    /// True exactly when `U` is finite and equals `K`.
    pub count_exact: bool,
    /// Remaining lower bound `max(0, N-U)`, zero for unbounded/partial cases.
    pub remaining_lower_bound: u64,
    /// Remaining upper bound `max(0, N-K)`.
    pub remaining_upper_bound: u64,
    /// True exactly when both remaining bounds agree.
    pub remaining_exact: bool,
    /// Final verdict.
    pub verdict: TargetVerdict,
    /// Raw count of unresolved-duration unique IDs (diagnostic, never summed
    /// into distinct-day `U`).
    pub unknown_duration_count: u64,
    /// Uncovered past intervals preserved as an independent reason.
    pub gaps: Vec<UtcInterval>,
    /// Independent startup/version partiality reason.
    pub partiality: Option<Partiality>,
}

/// Checked unsigned accumulator used for observed counts. Evaluation starts at
/// zero; the type is exposed so future shared consumers can reuse the same
/// overflow-failing seam without saturating or wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CountAccumulator(u64);

impl CountAccumulator {
    /// Start an accumulator at an explicit checked value.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Current accumulated value.
    pub const fn value(self) -> u64 {
        self.0
    }

    /// Add one checked step.
    pub fn increment(&mut self) -> Result<u64, TargetError> {
        self.checked_add(1)
    }

    /// Add `amount`, failing with `count_overflow` beyond `u64::MAX`.
    pub fn checked_add(&mut self, amount: u64) -> Result<u64, TargetError> {
        self.0 = self.0.checked_add(amount).ok_or_else(|| {
            TargetError::CountOverflow("observed count overflowed the u64 range".to_owned())
        })?;
        Ok(self.0)
    }
}

/// Typed target failures. Variant display text begins with the literal
/// contract name so fixtures and future callers can match it directly.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TargetError {
    /// Numeric value outside its contract range.
    #[error("invalid_range: {0}")]
    InvalidRange(String),
    /// Non-integer, boolean, non-finite or leap-second input.
    #[error("invalid_type: {0}")]
    InvalidType(String),
    /// A local/UTC endpoint is unrepresentable in the supported range.
    #[error("unrepresentable_window: {0}")]
    UnrepresentableWindow(String),
    /// Anchored selector used with a rolling policy or vice versa.
    #[error("selection_mode_mismatch: {0}")]
    SelectionModeMismatch(String),
    /// Explicit selector identities do not match the selected version/context.
    #[error("selection_identity_mismatch: {0}")]
    SelectionIdentityMismatch(String),
    /// Cutoff precedes the policy version's effective start.
    #[error("not_effective_at_cutoff: {0}")]
    NotEffectiveAtCutoff(String),
    /// Retained calendar rules payload is missing (resolver-owned).
    #[error("rules_unavailable: {0}")]
    RulesUnavailable(String),
    /// A required derived local boundary does not exist (resolver-owned).
    #[error("nonexistent_local_boundary: {0}")]
    NonexistentLocalBoundary(String),
    /// Distinct-day target exceeds the nominal period capacity.
    #[error("unattainable_target: {0}")]
    UnattainableTarget(String),
    /// Checked count accumulation overflowed.
    #[error("count_overflow: {0}")]
    CountOverflow(String),
    /// Contradictory copies of one occurrence identity.
    #[error("contradictory_fact: {0}")]
    ContradictoryFact(String),
    /// Malformed, reversed or identity-inconsistent window.
    #[error("invalid_window: {0}")]
    InvalidWindow(String),
    /// Malformed evidence scope.
    #[error("invalid_evidence_scope: {0}")]
    InvalidEvidenceScope(String),
}

impl TargetError {
    /// Literal contract name for this failure.
    pub fn literal_name(&self) -> &'static str {
        match self {
            Self::InvalidRange(_) => "invalid_range",
            Self::InvalidType(_) => "invalid_type",
            Self::UnrepresentableWindow(_) => "unrepresentable_window",
            Self::SelectionModeMismatch(_) => "selection_mode_mismatch",
            Self::SelectionIdentityMismatch(_) => "selection_identity_mismatch",
            Self::NotEffectiveAtCutoff(_) => "not_effective_at_cutoff",
            Self::RulesUnavailable(_) => "rules_unavailable",
            Self::NonexistentLocalBoundary(_) => "nonexistent_local_boundary",
            Self::UnattainableTarget(_) => "unattainable_target",
            Self::CountOverflow(_) => "count_overflow",
            Self::ContradictoryFact(_) => "contradictory_fact",
            Self::InvalidWindow(_) => "invalid_window",
            Self::InvalidEvidenceScope(_) => "invalid_evidence_scope",
        }
    }
}

/// Validate an untrusted JSON value as a target count or positive day span:
/// integers 1 through 4,294,967,295 only. Booleans, fractions, negative
/// numbers and values above the u32 range are rejected with typed failures.
pub fn validate_count_value(value: &serde_json::Value) -> Result<u32, TargetError> {
    validate_json_u32(value, 1, "count")
}

/// Validate an untrusted JSON value as an integer duration/threshold in
/// seconds: integers 0 through 4,294,967,295 inclusive.
pub fn validate_duration_value(value: &serde_json::Value) -> Result<u32, TargetError> {
    validate_json_u32(value, 0, "duration")
}

fn validate_json_u32(
    value: &serde_json::Value,
    minimum: u32,
    label: &str,
) -> Result<u32, TargetError> {
    if value.is_boolean() {
        return Err(TargetError::InvalidType(format!(
            "{label} must be an integer, not a boolean"
        )));
    }
    if value.is_f64() {
        return Err(TargetError::InvalidType(format!(
            "{label} must be an integer without a fractional part"
        )));
    }
    if let Some(number) = value.as_u64() {
        if number < u64::from(minimum) || number > u64::from(u32::MAX) {
            return Err(TargetError::InvalidRange(format!(
                "{label} must be within {minimum}..={}",
                u32::MAX
            )));
        }
        return Ok(number as u32);
    }
    if let Some(number) = value.as_i64() {
        return Err(TargetError::InvalidRange(format!(
            "{label} must be within {minimum}..={}, got {number}",
            u32::MAX
        )));
    }
    Err(TargetError::InvalidType(format!(
        "{label} must be an integer"
    )))
}

fn validate_timestamp(timestamp: Timestamp, label: &str) -> Result<(), TargetError> {
    if !(1..=9999).contains(&chrono::Datelike::year(&timestamp)) {
        return Err(TargetError::UnrepresentableWindow(format!(
            "{label} is outside the supported years 0001-9999"
        )));
    }
    let time = timestamp.naive_utc().time();
    let last_regular = NaiveTime::from_hms_nano_opt(time.hour(), time.minute(), 59, 999_999_999)
        .expect("valid last regular second");
    if time > last_regular {
        return Err(TargetError::InvalidType(format!(
            "{label} uses a leap-second encoding"
        )));
    }
    Ok(())
}

fn validate_policy(policy: &TargetPolicy) -> Result<(), TargetError> {
    if policy.target == 0 {
        return Err(TargetError::InvalidRange(
            "target must be within 1..=4294967295".to_owned(),
        ));
    }
    if let PeriodKind::Days { span } = policy.period.kind {
        if span == 0 {
            return Err(TargetError::InvalidRange(
                "day span must be within 1..=4294967295".to_owned(),
            ));
        }
    }
    validate_timestamp(policy.effective_start, "policy effective_start")?;
    if let Some(end) = policy.effective_end {
        validate_timestamp(end, "policy effective_end")?;
        if end <= policy.effective_start {
            return Err(TargetError::InvalidWindow(
                "policy effective interval must be positive".to_owned(),
            ));
        }
    }
    Ok(())
}

fn validate_selector(
    policy: &TargetPolicy,
    window: &ResolvedTargetWindow,
) -> Result<(), TargetError> {
    let mode_matches = matches!(
        (&window.selector, policy.period.mode),
        (WindowSelector::RollingLookback, WindowMode::Rolling)
            | (
                WindowSelector::AnchoredContainingCutoff | WindowSelector::AnchoredPeriod { .. },
                WindowMode::Anchored
            )
    );
    if !mode_matches {
        return Err(TargetError::SelectionModeMismatch(format!(
            "selector {:?} cannot address a {:?} policy version",
            window.selector, policy.period.mode
        )));
    }

    match &window.selector {
        WindowSelector::AnchoredPeriod {
            policy_version_id,
            calendar_context_id,
            period_index,
        } => {
            if policy_version_id != &window.policy_version_id
                || calendar_context_id != &window.calendar_context_id
            {
                return Err(TargetError::SelectionIdentityMismatch(
                    "explicit anchored period identities do not match the resolved version/context"
                        .to_owned(),
                ));
            }
            if window.period_index != Some(*period_index) {
                return Err(TargetError::InvalidWindow(
                    "explicit anchored selector and resolved period index disagree".to_owned(),
                ));
            }
        }
        WindowSelector::AnchoredContainingCutoff => {}
        WindowSelector::RollingLookback => {
            if window.period_index.is_some() {
                return Err(TargetError::InvalidWindow(
                    "rolling window must not carry a period index".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_buckets(window: &ResolvedTargetWindow) -> Result<(), TargetError> {
    if window.capacity == 0 {
        return Err(TargetError::InvalidWindow(
            "nominal capacity must be positive".to_owned(),
        ));
    }
    let empty = window.evaluated_start == window.evaluated_end;
    if empty {
        if !window.buckets.is_empty() {
            return Err(TargetError::InvalidWindow(
                "empty evaluated slice must not carry buckets".to_owned(),
            ));
        }
        return Ok(());
    }
    if window.buckets.is_empty() {
        return Err(TargetError::InvalidWindow(
            "nonempty evaluated slice must be exactly covered by buckets".to_owned(),
        ));
    }
    if window.buckets.len() > window.capacity as usize {
        return Err(TargetError::InvalidWindow(
            "bucket count exceeds nominal capacity".to_owned(),
        ));
    }

    let mut cursor = window.evaluated_start;
    let mut seen = BTreeSet::new();
    for bucket in &window.buckets {
        validate_timestamp(bucket.start, "bucket start")?;
        validate_timestamp(bucket.end, "bucket end")?;
        if bucket.start != cursor || bucket.end <= bucket.start {
            return Err(TargetError::InvalidWindow(
                "buckets must be ordered, contiguous and half-open".to_owned(),
            ));
        }
        if bucket.bucket_id.as_str().is_empty() {
            return Err(TargetError::InvalidWindow(
                "bucket identity must not be empty".to_owned(),
            ));
        }
        if !seen.insert(bucket.bucket_id.as_str()) {
            return Err(TargetError::InvalidWindow(
                "bucket identities must be unique".to_owned(),
            ));
        }
        cursor = bucket.end;
    }
    if cursor != window.evaluated_end {
        return Err(TargetError::InvalidWindow(
            "buckets must end exactly at the evaluated slice end".to_owned(),
        ));
    }
    Ok(())
}

fn unique_facts(facts: &[OccurrenceFact]) -> Result<BTreeMap<&str, &OccurrenceFact>, TargetError> {
    let mut unique = BTreeMap::new();
    for fact in facts {
        if fact.id.as_str().is_empty() {
            return Err(TargetError::InvalidType(
                "occurrence fact identity must not be empty".to_owned(),
            ));
        }
        validate_timestamp(fact.completed_at, "fact completed_at")?;
        match unique.get(fact.id.as_str()) {
            None => {
                unique.insert(fact.id.as_str(), fact);
            }
            Some(existing) if *existing == fact => {
                // Identical repeat of one stable ID deduplicates.
            }
            Some(_) => {
                return Err(TargetError::ContradictoryFact(format!(
                    "occurrence fact {} has contradictory copies",
                    fact.id
                )));
            }
        }
    }
    Ok(unique)
}

fn merge_intervals(mut intervals: Vec<UtcInterval>) -> Vec<UtcInterval> {
    intervals.sort_by_key(|interval| (interval.start, interval.end));
    let mut merged: Vec<UtcInterval> = Vec::new();
    for interval in intervals {
        if interval.is_empty() {
            continue;
        }
        match merged.last_mut() {
            Some(last) if interval.start <= last.end => {
                if interval.end > last.end {
                    last.end = interval.end;
                }
            }
            _ => merged.push(interval),
        }
    }
    merged
}

fn subtract_interval(intervals: Vec<UtcInterval>, hole: UtcInterval) -> Vec<UtcInterval> {
    let mut result = Vec::new();
    for interval in intervals {
        if hole.end <= interval.start || hole.start >= interval.end {
            result.push(interval);
            continue;
        }
        if hole.start > interval.start {
            result.push(UtcInterval::new(interval.start, hole.start));
        }
        if hole.end < interval.end {
            result.push(UtcInterval::new(hole.end, interval.end));
        }
    }
    result
}

fn compute_gaps(
    evaluated: UtcInterval,
    scope: &EvidenceScope,
) -> Result<Vec<UtcInterval>, TargetError> {
    validate_timestamp(scope.complete_through, "evidence complete_through")?;

    let mut coverage = Vec::new();
    let certified_end = scope.complete_through.min(evaluated.end);
    if certified_end > evaluated.start {
        coverage.push(UtcInterval::new(evaluated.start, certified_end));
    }
    for interval in &scope.covered {
        validate_timestamp(interval.start, "covered interval start")?;
        validate_timestamp(interval.end, "covered interval end")?;
        if interval.end < interval.start {
            return Err(TargetError::InvalidEvidenceScope(
                "covered interval has reversed bounds".to_owned(),
            ));
        }
        if let Some(clipped) = interval.clipped(evaluated.start, evaluated.end) {
            coverage.push(clipped);
        }
    }
    let coverage = merge_intervals(coverage);

    let mut missing = vec![evaluated];
    for interval in coverage {
        missing = subtract_interval(missing, interval);
    }

    for gap in &scope.gaps {
        validate_timestamp(gap.start, "gap interval start")?;
        validate_timestamp(gap.end, "gap interval end")?;
        if gap.end < gap.start {
            return Err(TargetError::InvalidEvidenceScope(
                "gap interval has reversed bounds".to_owned(),
            ));
        }
        if let Some(clipped) = gap.clipped(evaluated.start, evaluated.end) {
            missing.push(clipped);
        }
    }
    Ok(merge_intervals(missing))
}

fn bucket_index(buckets: &[UtcBucket], instant: Timestamp) -> Option<usize> {
    let index = buckets.partition_point(|bucket| bucket.end <= instant);
    buckets
        .get(index)
        .filter(|bucket| bucket.start <= instant && instant < bucket.end)
        .map(|_| index)
}

fn bucket_overlaps_gap(bucket: &UtcBucket, gaps: &[UtcInterval]) -> bool {
    gaps.iter()
        .any(|gap| gap.start < bucket.end && gap.end > bucket.start)
}

/// Evaluate one target from immutable supplied inputs.
///
/// The function is pure and deterministic: repeated calls with identical
/// inputs return identical results and never mutate the inputs. `K` counts
/// known qualifying completions (or qualified buckets); `U` is the possible
/// upper bound. Gaps and nominal partiality are preserved as independent
/// reasons, and below-target partiality forces the remaining lower bound to
/// zero instead of prorating the target.
pub fn evaluate(
    policy: &TargetPolicy,
    window: &ResolvedTargetWindow,
    facts: &[OccurrenceFact],
    evidence: &EvidenceScope,
) -> Result<TargetEvaluation, TargetError> {
    validate_policy(policy)?;
    validate_timestamp(window.nominal_start, "nominal_start")?;
    validate_timestamp(window.nominal_end, "nominal_end")?;
    validate_timestamp(window.effective_start, "effective_start")?;
    validate_timestamp(window.cutoff, "cutoff")?;
    if let Some(end) = window.effective_end {
        validate_timestamp(end, "effective_end")?;
    }
    validate_timestamp(window.evaluated_start, "evaluated_start")?;
    validate_timestamp(window.evaluated_end, "evaluated_end")?;

    if window.policy_version_id != policy.policy_version_id
        || window.calendar_context_id != policy.calendar_context_id
        || window.rules_manifest_id != policy.rules_manifest_id
    {
        return Err(TargetError::InvalidWindow(
            "window policy/calendar/rules identities do not match the policy version".to_owned(),
        ));
    }
    validate_selector(policy, window)?;

    if window.nominal_start >= window.nominal_end {
        return Err(TargetError::InvalidWindow(
            "nominal bounds must be ordered and positive".to_owned(),
        ));
    }
    if window.effective_start != policy.effective_start
        || window.effective_end != policy.effective_end
    {
        return Err(TargetError::InvalidWindow(
            "window effective bounds do not match the policy version".to_owned(),
        ));
    }
    if window.cutoff < policy.effective_start {
        return Err(TargetError::NotEffectiveAtCutoff(
            "cutoff precedes the policy version's effective start".to_owned(),
        ));
    }
    if policy.period.mode == WindowMode::Rolling && window.nominal_end != window.cutoff {
        return Err(TargetError::InvalidWindow(
            "rolling nominal window must end at the supplied cutoff".to_owned(),
        ));
    }

    let expected_start = window.nominal_start.max(policy.effective_start);
    let mut expected_end = window.nominal_end.min(window.cutoff);
    if let Some(end) = policy.effective_end {
        expected_end = expected_end.min(end);
    }
    if expected_start > expected_end {
        return Err(TargetError::InvalidWindow(
            "window has no valid evaluated slice".to_owned(),
        ));
    }
    if window.evaluated_start != expected_start || window.evaluated_end != expected_end {
        return Err(TargetError::InvalidWindow(
            "evaluated bounds do not match the contractual clipping formula".to_owned(),
        ));
    }

    let clipped_start = policy.effective_start > window.nominal_start;
    let clipped_end = policy
        .effective_end
        .is_some_and(|end| end < window.nominal_end.min(window.cutoff));
    let has_partiality = clipped_start || clipped_end;
    if has_partiality != window.partiality.is_some() {
        return Err(TargetError::InvalidWindow(
            "partiality reason disagrees with the effective/nominal clipping".to_owned(),
        ));
    }

    validate_buckets(window)?;
    if policy.count_mode == CountMode::DistinctDay && policy.target > window.capacity {
        return Err(TargetError::UnattainableTarget(format!(
            "target {} exceeds nominal distinct-day capacity {}",
            policy.target, window.capacity
        )));
    }

    let unique = unique_facts(facts)?;
    let evaluated = UtcInterval::new(window.evaluated_start, window.evaluated_end);
    let gaps = compute_gaps(evaluated, evidence)?;

    let threshold = policy.duration_threshold_seconds;
    let mut known = CountAccumulator::new(0);
    let mut unknown_duration_count: u64 = 0;

    // Partition unique facts into the evaluated slice and, for distinct-day
    // mode, onto the resolved buckets.
    let mut in_window: Vec<(&str, &OccurrenceFact)> = Vec::new();
    for (id, fact) in unique {
        if evaluated.contains(fact.completed_at) {
            in_window.push((id, fact));
        }
    }

    let mut bucket_qualified = vec![false; window.buckets.len()];
    let mut bucket_unknown = vec![false; window.buckets.len()];

    let (known_count, upper_count): (u64, Option<u64>) =
        if policy.count_mode == CountMode::Completion {
            for (_, fact) in &in_window {
                let qualifies = match threshold {
                    None => true,
                    Some(minimum) => match fact.duration_seconds {
                        Some(duration) => duration >= minimum,
                        None => {
                            unknown_duration_count += 1;
                            false
                        }
                    },
                };
                if qualifies {
                    known.checked_add(1)?;
                }
            }
            let known_count = known.value();
            let upper_count = if gaps.is_empty() {
                let mut upper = CountAccumulator::new(known_count);
                upper.checked_add(unknown_duration_count)?;
                Some(upper.value())
            } else {
                None
            };
            (known_count, upper_count)
        } else {
            for (_, fact) in &in_window {
                let bucket = bucket_index(&window.buckets, fact.completed_at).ok_or_else(|| {
                    TargetError::InvalidWindow(
                        "in-window fact is not covered by any resolved bucket".to_owned(),
                    )
                })?;
                match threshold {
                    None => bucket_qualified[bucket] = true,
                    Some(minimum) => match fact.duration_seconds {
                        Some(duration) if duration >= minimum => bucket_qualified[bucket] = true,
                        Some(_) => {}
                        None => {
                            unknown_duration_count += 1;
                            bucket_unknown[bucket] = true;
                        }
                    },
                }
            }

            let mut qualified = CountAccumulator::new(0);
            let mut possible = CountAccumulator::new(0);
            for (index, bucket) in window.buckets.iter().enumerate() {
                if bucket_qualified[index] {
                    qualified.increment()?;
                } else if bucket_unknown[index] || bucket_overlaps_gap(bucket, &gaps) {
                    possible.increment()?;
                }
            }
            let known_count = qualified.value();
            let mut upper = CountAccumulator::new(known_count);
            upper.checked_add(possible.value())?;
            (known_count, Some(upper.value()))
        };

    let count_exact = upper_count.is_some_and(|upper| upper == known_count);
    let target = u64::from(policy.target);
    let remaining_upper_bound = target.saturating_sub(known_count);
    let mut remaining_lower_bound = upper_count
        .map(|upper| target.saturating_sub(upper))
        .unwrap_or(0);
    if window.partiality.is_some() && known_count < target {
        remaining_lower_bound = 0;
    }
    let remaining_exact = remaining_lower_bound == remaining_upper_bound;

    let verdict = if known_count >= target {
        TargetVerdict::Satisfied
    } else if window.partiality.is_some() || upper_count.is_none_or(|upper| upper > known_count) {
        // Contract precedence items 2 and 3 both map to `unknown`; keeping
        // them distinct in the specification does not change this result.
        TargetVerdict::Unknown
    } else if policy.period.mode == WindowMode::Anchored && window.cutoff < window.nominal_end {
        TargetVerdict::NotYetSatisfied
    } else {
        TargetVerdict::Unsatisfied
    };

    Ok(TargetEvaluation {
        policy_version_id: window.policy_version_id.clone(),
        calendar_context_id: window.calendar_context_id.clone(),
        rules_manifest_id: window.rules_manifest_id.clone(),
        snapshot_id: evidence.snapshot_id.clone(),
        count_mode: policy.count_mode,
        target: policy.target,
        cutoff: window.cutoff,
        nominal_start: window.nominal_start,
        nominal_end: window.nominal_end,
        effective_start: window.effective_start,
        effective_end: window.effective_end,
        evaluated_start: window.evaluated_start,
        evaluated_end: window.evaluated_end,
        period_index: window.period_index,
        capacity: window.capacity,
        known_count,
        upper_count,
        count_exact,
        remaining_lower_bound,
        remaining_upper_bound,
        remaining_exact,
        verdict,
        unknown_duration_count,
        gaps,
        partiality: window.partiality,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    const BASE: &str = "2026-10-01T00:00:00Z";

    fn ts(value: &str) -> Timestamp {
        value
            .parse::<Timestamp>()
            .expect("valid RFC3339 UTC timestamp")
    }

    fn midnight(date: NaiveDate) -> Timestamp {
        date.and_hms_opt(0, 0, 0).expect("valid midnight").and_utc()
    }

    #[allow(clippy::too_many_arguments)]
    fn policy(
        version: &str,
        mode: WindowMode,
        count_mode: CountMode,
        target: u32,
        kind: PeriodKind,
        threshold: Option<u32>,
        effective_start: &str,
        effective_end: Option<&str>,
    ) -> TargetPolicy {
        TargetPolicy {
            policy_version_id: version.into(),
            calendar_context_id: "cal-utc-1".into(),
            zone_id: "UTC".to_owned(),
            rules_manifest_id: "utc-rules-1".into(),
            count_mode,
            target,
            period: TargetPeriod { mode, kind },
            duration_threshold_seconds: threshold,
            effective_start: ts(effective_start),
            effective_end: effective_end.map(ts),
        }
    }

    fn anchored_days(
        version: &str,
        count_mode: CountMode,
        target: u32,
        span: u32,
        threshold: Option<u32>,
    ) -> TargetPolicy {
        policy(
            version,
            WindowMode::Anchored,
            count_mode,
            target,
            PeriodKind::Days { span },
            threshold,
            BASE,
            None,
        )
    }

    fn utc_buckets(start: Timestamp, end: Timestamp) -> Vec<UtcBucket> {
        let mut buckets = Vec::new();
        let mut cursor = start;
        while cursor < end {
            let next_midnight = midnight(
                cursor
                    .date_naive()
                    .succ_opt()
                    .expect("representable bucket date"),
            );
            let bucket_end = next_midnight.min(end);
            buckets.push(UtcBucket {
                bucket_id: cursor.date_naive().to_string().into(),
                start: cursor,
                end: bucket_end,
            });
            cursor = bucket_end;
        }
        buckets
    }

    fn nominal_capacity(start: Timestamp, end: Timestamp) -> u32 {
        let mut days = (end.date_naive() - start.date_naive()).num_days();
        if end.time() != chrono::NaiveTime::from_hms_opt(0, 0, 0).expect("midnight") {
            days += 1;
        }
        u32::try_from(days).expect("capacity fits u32")
    }

    #[allow(clippy::too_many_arguments)]
    fn window(
        policy: &TargetPolicy,
        selector: WindowSelector,
        period_index: Option<i64>,
        cutoff: &str,
        nominal_start: &str,
        nominal_end: &str,
        partiality: Option<Partiality>,
    ) -> ResolvedTargetWindow {
        let cutoff = ts(cutoff);
        let nominal_start = ts(nominal_start);
        let nominal_end = ts(nominal_end);
        let evaluated_start = nominal_start.max(policy.effective_start);
        let mut evaluated_end = nominal_end.min(cutoff);
        if let Some(end) = policy.effective_end {
            evaluated_end = evaluated_end.min(end);
        }
        let buckets = if evaluated_start < evaluated_end {
            utc_buckets(evaluated_start, evaluated_end)
        } else {
            Vec::new()
        };
        ResolvedTargetWindow {
            policy_version_id: policy.policy_version_id.clone(),
            calendar_context_id: policy.calendar_context_id.clone(),
            rules_manifest_id: policy.rules_manifest_id.clone(),
            selector,
            period_index,
            cutoff,
            nominal_start,
            nominal_end,
            effective_start: policy.effective_start,
            effective_end: policy.effective_end,
            evaluated_start,
            evaluated_end,
            buckets,
            capacity: nominal_capacity(nominal_start, nominal_end),
            partiality,
        }
    }

    fn containing() -> WindowSelector {
        WindowSelector::AnchoredContainingCutoff
    }

    fn explicit(policy: &TargetPolicy, index: i64) -> WindowSelector {
        WindowSelector::AnchoredPeriod {
            policy_version_id: policy.policy_version_id.clone(),
            calendar_context_id: policy.calendar_context_id.clone(),
            period_index: index,
        }
    }

    fn rolling() -> WindowSelector {
        WindowSelector::RollingLookback
    }

    fn complete(snapshot: &str, cutoff: &str) -> EvidenceScope {
        EvidenceScope {
            snapshot_id: snapshot.into(),
            covered: Vec::new(),
            complete_through: ts(cutoff),
            gaps: Vec::new(),
        }
    }

    fn complete_with_gap(
        snapshot: &str,
        cutoff: &str,
        gap_start: &str,
        gap_end: &str,
    ) -> EvidenceScope {
        let mut scope = complete(snapshot, cutoff);
        scope
            .gaps
            .push(UtcInterval::new(ts(gap_start), ts(gap_end)));
        scope
    }

    fn fact(id: &str, at: &str, duration: Option<u32>) -> OccurrenceFact {
        OccurrenceFact {
            id: id.into(),
            task_id: 1,
            completed_at: ts(at),
            duration_seconds: duration,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_eval(
        result: &TargetEvaluation,
        known: u64,
        upper: Option<u64>,
        count_exact: bool,
        remaining_lower: u64,
        remaining_upper: u64,
        remaining_exact: bool,
        verdict: TargetVerdict,
    ) {
        assert_eq!(result.known_count, known, "K");
        assert_eq!(result.upper_count, upper, "U");
        assert_eq!(result.count_exact, count_exact, "count_exact");
        assert_eq!(
            result.remaining_lower_bound, remaining_lower,
            "remaining lower"
        );
        assert_eq!(
            result.remaining_upper_bound, remaining_upper,
            "remaining upper"
        );
        assert_eq!(result.remaining_exact, remaining_exact, "remaining exact");
        assert_eq!(result.verdict, verdict, "verdict");
    }

    // A — anchored three-day boundary.
    #[test]
    fn fixture_a_anchored_three_day_boundary() {
        let completion = anchored_days("a-v1", CountMode::Completion, 2, 3, None);
        let distinct = anchored_days("a-v1", CountMode::DistinctDay, 2, 3, None);
        let facts = [
            fact("a", "2026-11-01T10:00:00Z", None),
            fact("b", "2026-11-01T11:00:00Z", None),
            fact("c", "2026-11-03T12:00:00Z", None),
            fact("d", "2026-11-04T00:00:00Z", None),
        ];
        let scope = complete("a-snap", "2026-11-03T12:00:00Z");

        let w = window(
            &completion,
            containing(),
            Some(0),
            "2026-11-03T12:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let result = evaluate(&completion, &w, &facts, &scope).expect("A completions evaluates");
        assert_eval(
            &result,
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );

        let w_day = window(
            &distinct,
            containing(),
            Some(0),
            "2026-11-03T12:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let day_result = evaluate(&distinct, &w_day, &facts, &scope).expect("A days evaluates");
        assert_eval(
            &day_result,
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );

        let mut repeated = facts.to_vec();
        repeated.push(fact("a", "2026-11-01T10:00:00Z", None));
        let repeated_result =
            evaluate(&distinct, &w_day, &repeated, &scope).expect("identical repeat evaluates");
        assert_eq!(day_result, repeated_result);

        let mut contradictory = facts.to_vec();
        contradictory.push(fact("a", "2026-11-01T10:00:01Z", None));
        let error = evaluate(&distinct, &w_day, &contradictory, &scope)
            .expect_err("contradictory copy is an input error");
        assert_eq!(error.literal_name(), "contradictory_fact");
    }

    // B — rolling three-day boundary.
    #[test]
    fn fixture_b_rolling_three_day_boundary() {
        let completion = policy(
            "b-v1",
            WindowMode::Rolling,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            BASE,
            None,
        );
        let distinct = policy(
            "b-v1",
            WindowMode::Rolling,
            CountMode::DistinctDay,
            2,
            PeriodKind::Days { span: 3 },
            None,
            BASE,
            None,
        );
        let facts = [
            fact("a", "2026-11-01T10:00:00Z", None),
            fact("b", "2026-11-01T11:00:00Z", None),
            fact("c", "2026-11-03T12:00:00Z", None),
            fact("d", "2026-11-04T00:00:00Z", None),
        ];
        let scope = complete("b-snap", "2026-11-04T00:00:00Z");
        let w = window(
            &completion,
            rolling(),
            None,
            "2026-11-04T00:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&completion, &w, &facts, &scope).expect("B completions evaluates"),
            3,
            Some(3),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let w_day = window(
            &distinct,
            rolling(),
            None,
            "2026-11-04T00:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&distinct, &w_day, &facts, &scope).expect("B days evaluates"),
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );

        let mut before_start = facts.to_vec();
        before_start[0] = fact("a", "2026-10-31T23:59:59Z", None);
        assert_eval(
            &evaluate(&completion, &w, &before_start, &scope)
                .expect("B before start completions evaluates"),
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eval(
            &evaluate(&distinct, &w_day, &before_start, &scope)
                .expect("B before start days evaluates"),
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
    }

    // C — explicit anchored period versus containing selection, with retained
    // negative and positive controls.
    #[test]
    fn fixture_c_explicit_and_containing_selection() {
        let completion = anchored_days("c-v1", CountMode::Completion, 6, 13, None);
        let distinct = anchored_days("c-v1", CountMode::DistinctDay, 6, 13, None);
        let cutoff = "2026-11-14T00:00:00Z";
        let nominal_start = "2026-11-01T00:00:00Z";
        let nominal_end = "2026-11-14T00:00:00Z";
        let negative = [
            fact("c1", "2026-11-01T10:00:00Z", None),
            fact("c2", "2026-11-01T10:00:00Z", None),
            fact("c3", "2026-11-03T10:00:00Z", None),
            fact("c4", "2026-11-05T10:00:00Z", None),
            fact("c5", "2026-11-07T10:00:00Z", None),
            fact("c6", "2026-11-09T10:00:00Z", None),
        ];
        let positive = [
            fact("c1", "2026-11-01T10:00:00Z", None),
            fact("c2", "2026-11-02T10:00:00Z", None),
            fact("c3", "2026-11-03T10:00:00Z", None),
            fact("c4", "2026-11-05T10:00:00Z", None),
            fact("c5", "2026-11-07T10:00:00Z", None),
            fact("c6", "2026-11-09T10:00:00Z", None),
        ];
        let negative_scope = complete("c-snap-negative", cutoff);
        let positive_scope = complete("c-snap-positive", cutoff);

        let w_completion = window(
            &completion,
            explicit(&completion, 0),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        assert_eval(
            &evaluate(&completion, &w_completion, &negative, &negative_scope)
                .expect("C previous completion control evaluates"),
            6,
            Some(6),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let w_distinct = window(
            &distinct,
            explicit(&distinct, 0),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &negative, &negative_scope)
                .expect("C previous distinct-day control evaluates"),
            5,
            Some(5),
            true,
            1,
            1,
            true,
            TargetVerdict::Unsatisfied,
        );
        assert_eval(
            &evaluate(&completion, &w_completion, &positive, &positive_scope)
                .expect("C six-date completion control evaluates"),
            6,
            Some(6),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &positive, &positive_scope)
                .expect("C six-date distinct control evaluates"),
            6,
            Some(6),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );

        let containing_start = "2026-11-14T00:00:00Z";
        let containing_end = "2026-11-27T00:00:00Z";
        let w_containing = window(
            &completion,
            containing(),
            Some(1),
            cutoff,
            containing_start,
            containing_end,
            None,
        );
        let containing_scope = complete("c-snap-containing", cutoff);
        let containing_result = evaluate(&completion, &w_containing, &negative, &containing_scope)
            .expect("C containing completion evaluates");
        assert_eval(
            &containing_result,
            0,
            Some(0),
            true,
            6,
            6,
            true,
            TargetVerdict::NotYetSatisfied,
        );
        assert_eq!(containing_result.period_index, Some(1));
        let w_containing_days = window(
            &distinct,
            containing(),
            Some(1),
            cutoff,
            containing_start,
            containing_end,
            None,
        );
        assert_eval(
            &evaluate(&distinct, &w_containing_days, &negative, &containing_scope)
                .expect("C containing distinct evaluates"),
            0,
            Some(0),
            true,
            6,
            6,
            true,
            TargetVerdict::NotYetSatisfied,
        );

        let roll_completion = policy(
            "c-roll-v1",
            WindowMode::Rolling,
            CountMode::Completion,
            6,
            PeriodKind::Days { span: 13 },
            None,
            BASE,
            None,
        );
        let roll_distinct = policy(
            "c-roll-v1",
            WindowMode::Rolling,
            CountMode::DistinctDay,
            6,
            PeriodKind::Days { span: 13 },
            None,
            BASE,
            None,
        );
        let w_roll = window(
            &roll_completion,
            rolling(),
            None,
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        assert_eval(
            &evaluate(&roll_completion, &w_roll, &negative, &negative_scope)
                .expect("C rolling completion evaluates"),
            6,
            Some(6),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let w_roll_days = window(
            &roll_distinct,
            rolling(),
            None,
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        assert_eval(
            &evaluate(&roll_distinct, &w_roll_days, &negative, &negative_scope)
                .expect("C rolling distinct evaluates"),
            5,
            Some(5),
            true,
            1,
            1,
            true,
            TargetVerdict::Unsatisfied,
        );

        let w_bad_mode = window(
            &roll_completion,
            explicit(&roll_completion, 0),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let mode_error = evaluate(&roll_completion, &w_bad_mode, &negative, &negative_scope)
            .expect_err("anchored selector on rolling policy fails");
        assert_eq!(mode_error.literal_name(), "selection_mode_mismatch");

        let mut w_bad_identity = window(
            &completion,
            explicit(&completion, 0),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        if let WindowSelector::AnchoredPeriod {
            calendar_context_id,
            ..
        } = &mut w_bad_identity.selector
        {
            *calendar_context_id = "wrong-calendar".into();
        }
        let identity_error = evaluate(&completion, &w_bad_identity, &negative, &negative_scope)
            .expect_err("mismatched selector identity fails");
        assert_eq!(identity_error.literal_name(), "selection_identity_mismatch");
    }

    // D — explicit Monday-week selection and containing-period exclusion.
    #[test]
    fn fixture_d_explicit_monday_week() {
        let completion = policy(
            "d-v1",
            WindowMode::Anchored,
            CountMode::Completion,
            4,
            PeriodKind::Week,
            None,
            BASE,
            None,
        );
        let distinct = policy(
            "d-v1",
            WindowMode::Anchored,
            CountMode::DistinctDay,
            4,
            PeriodKind::Week,
            None,
            BASE,
            None,
        );
        let facts = [
            fact("d1", "2026-11-02T12:00:00Z", None),
            fact("d2", "2026-11-03T12:00:00Z", None),
            fact("d3", "2026-11-04T12:00:00Z", None),
            fact("d4", "2026-11-08T12:00:00Z", None),
            fact("d5", "2026-11-09T00:00:00Z", None),
        ];
        let cutoff = "2026-11-09T00:00:00Z";
        let scope = complete("d-snap", cutoff);
        let w = window(
            &completion,
            explicit(&completion, 0),
            Some(0),
            cutoff,
            "2026-11-02T00:00:00Z",
            "2026-11-09T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&completion, &w, &facts, &scope).expect("D previous completion evaluates"),
            4,
            Some(4),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let w_days = window(
            &distinct,
            explicit(&distinct, 0),
            Some(0),
            cutoff,
            "2026-11-02T00:00:00Z",
            "2026-11-09T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&distinct, &w_days, &facts, &scope).expect("D previous distinct evaluates"),
            4,
            Some(4),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );

        let w_containing = window(
            &completion,
            containing(),
            Some(1),
            cutoff,
            "2026-11-09T00:00:00Z",
            "2026-11-16T00:00:00Z",
            None,
        );
        let containing_scope = complete("d-snap-containing", cutoff);
        assert_eval(
            &evaluate(&completion, &w_containing, &facts, &containing_scope)
                .expect("D containing completion evaluates"),
            0,
            Some(0),
            true,
            4,
            4,
            true,
            TargetVerdict::NotYetSatisfied,
        );
        let w_containing_days = window(
            &distinct,
            containing(),
            Some(1),
            cutoff,
            "2026-11-09T00:00:00Z",
            "2026-11-16T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&distinct, &w_containing_days, &facts, &containing_scope)
                .expect("D containing distinct evaluates"),
            0,
            Some(0),
            true,
            4,
            4,
            true,
            TargetVerdict::NotYetSatisfied,
        );
    }

    // G — duration threshold, unknown-duration qualification and no summing.
    #[test]
    fn fixture_g_duration_threshold_and_unknowns() {
        let cutoff = "2026-11-03T00:00:00Z";
        let nominal_start = "2026-11-01T00:00:00Z";
        let nominal_end = "2026-11-04T00:00:00Z";
        let completion = anchored_days("g-v1", CountMode::Completion, 2, 3, Some(600));
        let distinct = anchored_days("g-v1", CountMode::DistinctDay, 2, 3, Some(600));
        let w_completion = window(
            &completion,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let w_distinct = window(
            &distinct,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let scope = complete("g-snap", cutoff);

        let mixed = [
            fact("g600", "2026-11-01T10:00:00Z", Some(600)),
            fact("g599", "2026-11-01T11:00:00Z", Some(599)),
            fact("g-unknown", "2026-11-01T12:00:00Z", None),
        ];
        let mixed_completion = evaluate(&completion, &w_completion, &mixed, &scope)
            .expect("G mixed completion evaluates");
        assert_eval(
            &mixed_completion,
            1,
            Some(2),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eq!(mixed_completion.unknown_duration_count, 1);
        let mixed_distinct =
            evaluate(&distinct, &w_distinct, &mixed, &scope).expect("G mixed distinct evaluates");
        assert_eval(
            &mixed_distinct,
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
        assert_eq!(mixed_distinct.unknown_duration_count, 1);

        let next_day = [
            fact("g600", "2026-11-01T10:00:00Z", Some(600)),
            fact("g599", "2026-11-01T11:00:00Z", Some(599)),
            fact("g-unknown", "2026-11-02T12:00:00Z", None),
        ];
        assert_eval(
            &evaluate(&completion, &w_completion, &next_day, &scope)
                .expect("G unknown next day completion evaluates"),
            1,
            Some(2),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &next_day, &scope)
                .expect("G unknown next day distinct evaluates"),
            1,
            Some(2),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );

        let no_threshold_completion = anchored_days("g-v1", CountMode::Completion, 2, 3, None);
        let no_threshold_distinct = anchored_days("g-v1", CountMode::DistinctDay, 2, 3, None);
        let w_no_threshold_completion = window(
            &no_threshold_completion,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let w_no_threshold_distinct = window(
            &no_threshold_distinct,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        assert_eval(
            &evaluate(
                &no_threshold_completion,
                &w_no_threshold_completion,
                &mixed,
                &scope,
            )
            .expect("G no threshold completion evaluates"),
            3,
            Some(3),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eval(
            &evaluate(
                &no_threshold_distinct,
                &w_no_threshold_distinct,
                &mixed,
                &scope,
            )
            .expect("G no threshold distinct evaluates"),
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );

        let no_summing_completion =
            anchored_days("g-sum-v1", CountMode::Completion, 1, 3, Some(600));
        let no_summing_distinct =
            anchored_days("g-sum-v1", CountMode::DistinctDay, 1, 3, Some(600));
        let w_no_summing_completion = window(
            &no_summing_completion,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let w_no_summing_distinct = window(
            &no_summing_distinct,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let short = [
            fact("g300-a", "2026-11-01T10:00:00Z", Some(300)),
            fact("g300-b", "2026-11-01T11:00:00Z", Some(300)),
        ];
        assert_eval(
            &evaluate(
                &no_summing_completion,
                &w_no_summing_completion,
                &short,
                &scope,
            )
            .expect("G no summing completion evaluates"),
            0,
            Some(0),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
        assert_eval(
            &evaluate(&no_summing_distinct, &w_no_summing_distinct, &short, &scope)
                .expect("G no summing distinct evaluates"),
            0,
            Some(0),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );

        let zero_completion = anchored_days("g-zero-v1", CountMode::Completion, 1, 3, Some(0));
        let zero_distinct = anchored_days("g-zero-v1", CountMode::DistinctDay, 1, 3, Some(0));
        let w_zero_completion = window(
            &zero_completion,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let w_zero_distinct = window(
            &zero_distinct,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let known_zero = [fact("g0", "2026-11-01T10:00:00Z", Some(0))];
        assert_eval(
            &evaluate(&zero_completion, &w_zero_completion, &known_zero, &scope)
                .expect("G zero known completion evaluates"),
            1,
            Some(1),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eval(
            &evaluate(&zero_distinct, &w_zero_distinct, &known_zero, &scope)
                .expect("G zero known distinct evaluates"),
            1,
            Some(1),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let unknown_zero = [fact("g0-missing", "2026-11-01T10:00:00Z", None)];
        assert_eval(
            &evaluate(&zero_completion, &w_zero_completion, &unknown_zero, &scope)
                .expect("G zero unknown completion evaluates"),
            0,
            Some(1),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eval(
            &evaluate(&zero_distinct, &w_zero_distinct, &unknown_zero, &scope)
                .expect("G zero unknown distinct evaluates"),
            0,
            Some(1),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
    }

    // H — policy-version boundary.
    #[test]
    fn fixture_h_policy_version_boundary() {
        let completion = policy(
            "h-v2",
            WindowMode::Anchored,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            "2026-11-02T00:00:00Z",
            None,
        );
        let distinct = policy(
            "h-v2",
            WindowMode::Anchored,
            CountMode::DistinctDay,
            2,
            PeriodKind::Days { span: 3 },
            None,
            "2026-11-02T00:00:00Z",
            None,
        );
        let cutoff = "2026-11-03T00:00:00Z";
        let w_completion = window(
            &completion,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            Some(Partiality::VersionBoundary),
        );
        let w_distinct = window(
            &distinct,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            Some(Partiality::VersionBoundary),
        );
        let scope = complete("h-snap-one", cutoff);
        let one = [
            fact("h-a", "2026-11-01T12:00:00Z", None),
            fact("h-b", "2026-11-02T12:00:00Z", None),
        ];
        let one_completion =
            evaluate(&completion, &w_completion, &one, &scope).expect("H one completion evaluates");
        assert_eval(
            &one_completion,
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eq!(one_completion.partiality, Some(Partiality::VersionBoundary));
        assert_eq!(
            evaluate(&distinct, &w_distinct, &one, &scope)
                .expect("H one distinct evaluates")
                .verdict,
            TargetVerdict::Unknown
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &one, &scope).expect("H one distinct evaluates"),
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );

        let extended = [
            fact("h-a", "2026-11-01T12:00:00Z", None),
            fact("h-b", "2026-11-02T12:00:00Z", None),
            fact("h-c", "2026-11-02T13:00:00Z", None),
        ];
        let extended_scope = complete("h-snap-extended", cutoff);
        assert_eval(
            &evaluate(&completion, &w_completion, &extended, &extended_scope)
                .expect("H satisfied completion evaluates"),
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &extended, &extended_scope)
                .expect("H satisfied distinct evaluates"),
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
    }

    // I — missing history, coverage gaps and exactness.
    #[test]
    fn fixture_i_coverage_gaps_and_exactness() {
        let completion = anchored_days("i-v1", CountMode::Completion, 2, 3, None);
        let distinct = anchored_days("i-v1", CountMode::DistinctDay, 2, 3, None);
        let cutoff = "2026-11-03T00:00:00Z";
        let w_completion = window(
            &completion,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let w_distinct = window(
            &distinct,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let i1 = [fact("i1", "2026-11-01T10:00:00Z", None)];

        let first_gap_scope = complete_with_gap(
            "i-snap-gap-one",
            cutoff,
            "2026-11-01T13:00:00Z",
            "2026-11-01T14:00:00Z",
        );
        let first_gap_completion = evaluate(&completion, &w_completion, &i1, &first_gap_scope)
            .expect("I one gap completion evaluates");
        assert_eval(
            &first_gap_completion,
            1,
            None,
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eq!(first_gap_completion.gaps.len(), 1);
        assert_eq!(
            first_gap_completion.gaps[0],
            UtcInterval::new(ts("2026-11-01T13:00:00Z"), ts("2026-11-01T14:00:00Z"))
        );
        let first_gap_distinct = evaluate(&distinct, &w_distinct, &i1, &first_gap_scope)
            .expect("I one gap distinct evaluates");
        assert_eval(
            &first_gap_distinct,
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
        assert_eq!(first_gap_distinct.gaps.len(), 1);

        let next_gap_scope = complete_with_gap(
            "i-snap-gap-two",
            cutoff,
            "2026-11-02T13:00:00Z",
            "2026-11-02T14:00:00Z",
        );
        assert_eval(
            &evaluate(&completion, &w_completion, &i1, &next_gap_scope)
                .expect("I gap next day completion evaluates"),
            1,
            None,
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &i1, &next_gap_scope)
                .expect("I gap next day distinct evaluates"),
            1,
            Some(2),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );

        let with_i2 = [
            fact("i1", "2026-11-01T10:00:00Z", None),
            fact("i2", "2026-11-02T10:00:00Z", None),
        ];
        assert_eval(
            &evaluate(&completion, &w_completion, &with_i2, &next_gap_scope)
                .expect("I known satisfies completion evaluates"),
            2,
            None,
            false,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let known_distinct = evaluate(&distinct, &w_distinct, &with_i2, &next_gap_scope)
            .expect("I known satisfies distinct evaluates");
        assert_eval(
            &known_distinct,
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eq!(known_distinct.gaps.len(), 1);

        let empty_policy = policy(
            "i-empty-v1",
            WindowMode::Rolling,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            BASE,
            None,
        );
        let empty_distinct = policy(
            "i-empty-v1",
            WindowMode::Rolling,
            CountMode::DistinctDay,
            2,
            PeriodKind::Days { span: 3 },
            None,
            BASE,
            None,
        );
        let empty_cutoff = "2026-11-04T00:00:00Z";
        let w_empty = window(
            &empty_policy,
            rolling(),
            None,
            empty_cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let w_empty_days = window(
            &empty_distinct,
            rolling(),
            None,
            empty_cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let empty_scope = complete("i-snap-empty", empty_cutoff);
        assert_eval(
            &evaluate(&empty_policy, &w_empty, &[], &empty_scope)
                .expect("I empty rolling evaluates"),
            0,
            Some(0),
            true,
            2,
            2,
            true,
            TargetVerdict::Unsatisfied,
        );
        assert_eval(
            &evaluate(&empty_distinct, &w_empty_days, &[], &empty_scope)
                .expect("I empty rolling distinct evaluates"),
            0,
            Some(0),
            true,
            2,
            2,
            true,
            TargetVerdict::Unsatisfied,
        );
    }

    // J — completion-time membership versus scheduled attribution.
    #[test]
    fn fixture_j_completion_time_membership() {
        let early_completion = policy(
            "j-v1",
            WindowMode::Anchored,
            CountMode::Completion,
            1,
            PeriodKind::Days { span: 1 },
            None,
            BASE,
            None,
        );
        let early_distinct = policy(
            "j-v1",
            WindowMode::Anchored,
            CountMode::DistinctDay,
            1,
            PeriodKind::Days { span: 1 },
            None,
            BASE,
            None,
        );
        let early = [fact("j-early", "2026-11-01T12:00:00Z", None)];
        let w_early = window(
            &early_completion,
            explicit(&early_completion, 0),
            Some(0),
            "2026-11-02T00:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z",
            None,
        );
        let early_scope = complete("j-snap-early", "2026-11-02T00:00:00Z");
        assert_eval(
            &evaluate(&early_completion, &w_early, &early, &early_scope)
                .expect("J early completion evaluates"),
            1,
            Some(1),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let w_early_days = window(
            &early_distinct,
            explicit(&early_distinct, 0),
            Some(0),
            "2026-11-02T00:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&early_distinct, &w_early_days, &early, &early_scope)
                .expect("J early distinct evaluates"),
            1,
            Some(1),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );

        let late = [fact("j-late", "2026-11-03T12:00:00Z", None)];
        let late_cutoff = "2026-11-04T00:00:00Z";
        let w_late = window(
            &early_completion,
            explicit(&early_completion, 2),
            Some(2),
            late_cutoff,
            "2026-11-03T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let late_scope = complete("j-snap-late", late_cutoff);
        assert_eval(
            &evaluate(&early_completion, &w_late, &late, &late_scope)
                .expect("J late completion evaluates"),
            1,
            Some(1),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        let w_late_days = window(
            &early_distinct,
            explicit(&early_distinct, 2),
            Some(2),
            late_cutoff,
            "2026-11-03T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&early_distinct, &w_late_days, &late, &late_scope)
                .expect("J late distinct evaluates"),
            1,
            Some(1),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
    }

    // N — exact nanosecond cutoff and one synthetic write at the cutoff.
    #[test]
    fn fixture_n_nanosecond_cutoff_and_single_write() {
        let completion = anchored_days("n-v1", CountMode::Completion, 3, 3, None);
        let cutoff = "2026-11-03T12:00:00.000000000Z";
        let nominal_start = "2026-11-01T00:00:00.000000000Z";
        let nominal_end = "2026-11-04T00:00:00.000000000Z";
        let w = window(
            &completion,
            containing(),
            Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let mut facts = vec![
            fact("nano-before-start", "2026-10-31T23:59:59.999999999Z", None),
            fact("nano-start", "2026-11-01T00:00:00.000000000Z", None),
            fact("nano-before-cutoff", "2026-11-03T11:59:59.999999999Z", None),
            fact("nano-end", "2026-11-04T00:00:00.000000000Z", None),
        ];
        let scope = complete("n-snap-before", cutoff);
        let before = evaluate(&completion, &w, &facts, &scope).expect("N before write evaluates");
        assert_eval(
            &before,
            2,
            Some(2),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );

        facts.push(fact("nano-cutoff", "2026-11-03T12:00:00.000000000Z", None));
        let after_same_cutoff =
            evaluate(&completion, &w, &facts, &scope).expect("N after write same cutoff evaluates");
        assert_eval(
            &after_same_cutoff,
            2,
            Some(2),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
        let repeated =
            evaluate(&completion, &w, &facts, &scope).expect("N repeated read evaluates");
        assert_eq!(after_same_cutoff, repeated);

        let later_cutoff = "2026-11-03T12:00:00.000000001Z";
        let w_later = window(
            &completion,
            containing(),
            Some(0),
            later_cutoff,
            nominal_start,
            nominal_end,
            None,
        );
        let later_scope = complete("n-snap-after", later_cutoff);
        assert_eval(
            &evaluate(&completion, &w_later, &facts, &later_scope)
                .expect("N one nanosecond later evaluates"),
            3,
            Some(3),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
    }

    // M — remaining duration edge cases.
    #[test]
    fn fixture_m_duration_edge_cases() {
        let completion = anchored_days("m-v1", CountMode::Completion, 2, 3, Some(600));
        let distinct = anchored_days("m-v1", CountMode::DistinctDay, 2, 3, Some(600));
        let cutoff = "2026-11-03T00:00:00Z";
        let w_completion = window(
            &completion,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let w_distinct = window(
            &distinct,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let scope = complete("m-snap", cutoff);
        let detail = [
            fact("m600", "2026-11-01T10:00:00Z", Some(600)),
            fact("m-missing", "2026-11-01T12:00:00Z", None),
        ];
        assert_eval(
            &evaluate(&completion, &w_completion, &detail, &scope)
                .expect("M detail completion evaluates"),
            1,
            Some(2),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &detail, &scope)
                .expect("M detail distinct evaluates"),
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );

        let new_day = [
            fact("m600", "2026-11-01T10:00:00Z", Some(600)),
            fact("m-missing", "2026-11-02T12:00:00Z", None),
        ];
        assert_eval(
            &evaluate(&completion, &w_completion, &new_day, &scope)
                .expect("M new day completion evaluates"),
            1,
            Some(2),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &new_day, &scope)
                .expect("M new day distinct evaluates"),
            1,
            Some(2),
            false,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );

        let no_threshold_completion = anchored_days("m-v1", CountMode::Completion, 2, 3, None);
        let no_threshold_distinct = anchored_days("m-v1", CountMode::DistinctDay, 2, 3, None);
        let w_nt_completion = window(
            &no_threshold_completion,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let w_nt_distinct = window(
            &no_threshold_distinct,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        assert_eval(
            &evaluate(&no_threshold_completion, &w_nt_completion, &detail, &scope)
                .expect("M no threshold completion evaluates"),
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eval(
            &evaluate(&no_threshold_distinct, &w_nt_distinct, &detail, &scope)
                .expect("M no threshold distinct evaluates"),
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
    }

    // Q — numeric, capacity, representability and checked-accumulator seams.
    #[test]
    fn q_numeric_ranges_and_types() {
        use serde_json::json;

        assert_eq!(validate_count_value(&json!(1)), Ok(1));
        assert_eq!(validate_count_value(&json!(4_294_967_295u64)), Ok(u32::MAX));
        for invalid in [json!(0), json!(-1), json!(4_294_967_296u64)] {
            assert_eq!(
                validate_count_value(&invalid).unwrap_err().literal_name(),
                "invalid_range"
            );
        }
        assert_eq!(validate_duration_value(&json!(0)), Ok(0));
        assert_eq!(
            validate_duration_value(&json!(4_294_967_295u64)),
            Ok(u32::MAX)
        );
        assert_eq!(
            validate_duration_value(&json!(4_294_967_296u64))
                .unwrap_err()
                .literal_name(),
            "invalid_range"
        );
        for invalid in [json!(0.5), json!(true)] {
            assert_eq!(
                validate_duration_value(&invalid)
                    .unwrap_err()
                    .literal_name(),
                "invalid_type"
            );
        }

        let zero_target = anchored_days("q-zero-v1", CountMode::Completion, 0, 3, None);
        let w = window(
            &zero_target,
            containing(),
            Some(0),
            "2026-11-03T00:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let scope = complete("q-zero-snap", "2026-11-03T00:00:00Z");
        assert_eq!(
            evaluate(&zero_target, &w, &[], &scope)
                .unwrap_err()
                .literal_name(),
            "invalid_range"
        );

        let mut zero_span = anchored_days("q-zero-span", CountMode::Completion, 1, 3, None);
        zero_span.period.kind = PeriodKind::Days { span: 0 };
        let w_span = window(
            &zero_span,
            containing(),
            Some(0),
            "2026-11-03T00:00:00Z",
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        assert_eq!(
            evaluate(&zero_span, &w_span, &[], &scope)
                .unwrap_err()
                .literal_name(),
            "invalid_range"
        );
    }

    #[test]
    fn q_distinct_day_capacity_contract() {
        let over = anchored_days("q-cap-v1", CountMode::DistinctDay, 4, 3, None);
        let cutoff = "2026-11-04T00:00:00Z";
        let w = window(
            &over,
            explicit(&over, 0),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let scope = complete("q-cap-snap", cutoff);
        let facts = [fact("q-cap-known", "2026-11-01T12:00:00Z", None)];
        let error = evaluate(&over, &w, &facts, &scope)
            .expect_err("distinct-day target above capacity is unattainable");
        assert_eq!(error.literal_name(), "unattainable_target");

        let feasible = anchored_days("q-cap-v1", CountMode::DistinctDay, 2, 3, None);
        let mid_cutoff = "2026-11-02T12:00:00Z";
        let w_mid = window(
            &feasible,
            explicit(&feasible, 0),
            Some(0),
            mid_cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let mid_scope = complete("q-cap-mid-snap", mid_cutoff);
        assert_eval(
            &evaluate(&feasible, &w_mid, &facts, &mid_scope)
                .expect("feasible partial period evaluates"),
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
    }

    #[test]
    fn q_unrepresentable_windows_fail_before_evaluation() {
        let policy = anchored_days("q-ov-v1", CountMode::Completion, 1, 1, None);
        let nominal_start = ts("9999-12-31T00:00:00Z");
        let nominal_end = NaiveDate::from_ymd_opt(10_000, 1, 1)
            .expect("chrono supports year 10000")
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc();
        let cutoff = ts("9999-12-31T12:00:00Z");
        let w = ResolvedTargetWindow {
            policy_version_id: policy.policy_version_id.clone(),
            calendar_context_id: policy.calendar_context_id.clone(),
            rules_manifest_id: policy.rules_manifest_id.clone(),
            selector: containing(),
            period_index: Some(0),
            cutoff,
            nominal_start,
            nominal_end,
            effective_start: policy.effective_start,
            effective_end: policy.effective_end,
            evaluated_start: nominal_start,
            evaluated_end: cutoff,
            buckets: utc_buckets(nominal_start, cutoff),
            capacity: nominal_capacity(nominal_start, nominal_end),
            partiality: None,
        };
        let scope = complete("q-ov-snap", "9999-12-31T12:00:00Z");
        assert_eq!(
            evaluate(&policy, &w, &[], &scope)
                .unwrap_err()
                .literal_name(),
            "unrepresentable_window"
        );

        let underflow_policy = anchored_days("q-uf-v1", CountMode::Completion, 1, 2, None);
        let underflow_start = NaiveDate::from_ymd_opt(0, 12, 31)
            .expect("chrono supports year 0")
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc();
        let underflow_end = ts("0001-01-02T00:00:00Z");
        let underflow_cutoff = ts("0001-01-01T12:00:00Z");
        let w_underflow = ResolvedTargetWindow {
            policy_version_id: underflow_policy.policy_version_id.clone(),
            calendar_context_id: underflow_policy.calendar_context_id.clone(),
            rules_manifest_id: underflow_policy.rules_manifest_id.clone(),
            selector: containing(),
            period_index: Some(0),
            cutoff: underflow_cutoff,
            nominal_start: underflow_start,
            nominal_end: underflow_end,
            effective_start: underflow_policy.effective_start,
            effective_end: underflow_policy.effective_end,
            evaluated_start: ts("0001-01-01T00:00:00Z"),
            evaluated_end: underflow_cutoff,
            buckets: utc_buckets(ts("0001-01-01T00:00:00Z"), underflow_cutoff),
            capacity: nominal_capacity(underflow_start, underflow_end),
            partiality: None,
        };
        let underflow_scope = complete("q-uf-snap", "0001-01-01T12:00:00Z");
        assert_eq!(
            evaluate(&underflow_policy, &w_underflow, &[], &underflow_scope)
                .unwrap_err()
                .literal_name(),
            "unrepresentable_window"
        );
    }

    #[test]
    fn q_count_overflow_uses_the_checked_accumulator() {
        let mut accumulator = CountAccumulator::new(u64::MAX);
        let error = accumulator
            .checked_add(1)
            .expect_err("u64::MAX + 1 overflows");
        assert_eq!(error.literal_name(), "count_overflow");
        assert_eq!(accumulator.value(), u64::MAX);

        let mut next = CountAccumulator::new(u64::MAX - 1);
        assert_eq!(next.checked_add(1), Ok(u64::MAX));
        assert_eq!(next.value(), u64::MAX);
    }

    // R — retained synthetic reopen/legacy controls and the late fact.
    #[test]
    fn fixture_r_reopen_and_late_fact() {
        let completion = anchored_days("r-v1", CountMode::Completion, 3, 3, None);
        let distinct = anchored_days("r-v1", CountMode::DistinctDay, 3, 3, None);
        let cutoff = "2026-11-03T00:00:00Z";
        let w_completion = window(
            &completion,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let w_distinct = window(
            &distinct,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let reopened = [
            fact("r1", "2026-11-01T10:00:00Z", None),
            fact("r2", "2026-11-02T11:00:00Z", None),
        ];
        let reopen_scope = complete("r-snap-reopen", cutoff);
        assert_eval(
            &evaluate(&completion, &w_completion, &reopened, &reopen_scope)
                .expect("R reopen completion evaluates"),
            2,
            Some(2),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
        assert_eval(
            &evaluate(&distinct, &w_distinct, &reopened, &reopen_scope)
                .expect("R reopen distinct evaluates"),
            2,
            Some(2),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );

        let late = [
            fact("r1", "2026-11-01T10:00:00Z", None),
            fact("r2", "2026-11-02T11:00:00Z", None),
            fact("r3", "2026-11-02T12:00:00Z", None),
        ];
        let late_scope = complete("r-snap-late", cutoff);
        let late_completion = evaluate(&completion, &w_completion, &late, &late_scope)
            .expect("R late completion evaluates");
        assert_eval(
            &late_completion,
            3,
            Some(3),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_ne!(late_completion.snapshot_id, reopen_scope.snapshot_id);
        assert_eval(
            &evaluate(&distinct, &w_distinct, &late, &late_scope)
                .expect("R late distinct evaluates"),
            2,
            Some(2),
            true,
            1,
            1,
            true,
            TargetVerdict::NotYetSatisfied,
        );
    }

    // O — startup/adoption clipping and rolling warm-up.
    #[test]
    fn fixture_o_startup_partiality() {
        let anchored = policy(
            "o-anchored-v1",
            WindowMode::Anchored,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            "2026-11-02T00:00:00Z",
            None,
        );
        let distinct = policy(
            "o-anchored-v1",
            WindowMode::Anchored,
            CountMode::DistinctDay,
            2,
            PeriodKind::Days { span: 3 },
            None,
            "2026-11-02T00:00:00Z",
            None,
        );
        let cutoff = "2026-11-03T00:00:00Z";
        let w = window(
            &anchored,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            Some(Partiality::StartupPartial),
        );
        let w_days = window(
            &distinct,
            containing(),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            Some(Partiality::StartupPartial),
        );
        let one = [fact("o1", "2026-11-02T12:00:00Z", None)];
        let scope = complete("o-snap-one", cutoff);
        let one_result = evaluate(&anchored, &w, &one, &scope).expect("O one evaluates");
        assert_eval(
            &one_result,
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eq!(one_result.partiality, Some(Partiality::StartupPartial));
        assert_eval(
            &evaluate(&distinct, &w_days, &one, &scope).expect("O one distinct evaluates"),
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );

        let two = [
            fact("o1", "2026-11-02T12:00:00Z", None),
            fact("o2", "2026-11-02T13:00:00Z", None),
        ];
        let two_scope = complete("o-snap-two", cutoff);
        assert_eval(
            &evaluate(&anchored, &w, &two, &two_scope).expect("O two completion evaluates"),
            2,
            Some(2),
            true,
            0,
            0,
            true,
            TargetVerdict::Satisfied,
        );
        assert_eval(
            &evaluate(&distinct, &w_days, &two, &two_scope).expect("O two distinct evaluates"),
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );

        let empty_scope = complete("o-snap-empty", cutoff);
        assert_eval(
            &evaluate(&anchored, &w, &[], &empty_scope).expect("O empty clipped evaluates"),
            0,
            Some(0),
            true,
            0,
            2,
            false,
            TargetVerdict::Unknown,
        );
        assert_eval(
            &evaluate(&distinct, &w_days, &[], &empty_scope)
                .expect("O empty clipped distinct evaluates"),
            0,
            Some(0),
            true,
            0,
            2,
            false,
            TargetVerdict::Unknown,
        );

        let empty_full = policy(
            "o-empty-v1",
            WindowMode::Rolling,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            BASE,
            None,
        );
        let full_cutoff = "2026-11-04T00:00:00Z";
        let w_full = window(
            &empty_full,
            rolling(),
            None,
            full_cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            None,
        );
        let full_scope = complete("o-snap-full", full_cutoff);
        assert_eval(
            &evaluate(&empty_full, &w_full, &[], &full_scope).expect("O empty full evaluates"),
            0,
            Some(0),
            true,
            2,
            2,
            true,
            TargetVerdict::Unsatisfied,
        );
    }

    // P — retained historical timezone/version contexts at the evaluator seam.
    #[test]
    fn fixture_p_version_contexts() {
        let v1 = policy(
            "p-v1",
            WindowMode::Anchored,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            BASE,
            Some("2026-11-02T00:00:00Z"),
        );
        let cutoff = "2026-11-03T00:00:00Z";
        let w_v1 = window(
            &v1,
            explicit(&v1, 0),
            Some(0),
            cutoff,
            "2026-11-01T00:00:00Z",
            "2026-11-04T00:00:00Z",
            Some(Partiality::VersionBoundary),
        );
        let facts = [
            fact("p-x", "2026-11-01T12:00:00Z", None),
            fact("p-y", "2026-11-02T12:00:00Z", None),
        ];
        let scope = complete("p-snap-v1", cutoff);
        let v1_result = evaluate(&v1, &w_v1, &facts, &scope).expect("P v1 index0 evaluates");
        assert_eval(
            &v1_result,
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );
        assert_eq!(v1_result.partiality, Some(Partiality::VersionBoundary));

        let v2 = policy(
            "p-v2",
            WindowMode::Anchored,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            "2026-11-02T00:00:00Z",
            None,
        );
        let w_v2 = window(
            &v2,
            explicit(&v2, 0),
            Some(0),
            cutoff,
            "2026-11-01T06:00:00Z",
            "2026-11-04T07:00:00Z",
            Some(Partiality::VersionBoundary),
        );
        let v2_result = evaluate(&v2, &w_v2, &facts, &scope).expect("P v2 index0 evaluates");
        assert_eval(
            &v2_result,
            1,
            Some(1),
            true,
            0,
            1,
            false,
            TargetVerdict::Unknown,
        );

        let roll = policy(
            "p-roll-v1",
            WindowMode::Rolling,
            CountMode::Completion,
            2,
            PeriodKind::Days { span: 3 },
            None,
            BASE,
            Some("2026-11-02T00:00:00Z"),
        );
        let roll_cutoff = "2026-11-02T00:00:00Z";
        let w_roll = window(
            &roll,
            rolling(),
            None,
            roll_cutoff,
            "2026-10-30T00:00:00Z",
            "2026-11-02T00:00:00Z",
            None,
        );
        let roll_scope = complete("p-snap-roll", roll_cutoff);
        assert_eval(
            &evaluate(&roll, &w_roll, &facts, &roll_scope).expect("P historical rolling evaluates"),
            1,
            Some(1),
            true,
            1,
            1,
            true,
            TargetVerdict::Unsatisfied,
        );
    }
}

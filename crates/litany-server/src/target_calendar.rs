//! Server-owned calendar resolver for flexible period targets (contract slice C).
//!
//! This module implements the server half of `docs/flexible-targets.md` sections
//! 2 and 3: it validates a target-policy request, selects exactly one immutable
//! policy version, maps the version's calendar context onto one embedded
//! immutable IANA rules payload, and returns a [`ResolvedTargetWindow`] built on
//! slice B's shared UTC boundary types. It does not count facts (that is the
//! pure evaluator in `litany-core`) and it does not persist policy versions,
//! contexts or evidence (that is a separately gated slice).
//!
//! Rules are bundled and reproducible: all zone lookups read the single
//! `rules/litany-calendar-rules-2026f.bin` payload compiled from the official
//! IANA tzdata release named in `rules/litany-calendar-rules-2026f.manifest.json`.
//! No operating-system tzdb, clock or network read occurs here. A missing
//! retained rules manifest or zone fails closed with
//! [`TargetError::RulesUnavailable`], never with a host-rules substitution.
//!
//! Derived local boundaries follow the contract's boundary rule: an ambiguous
//! local wall time resolves to the earlier UTC candidate; a nonexistent local
//! wall time fails with [`TargetError::NonexistentLocalBoundary`]. A
//! caller-supplied cutoff is an instant and is never reinterpreted.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{
    DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike, Weekday,
};
use litany_core::target::{
    CalendarContextId, CountMode, Partiality, PeriodKind, PolicyVersionId, ResolvedTargetWindow,
    RulesManifestId, TargetError, TargetPolicy, Timestamp, UtcBucket, WindowMode, WindowSelector,
};
use serde::Deserialize;

/// The single embedded immutable calendar rules payload.
pub const RULES_PAYLOAD: &[u8] = include_bytes!("../rules/litany-calendar-rules-2026f.bin");

/// The manifest that records the payload's real release, digest and versions.
pub const RULES_MANIFEST_JSON: &str =
    include_str!("../rules/litany-calendar-rules-2026f.manifest.json");

/// Payload magic: exactly the first sixteen bytes of the bundled payload.
const PAYLOAD_MAGIC: &[u8; 16] = b"LITANYCALRULES1\n";

/// Deserialized immutable rules manifest (embedded alongside the payload).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RulesManifest {
    /// Manifest schema revision.
    pub schema_version: u32,
    /// Stable manifest identity retained by policy versions.
    pub manifest_id: String,
    /// Real IANA tzdata release compiled into the payload.
    pub iana_release: String,
    /// Repository-relative payload path.
    pub payload_path: String,
    /// SHA-256 of the exact payload bytes.
    pub payload_sha256: String,
    /// Payload length in bytes.
    pub payload_bytes: u64,
    /// Number of zone names in the payload.
    pub zone_count: u32,
    /// Number of deduplicated TZif blobs in the payload.
    pub blob_count: u32,
    /// Supported UTC range statement.
    pub supported_range: String,
    /// Derived-local-boundary rule applied by the resolver.
    pub boundary_rule: String,
    /// Resolver implementation identity.
    pub resolver: ResolverIdentity,
    /// Versions of the rules dependency and the IANA data.
    pub dependency_versions: BTreeMap<String, String>,
    /// Provenance of the bundled payload.
    pub source: String,
}

/// Resolver implementation identity recorded in the manifest.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ResolverIdentity {
    /// Resolver module name.
    pub name: String,
    /// Resolver version.
    pub version: String,
}

/// One embedded immutable rules bundle: manifest plus parsed TZif zones.
#[derive(Debug, Clone)]
pub struct RulesBundle {
    manifest: RulesManifest,
    zones: BTreeMap<String, tz::TimeZone>,
}

impl RulesBundle {
    /// Load and verify the embedded payload against the embedded manifest.
    ///
    /// Fails closed with [`TargetError::RulesUnavailable`] when the payload is
    /// malformed or its SHA-256 does not match the manifest record.
    pub fn bundled() -> Result<Self, TargetError> {
        Self::from_parts(RULES_PAYLOAD, RULES_MANIFEST_JSON)
    }

    /// Load a payload/manifest pair, verifying the recorded digest.
    pub fn from_parts(payload: &[u8], manifest_json: &str) -> Result<Self, TargetError> {
        let manifest: RulesManifest = serde_json::from_str(manifest_json).map_err(|error| {
            TargetError::RulesUnavailable(format!("rules manifest is not valid JSON: {error}"))
        })?;
        if manifest.payload_bytes != payload.len() as u64 {
            return Err(TargetError::RulesUnavailable(format!(
                "rules payload is {} bytes but the manifest records {}",
                payload.len(),
                manifest.payload_bytes
            )));
        }
        let actual = sha256_hex(payload);
        if actual != manifest.payload_sha256 {
            return Err(TargetError::RulesUnavailable(format!(
                "rules payload SHA-256 {actual} does not match manifest {}",
                manifest.payload_sha256
            )));
        }
        let zones = parse_payload(payload, &manifest)?;
        if zones.len() as u32 != manifest.zone_count {
            return Err(TargetError::RulesUnavailable(format!(
                "rules payload holds {} zones but the manifest records {}",
                zones.len(),
                manifest.zone_count
            )));
        }
        Ok(Self { manifest, zones })
    }

    /// The verified immutable manifest.
    pub fn manifest(&self) -> &RulesManifest {
        &self.manifest
    }

    /// True when the payload carries the named IANA zone.
    pub fn has_zone(&self, zone_id: &str) -> bool {
        self.zones.contains_key(zone_id)
    }

    fn zone(&self, zone_id: &str) -> Option<&tz::TimeZone> {
        self.zones.get(zone_id)
    }

    /// Resolve one UTC instant to its local date in the retained zone, using
    /// only the bundled immutable rules.
    ///
    /// The anchored-policy dispatch uses this to turn a policy version's
    /// `period_anchor` instant into the local-midnight origin date the
    /// contract defines; it never derives the date from the UTC instant
    /// directly. Fails closed when the retained manifest identity is not the
    /// bundled manifest or the zone is absent; host rules are never
    /// substituted.
    pub fn local_date(
        &self,
        zone_id: &str,
        rules_manifest_id: &RulesManifestId,
        instant: Timestamp,
    ) -> Result<NaiveDate, TargetError> {
        if rules_manifest_id.as_str() != self.manifest.manifest_id {
            return Err(TargetError::RulesUnavailable(format!(
                "retained rules manifest {rules_manifest_id} is not bundled"
            )));
        }
        let time_zone = self.zone(zone_id).ok_or_else(|| {
            TargetError::RulesUnavailable(format!(
                "zone {zone_id} is not present in bundled rules manifest {}",
                self.manifest.manifest_id
            ))
        })?;
        let zone = ZoneRules {
            zone_id,
            time_zone: Some(time_zone),
        };
        Ok(zone.local_datetime(instant)?.date())
    }
}

fn parse_payload(
    payload: &[u8],
    manifest: &RulesManifest,
) -> Result<BTreeMap<String, tz::TimeZone>, TargetError> {
    if payload.len() < 24 || !payload.starts_with(PAYLOAD_MAGIC) {
        return Err(TargetError::RulesUnavailable(
            "rules payload magic or header is malformed".to_owned(),
        ));
    }
    let blob_count = read_u32(payload, 16)? as usize;
    let zone_count = read_u32(payload, 20)? as usize;
    if blob_count != manifest.blob_count as usize || zone_count != manifest.zone_count as usize {
        return Err(TargetError::RulesUnavailable(
            "rules payload header disagrees with the manifest counts".to_owned(),
        ));
    }
    let mut cursor = 24usize;
    let mut blobs: Vec<&[u8]> = Vec::with_capacity(blob_count);
    for _ in 0..blob_count {
        let length = read_u32(payload, cursor)? as usize;
        cursor += 4;
        let end = cursor.checked_add(length).ok_or_else(|| {
            TargetError::RulesUnavailable("rules payload blob length overflows".to_owned())
        })?;
        let blob = payload.get(cursor..end).ok_or_else(|| {
            TargetError::RulesUnavailable("rules payload blob is truncated".to_owned())
        })?;
        blobs.push(blob);
        cursor = end;
    }
    let mut zones = BTreeMap::new();
    for _ in 0..zone_count {
        let name_len = read_u16(payload, cursor)? as usize;
        cursor += 2;
        let end = cursor.checked_add(name_len).ok_or_else(|| {
            TargetError::RulesUnavailable("rules payload zone name overflows".to_owned())
        })?;
        let name = payload.get(cursor..end).ok_or_else(|| {
            TargetError::RulesUnavailable("rules payload zone name is truncated".to_owned())
        })?;
        cursor = end;
        let name = std::str::from_utf8(name).map_err(|error| {
            TargetError::RulesUnavailable(format!("rules payload zone name is not UTF-8: {error}"))
        })?;
        let index = read_u32(payload, cursor)? as usize;
        cursor += 4;
        let blob = blobs.get(index).ok_or_else(|| {
            TargetError::RulesUnavailable(format!(
                "rules payload zone {name} points at missing blob {index}"
            ))
        })?;
        let time_zone = tz::TimeZone::from_tz_data(blob).map_err(|error| {
            TargetError::RulesUnavailable(format!(
                "rules payload zone {name} is not a valid TZif file: {error}"
            ))
        })?;
        zones.insert(name.to_owned(), time_zone);
    }
    if cursor != payload.len() {
        return Err(TargetError::RulesUnavailable(
            "rules payload has trailing bytes".to_owned(),
        ));
    }
    Ok(zones)
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, TargetError> {
    let slice = bytes.get(offset..offset + 2).ok_or_else(|| {
        TargetError::RulesUnavailable("rules payload header is truncated".to_owned())
    })?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, TargetError> {
    let slice = bytes.get(offset..offset + 4).ok_or_else(|| {
        TargetError::RulesUnavailable("rules payload header is truncated".to_owned())
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// SHA-256 of the supplied bytes as lowercase hexadecimal.
///
/// Used only to verify the immutable embedded payload against its manifest and
/// to record the real digest in acceptance tests; it is not a general crypto
/// surface.
pub fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut schedule = [0u32; 64];
        for (index, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            schedule[index] = u32::from_be_bytes(*word);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(K[index])
                .wrapping_add(schedule[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut hex = String::with_capacity(64);
    for word in state {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

/// Where an anchored period index zero begins, in local wall time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchoredOrigin {
    /// Day blocks begin at this local date's midnight.
    Day {
        /// Local date of index-zero midnight.
        local_origin: NaiveDate,
    },
    /// Week blocks begin at this local week-boundary midnight; its weekday
    /// must equal `week_start`.
    Week {
        /// Local date of index-zero week-boundary midnight.
        local_origin: NaiveDate,
        /// Explicit week start day.
        week_start: Weekday,
    },
    /// Month blocks begin at the first local midnight of this month.
    Month {
        /// Index-zero year.
        year: i32,
        /// Index-zero month (1-12).
        month: u32,
    },
    /// Year blocks begin at January 1 local midnight of this year.
    Year {
        /// Index-zero year.
        year: i32,
    },
}

/// Why a policy version's effective start clips a nominal period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveStart {
    /// First adoption of the policy; clipping reports `startup_partial`.
    Adoption,
    /// Boundary after an earlier immutable version; clipping reports
    /// `version_boundary`.
    VersionBoundary,
}

/// An immutable policy version as the resolver sees it: slice B's policy plus
/// the anchored origin and effective-start classification.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolverPolicyVersion {
    /// Shared immutable policy fields (identities, period, target, effectivity).
    pub policy: TargetPolicy,
    /// Required anchored origin; must be `None` for rolling versions.
    pub anchored_origin: Option<AnchoredOrigin>,
    /// Classification of the version's effective start.
    pub effective_start_kind: EffectiveStart,
}

/// One retained calendar context binding a zone to a rules manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarContext {
    /// Context identity retained by policy versions.
    pub calendar_context_id: CalendarContextId,
    /// IANA zone identity supplied to the resolver.
    pub zone_id: String,
    /// Immutable rules-manifest identity that must be bundled.
    pub rules_manifest_id: RulesManifestId,
    /// Boundary rule bound by the context.
    pub boundary_rule: BoundaryRule,
}

/// Derived-local-boundary rule bound by a calendar context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryRule {
    /// Ambiguous local wall times resolve to the earlier UTC candidate;
    /// nonexistent local wall times are typed errors.
    EarlierUtcCandidate,
}

/// How the request selects its immutable policy version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicySelector {
    /// Select one explicit immutable version.
    ExplicitVersion(PolicyVersionId),
    /// Select the single version effective at the cutoff instant.
    VersionAtCutoff,
}

/// One resolver request from contract section 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveTargetRequest {
    /// Immutable policy-version selection.
    pub policy_selector: PolicySelector,
    /// Caller-supplied evaluation cutoff instant.
    pub cutoff_utc: Timestamp,
    /// Anchored or rolling window selection.
    pub window_selection: WindowSelector,
}

/// Server-owned resolver over an immutable in-memory policy/context catalog.
#[derive(Debug, Clone)]
pub struct TargetCalendarResolver {
    versions: BTreeMap<PolicyVersionId, ResolverPolicyVersion>,
    contexts: BTreeMap<CalendarContextId, CalendarContext>,
    rules: RulesBundle,
}

impl TargetCalendarResolver {
    /// Build a resolver over the embedded verified rules bundle.
    pub fn new(
        versions: Vec<ResolverPolicyVersion>,
        contexts: Vec<CalendarContext>,
    ) -> Result<Self, TargetError> {
        Self::with_rules(RulesBundle::bundled()?, versions, contexts)
    }

    /// Build a resolver over an explicitly supplied verified rules bundle.
    pub fn with_rules(
        rules: RulesBundle,
        versions: Vec<ResolverPolicyVersion>,
        contexts: Vec<CalendarContext>,
    ) -> Result<Self, TargetError> {
        let mut version_map = BTreeMap::new();
        for version in versions {
            if version_map
                .insert(version.policy.policy_version_id.clone(), version)
                .is_some()
            {
                return Err(TargetError::InvalidWindow(
                    "duplicate policy-version identity in resolver catalog".to_owned(),
                ));
            }
        }
        let mut context_map = BTreeMap::new();
        for context in contexts {
            if context_map
                .insert(context.calendar_context_id.clone(), context)
                .is_some()
            {
                return Err(TargetError::InvalidWindow(
                    "duplicate calendar-context identity in resolver catalog".to_owned(),
                ));
            }
        }
        Ok(Self {
            versions: version_map,
            contexts: context_map,
            rules,
        })
    }

    /// The immutable rules manifest backing this resolver.
    pub fn rules_manifest(&self) -> &RulesManifest {
        self.rules.manifest()
    }

    /// Resolve one immutable UTC window from the supplied request.
    pub fn resolve(
        &self,
        request: &ResolveTargetRequest,
    ) -> Result<ResolvedTargetWindow, TargetError> {
        validate_utc_timestamp(request.cutoff_utc, "cutoff")?;
        let version = self.select_version(request)?;
        let policy = &version.policy;
        validate_policy(policy)?;
        let context = self.validate_context(policy)?;
        let time_zone = self.rules.zone(&policy.zone_id).ok_or_else(|| {
            TargetError::RulesUnavailable(format!(
                "zone {} is not present in bundled rules manifest {}",
                policy.zone_id,
                self.rules.manifest().manifest_id
            ))
        })?;
        let zone = ZoneRules {
            zone_id: &policy.zone_id,
            time_zone: Some(time_zone),
        };

        let (bounds, selector_index) = match policy.period.mode {
            WindowMode::Anchored => match &request.window_selection {
                WindowSelector::AnchoredPeriod {
                    policy_version_id,
                    calendar_context_id,
                    period_index,
                } => {
                    if policy_version_id != &policy.policy_version_id
                        || calendar_context_id != &policy.calendar_context_id
                    {
                        return Err(TargetError::SelectionIdentityMismatch(
                            "explicit anchored selector identities do not match the selected version/context"
                                .to_owned(),
                        ));
                    }
                    (
                        anchored_bounds(version, *period_index, &zone, context.boundary_rule)?,
                        Some(*period_index),
                    )
                }
                WindowSelector::AnchoredContainingCutoff => {
                    let cutoff_local = zone.local_datetime(request.cutoff_utc)?;
                    let index = containing_index(version, cutoff_local.date())?;
                    (
                        anchored_bounds(version, index, &zone, context.boundary_rule)?,
                        Some(index),
                    )
                }
                WindowSelector::RollingLookback => {
                    return Err(TargetError::SelectionModeMismatch(
                        "rolling selector cannot address an anchored policy version".to_owned(),
                    ));
                }
            },
            WindowMode::Rolling => match &request.window_selection {
                WindowSelector::RollingLookback => (
                    rolling_bounds(version, request.cutoff_utc, &zone, context.boundary_rule)?,
                    None,
                ),
                WindowSelector::AnchoredContainingCutoff
                | WindowSelector::AnchoredPeriod { .. } => {
                    return Err(TargetError::SelectionModeMismatch(
                        "anchored selector cannot address a rolling policy version".to_owned(),
                    ));
                }
            },
        };

        if request.cutoff_utc < policy.effective_start {
            return Err(TargetError::NotEffectiveAtCutoff(format!(
                "cutoff {} precedes effective start {} of policy version {}",
                request.cutoff_utc, policy.effective_start, policy.policy_version_id
            )));
        }
        // The nominal period must positively overlap the version's effective
        // interval; a boundary that merely touches the period is not evidence.
        // This is validated separately from cutoff clipping so that an empty
        // evaluated slice remains allowed only at the exact start of the
        // evaluated window (cutoff at the period start or at the version
        // effective start); clipping that leaves no evidence elsewhere fails.
        let overlaps_version = bounds.nominal_end > policy.effective_start
            && policy
                .effective_end
                .is_none_or(|end| bounds.nominal_start < end);
        if !overlaps_version {
            return Err(TargetError::UnrepresentableWindow(format!(
                "selected period [{}, {}) has no overlap with the effective interval of policy version {}",
                bounds.nominal_start, bounds.nominal_end, policy.policy_version_id
            )));
        }
        let evaluated_start = bounds.nominal_start.max(policy.effective_start);
        let mut evaluated_end = bounds.nominal_end.min(request.cutoff_utc);
        if let Some(end) = policy.effective_end {
            evaluated_end = evaluated_end.min(end);
        }
        let cutoff_at_evaluated_start = request.cutoff_utc == evaluated_start;
        if evaluated_start > evaluated_end
            || (evaluated_start == evaluated_end && !cutoff_at_evaluated_start)
        {
            return Err(TargetError::UnrepresentableWindow(format!(
                "selected period [{}, {}) has no evaluable overlap with cutoff {} and the version effective interval",
                bounds.nominal_start, bounds.nominal_end, request.cutoff_utc
            )));
        }

        let partiality = partiality_for(
            version,
            bounds.nominal_start,
            bounds.nominal_end,
            request.cutoff_utc,
        );
        if policy.count_mode == CountMode::DistinctDay && policy.target > bounds.capacity {
            return Err(TargetError::UnattainableTarget(format!(
                "target {} exceeds nominal distinct-day capacity {}",
                policy.target, bounds.capacity
            )));
        }
        let buckets = build_buckets(
            &zone,
            &policy.calendar_context_id,
            evaluated_start,
            evaluated_end,
            context.boundary_rule,
        )?;

        Ok(ResolvedTargetWindow {
            policy_version_id: policy.policy_version_id.clone(),
            calendar_context_id: policy.calendar_context_id.clone(),
            rules_manifest_id: policy.rules_manifest_id.clone(),
            selector: request.window_selection.clone(),
            period_index: selector_index,
            cutoff: request.cutoff_utc,
            nominal_start: bounds.nominal_start,
            nominal_end: bounds.nominal_end,
            effective_start: policy.effective_start,
            effective_end: policy.effective_end,
            evaluated_start,
            evaluated_end,
            buckets,
            capacity: bounds.capacity,
            partiality,
        })
    }

    fn select_version(
        &self,
        request: &ResolveTargetRequest,
    ) -> Result<&ResolverPolicyVersion, TargetError> {
        match &request.policy_selector {
            PolicySelector::ExplicitVersion(id) => self.versions.get(id).ok_or_else(|| {
                TargetError::SelectionIdentityMismatch(format!(
                    "explicit policy version {id} is not registered"
                ))
            }),
            PolicySelector::VersionAtCutoff => {
                let mut effective = self.versions.values().filter(|version| {
                    let policy = &version.policy;
                    policy.effective_start <= request.cutoff_utc
                        && policy
                            .effective_end
                            .is_none_or(|end| request.cutoff_utc < end)
                });
                let first = effective.next().ok_or_else(|| {
                    TargetError::NotEffectiveAtCutoff(format!(
                        "no policy version is effective at cutoff {}",
                        request.cutoff_utc
                    ))
                })?;
                if effective.next().is_some() {
                    return Err(TargetError::InvalidWindow(
                        "more than one policy version is effective at the cutoff".to_owned(),
                    ));
                }
                Ok(first)
            }
        }
    }

    fn validate_context<'a>(
        &'a self,
        policy: &TargetPolicy,
    ) -> Result<&'a CalendarContext, TargetError> {
        let context = self
            .contexts
            .get(&policy.calendar_context_id)
            .ok_or_else(|| {
                TargetError::RulesUnavailable(format!(
                    "calendar context {} is not registered",
                    policy.calendar_context_id
                ))
            })?;
        if context.zone_id != policy.zone_id {
            return Err(TargetError::SelectionIdentityMismatch(format!(
                "policy version {} zone {} disagrees with calendar context zone {}",
                policy.policy_version_id, policy.zone_id, context.zone_id
            )));
        }
        if context.rules_manifest_id != policy.rules_manifest_id {
            return Err(TargetError::SelectionIdentityMismatch(format!(
                "policy version {} rules manifest {} disagrees with calendar context manifest {}",
                policy.policy_version_id, policy.rules_manifest_id, context.rules_manifest_id
            )));
        }
        if context.boundary_rule != BoundaryRule::EarlierUtcCandidate {
            return Err(TargetError::RulesUnavailable(format!(
                "calendar context {} binds an unsupported boundary rule",
                context.calendar_context_id
            )));
        }
        let manifest = self.rules.manifest();
        if policy.rules_manifest_id.as_str() != manifest.manifest_id {
            return Err(TargetError::RulesUnavailable(format!(
                "retained rules manifest {} is not bundled",
                policy.rules_manifest_id
            )));
        }
        Ok(context)
    }
}

struct PeriodBounds {
    nominal_start: Timestamp,
    nominal_end: Timestamp,
    capacity: u32,
}

fn anchored_bounds(
    version: &ResolverPolicyVersion,
    index: i64,
    zone: &ZoneRules<'_>,
    _rule: BoundaryRule,
) -> Result<PeriodBounds, TargetError> {
    let policy = &version.policy;
    let origin = version.anchored_origin.ok_or_else(|| {
        TargetError::InvalidWindow(format!(
            "anchored policy version {} has no anchored origin",
            policy.policy_version_id
        ))
    })?;
    validate_anchored_origin(origin)?;
    let (start_date, end_date, capacity) = match (policy.period.kind, origin) {
        (PeriodKind::Days { span }, AnchoredOrigin::Day { local_origin }) => {
            let span_i64 = i64::from(span);
            let offset_days = index.checked_mul(span_i64).ok_or_else(|| {
                TargetError::UnrepresentableWindow(
                    "period index times day span overflows".to_owned(),
                )
            })?;
            let start = local_origin
                .checked_add_signed(delta_days(offset_days)?)
                .ok_or_else(|| {
                    TargetError::UnrepresentableWindow(
                        "anchored day period start is out of range".to_owned(),
                    )
                })?;
            let end = start
                .checked_add_signed(delta_days(span_i64)?)
                .ok_or_else(|| {
                    TargetError::UnrepresentableWindow(
                        "anchored day period end is out of range".to_owned(),
                    )
                })?;
            (start, end, span)
        }
        (
            PeriodKind::Week,
            AnchoredOrigin::Week {
                local_origin,
                week_start,
            },
        ) => {
            if local_origin.weekday() != week_start {
                return Err(TargetError::InvalidWindow(format!(
                    "anchored week origin {} is not a {} boundary",
                    local_origin, week_start
                )));
            }
            let offset_days = index.checked_mul(7).ok_or_else(|| {
                TargetError::UnrepresentableWindow("week index overflows".to_owned())
            })?;
            let start = local_origin
                .checked_add_signed(delta_days(offset_days)?)
                .ok_or_else(|| {
                    TargetError::UnrepresentableWindow(
                        "anchored week period start is out of range".to_owned(),
                    )
                })?;
            let end = start.checked_add_signed(delta_days(7)?).ok_or_else(|| {
                TargetError::UnrepresentableWindow(
                    "anchored week period end is out of range".to_owned(),
                )
            })?;
            (start, end, 7)
        }
        (PeriodKind::Month, AnchoredOrigin::Month { year, month }) => {
            let months = i64::from(year)
                .checked_mul(12)
                .and_then(|value| value.checked_add(i64::from(month) - 1))
                .and_then(|value| value.checked_add(index))
                .ok_or_else(|| {
                    TargetError::UnrepresentableWindow("month index overflows".to_owned())
                })?;
            let target_year = months.div_euclid(12);
            let target_month = u32::try_from(months.rem_euclid(12) + 1).map_err(|_| {
                TargetError::UnrepresentableWindow("month index is not representable".to_owned())
            })?;
            let start = month_start(target_year, target_month)?;
            let end = next_month_start(target_year, target_month)?;
            let capacity = days_in_month(target_year, target_month)?;
            (start, end, capacity)
        }
        (PeriodKind::Year, AnchoredOrigin::Year { year }) => {
            let target_year = i64::from(year).checked_add(index).ok_or_else(|| {
                TargetError::UnrepresentableWindow("year index overflows".to_owned())
            })?;
            let target_year = i32::try_from(target_year).map_err(|_| {
                TargetError::UnrepresentableWindow("year index is not representable".to_owned())
            })?;
            let start = year_start(target_year)?;
            let end = year_start(target_year.checked_add(1).ok_or_else(|| {
                TargetError::UnrepresentableWindow("year end overflows".to_owned())
            })?)?;
            let capacity = if is_leap_year(target_year) { 366 } else { 365 };
            (start, end, capacity)
        }
        _ => {
            return Err(TargetError::InvalidWindow(format!(
                "policy version {} period kind does not match its anchored origin",
                policy.policy_version_id
            )));
        }
    };
    let nominal_start = zone.resolve_local(local_midnight(start_date)?, "anchored period start")?;
    let nominal_end = zone.resolve_local(local_midnight(end_date)?, "anchored period end")?;
    if nominal_start >= nominal_end {
        return Err(TargetError::UnrepresentableWindow(
            "anchored period bounds do not advance".to_owned(),
        ));
    }
    Ok(PeriodBounds {
        nominal_start,
        nominal_end,
        capacity,
    })
}

fn validate_anchored_origin(origin: AnchoredOrigin) -> Result<(), TargetError> {
    if let AnchoredOrigin::Month { month, .. } = origin {
        if !(1..=12).contains(&month) {
            return Err(TargetError::InvalidWindow(format!(
                "anchored month origin month {month} is outside 1..=12"
            )));
        }
    }
    Ok(())
}

fn containing_index(
    version: &ResolverPolicyVersion,
    cutoff_local_date: NaiveDate,
) -> Result<i64, TargetError> {
    let policy = &version.policy;
    let origin = version.anchored_origin.ok_or_else(|| {
        TargetError::InvalidWindow(format!(
            "anchored policy version {} has no anchored origin",
            policy.policy_version_id
        ))
    })?;
    validate_anchored_origin(origin)?;
    match (policy.period.kind, origin) {
        (PeriodKind::Days { span }, AnchoredOrigin::Day { local_origin }) => {
            let days = (cutoff_local_date - local_origin).num_days();
            Ok(days.div_euclid(i64::from(span)))
        }
        (
            PeriodKind::Week,
            AnchoredOrigin::Week {
                local_origin,
                week_start,
            },
        ) => {
            if local_origin.weekday() != week_start {
                return Err(TargetError::InvalidWindow(format!(
                    "anchored week origin {} is not a {} boundary",
                    local_origin, week_start
                )));
            }
            let days = (cutoff_local_date - local_origin).num_days();
            Ok(days.div_euclid(7))
        }
        (PeriodKind::Month, AnchoredOrigin::Month { year, month }) => {
            let origin_months = i64::from(year) * 12 + i64::from(month) - 1;
            let cutoff_months =
                i64::from(cutoff_local_date.year()) * 12 + i64::from(cutoff_local_date.month()) - 1;
            Ok(cutoff_months - origin_months)
        }
        (PeriodKind::Year, AnchoredOrigin::Year { year }) => {
            Ok(i64::from(cutoff_local_date.year()) - i64::from(year))
        }
        _ => Err(TargetError::InvalidWindow(format!(
            "policy version {} period kind does not match its anchored origin",
            policy.policy_version_id
        ))),
    }
}

fn rolling_bounds(
    version: &ResolverPolicyVersion,
    cutoff: Timestamp,
    zone: &ZoneRules<'_>,
    _rule: BoundaryRule,
) -> Result<PeriodBounds, TargetError> {
    let policy = &version.policy;
    if version.anchored_origin.is_some() {
        return Err(TargetError::InvalidWindow(format!(
            "rolling policy version {} must not carry an anchored origin",
            policy.policy_version_id
        )));
    }
    let cutoff_local = zone.local_datetime(cutoff)?;
    let start_local = match policy.period.kind {
        PeriodKind::Days { span } => cutoff_local.checked_sub_signed(delta_days(i64::from(span))?),
        PeriodKind::Week => cutoff_local.checked_sub_signed(delta_days(7)?),
        PeriodKind::Month => subtract_one_month(cutoff_local),
        PeriodKind::Year => subtract_one_year(cutoff_local),
    }
    .ok_or_else(|| {
        TargetError::UnrepresentableWindow("rolling period start is out of range".to_owned())
    })?;
    let nominal_start = zone.resolve_local(start_local, "rolling period start")?;
    let nominal_end = cutoff;
    if nominal_start >= nominal_end {
        return Err(TargetError::UnrepresentableWindow(
            "rolling period bounds do not advance".to_owned(),
        ));
    }
    let start_date = start_local.date();
    let end_date_exclusive = if cutoff_local.time() == NaiveTime::MIN {
        cutoff_local.date()
    } else {
        cutoff_local.date().succ_opt().ok_or_else(|| {
            TargetError::UnrepresentableWindow("rolling capacity end is out of range".to_owned())
        })?
    };
    let capacity = (end_date_exclusive - start_date).num_days();
    let capacity = u32::try_from(capacity).map_err(|_| {
        TargetError::UnrepresentableWindow("rolling day capacity is out of range".to_owned())
    })?;
    if capacity == 0 {
        return Err(TargetError::UnrepresentableWindow(
            "rolling window has no local date capacity".to_owned(),
        ));
    }
    Ok(PeriodBounds {
        nominal_start,
        nominal_end,
        capacity,
    })
}

fn partiality_for(
    version: &ResolverPolicyVersion,
    nominal_start: Timestamp,
    nominal_end: Timestamp,
    cutoff: Timestamp,
) -> Option<Partiality> {
    let policy = &version.policy;
    let clipped_end = policy
        .effective_end
        .is_some_and(|end| end < nominal_end.min(cutoff));
    if clipped_end {
        return Some(Partiality::VersionBoundary);
    }
    if policy.effective_start > nominal_start {
        return Some(match version.effective_start_kind {
            EffectiveStart::Adoption => Partiality::StartupPartial,
            EffectiveStart::VersionBoundary => Partiality::VersionBoundary,
        });
    }
    None
}

fn build_buckets(
    zone: &ZoneRules<'_>,
    calendar_context_id: &CalendarContextId,
    evaluated_start: Timestamp,
    evaluated_end: Timestamp,
    _rule: BoundaryRule,
) -> Result<Vec<UtcBucket>, TargetError> {
    if evaluated_start == evaluated_end {
        return Ok(Vec::new());
    }
    // The final bucket ends at the evaluated end; resolving the next local
    // midnight is only required while the window continues into a later local
    // date. This keeps the supported maximum instant
    // (9999-12-31T23:59:59.999999999Z) resolvable: its next local midnight
    // would fall in year 10000, outside the supported range.
    let evaluated_end_date = zone.local_datetime(evaluated_end)?.date();
    let mut buckets = Vec::new();
    let mut cursor = evaluated_start;
    loop {
        let local = zone.local_datetime(cursor)?;
        let date = local.date();
        let bucket_end = if evaluated_end_date == date {
            evaluated_end
        } else {
            let next_date = date.succ_opt().ok_or_else(|| {
                TargetError::UnrepresentableWindow("day bucket boundary is out of range".to_owned())
            })?;
            let next_midnight =
                zone.resolve_local(local_midnight(next_date)?, "resolved day-bucket boundary")?;
            if next_midnight <= cursor {
                return Err(TargetError::InvalidWindow(
                    "resolved day bucket does not advance".to_owned(),
                ));
            }
            next_midnight.min(evaluated_end)
        };
        buckets.push(UtcBucket {
            bucket_id: format!("{calendar_context_id}:{date}").into(),
            start: cursor,
            end: bucket_end,
        });
        if bucket_end >= evaluated_end {
            break;
        }
        cursor = bucket_end;
    }
    Ok(buckets)
}

struct ZoneRules<'a> {
    zone_id: &'a str,
    time_zone: Option<&'a tz::TimeZone>,
}

impl ZoneRules<'_> {
    fn offset_at(&self, unix_seconds: i64) -> Result<i32, TargetError> {
        match self.time_zone {
            None => Ok(0),
            Some(time_zone) => time_zone
                .find_local_time_type(unix_seconds)
                .map(|local_time_type| local_time_type.ut_offset())
                .map_err(|error| {
                    TargetError::RulesUnavailable(format!(
                        "zone {} lookup failed at {}: {error}",
                        self.zone_id, unix_seconds
                    ))
                }),
        }
    }

    fn local_datetime(&self, instant: Timestamp) -> Result<NaiveDateTime, TargetError> {
        let offset = self.offset_at(instant.timestamp())?;
        let local_seconds = instant
            .timestamp()
            .checked_add(i64::from(offset))
            .ok_or_else(|| {
                TargetError::UnrepresentableWindow(
                    "local timestamp is out of the representable range".to_owned(),
                )
            })?;
        let local = DateTime::from_timestamp(local_seconds, instant.timestamp_subsec_nanos())
            .ok_or_else(|| {
                TargetError::UnrepresentableWindow(
                    "local timestamp is out of the representable range".to_owned(),
                )
            })?
            .naive_utc();
        validate_local_timestamp(local, "resolved local timestamp")?;
        Ok(local)
    }

    fn resolve_local(&self, local: NaiveDateTime, label: &str) -> Result<Timestamp, TargetError> {
        validate_local_timestamp(local, label)?;
        let local_utc = local.and_utc();
        let local_seconds = local_utc.timestamp();
        let nanos = local_utc.timestamp_subsec_nanos();
        if self.time_zone.is_some() {
            let mut offsets = BTreeSet::new();
            let mut delta = -172_800i64;
            while delta <= 172_800 {
                offsets.insert(self.offset_at(local_seconds.saturating_add(delta))?);
                delta += 3_600;
            }
            let mut instants = BTreeSet::new();
            for offset in offsets {
                if let Some(candidate) = local_seconds.checked_sub(i64::from(offset)) {
                    if self.offset_at(candidate)? == offset {
                        instants.insert(candidate);
                    }
                }
            }
            match instants.len() {
                0 => {
                    return Err(TargetError::NonexistentLocalBoundary(format!(
                        "{label}: local wall time {local} does not exist in zone {}",
                        self.zone_id
                    )));
                }
                _ => {
                    // Ambiguous wall times resolve to the earlier UTC candidate.
                    let earliest = *instants.iter().next().expect("nonempty candidate set");
                    return instant_from_parts(earliest, nanos, label);
                }
            }
        }
        instant_from_parts(local_seconds, nanos, label)
    }
}

fn instant_from_parts(
    unix_seconds: i64,
    nanos: u32,
    label: &str,
) -> Result<Timestamp, TargetError> {
    let instant = DateTime::from_timestamp(unix_seconds, nanos).ok_or_else(|| {
        TargetError::UnrepresentableWindow(format!("{label}: instant is out of range"))
    })?;
    validate_utc_timestamp(instant, label)?;
    Ok(instant)
}

fn validate_utc_timestamp(timestamp: Timestamp, label: &str) -> Result<(), TargetError> {
    if timestamp.nanosecond() >= 1_000_000_000 {
        return Err(TargetError::InvalidType(format!(
            "{label}: leap-second encodings are not supported"
        )));
    }
    let year = timestamp.year();
    if !(1..=9999).contains(&year) {
        return Err(TargetError::UnrepresentableWindow(format!(
            "{label}: year {year} is outside the supported 0001-9999 range"
        )));
    }
    Ok(())
}

fn validate_local_timestamp(local: NaiveDateTime, label: &str) -> Result<(), TargetError> {
    if local.nanosecond() >= 1_000_000_000 {
        return Err(TargetError::InvalidType(format!(
            "{label}: leap-second encodings are not supported"
        )));
    }
    let year = local.year();
    if !(1..=9999).contains(&year) {
        return Err(TargetError::UnrepresentableWindow(format!(
            "{label}: local year {year} is outside the supported 0001-9999 range"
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
    validate_utc_timestamp(policy.effective_start, "policy effective_start")?;
    if let Some(end) = policy.effective_end {
        validate_utc_timestamp(end, "policy effective_end")?;
        if end <= policy.effective_start {
            return Err(TargetError::InvalidWindow(
                "policy effective interval must be positive".to_owned(),
            ));
        }
    }
    Ok(())
}

fn delta_days(days: i64) -> Result<TimeDelta, TargetError> {
    TimeDelta::try_days(days).ok_or_else(|| {
        TargetError::UnrepresentableWindow(
            "day offset is out of the representable range".to_owned(),
        )
    })
}

fn local_midnight(date: NaiveDate) -> Result<NaiveDateTime, TargetError> {
    date.and_hms_opt(0, 0, 0).ok_or_else(|| {
        TargetError::UnrepresentableWindow("local midnight is not representable".to_owned())
    })
}

fn month_start(year: i64, month: u32) -> Result<NaiveDate, TargetError> {
    let year = i32::try_from(year)
        .map_err(|_| TargetError::UnrepresentableWindow("month year is out of range".to_owned()))?;
    if !(1..=9999).contains(&year) {
        return Err(TargetError::UnrepresentableWindow(format!(
            "month year {year} is outside the supported 0001-9999 range"
        )));
    }
    NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(|| {
        TargetError::UnrepresentableWindow("month start is not representable".to_owned())
    })
}

fn next_month_start(year: i64, month: u32) -> Result<NaiveDate, TargetError> {
    if month == 12 {
        month_start(year + 1, 1)
    } else {
        month_start(year, month + 1)
    }
}

fn days_in_month(year: i64, month: u32) -> Result<u32, TargetError> {
    let start = month_start(year, month)?;
    let next = next_month_start(year, month)?;
    u32::try_from((next - start).num_days()).map_err(|_| {
        TargetError::UnrepresentableWindow("month capacity is out of range".to_owned())
    })
}

fn year_start(year: i32) -> Result<NaiveDate, TargetError> {
    if !(1..=9999).contains(&year) {
        return Err(TargetError::UnrepresentableWindow(format!(
            "year {year} is outside the supported 0001-9999 range"
        )));
    }
    NaiveDate::from_ymd_opt(year, 1, 1).ok_or_else(|| {
        TargetError::UnrepresentableWindow("year start is not representable".to_owned())
    })
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn subtract_one_month(local: NaiveDateTime) -> Option<NaiveDateTime> {
    let (year, month) = if local.month() == 1 {
        (local.year().checked_sub(1)?, 12)
    } else {
        (local.year(), local.month() - 1)
    };
    let day = local.day().min(days_in_month(i64::from(year), month).ok()?);
    Some(NaiveDate::from_ymd_opt(year, month, day)?.and_time(local.time()))
}

fn subtract_one_year(local: NaiveDateTime) -> Option<NaiveDateTime> {
    let year = local.year().checked_sub(1)?;
    let day = if local.month() == 2 && local.day() == 29 && !is_leap_year(year) {
        28
    } else {
        local.day()
    };
    Some(NaiveDate::from_ymd_opt(year, local.month(), day)?.and_time(local.time()))
}

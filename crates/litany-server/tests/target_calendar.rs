//! Acceptance tests for the server-owned calendar resolver (contract slice C).
//!
//! Every fixture runs against the exact committed rules payload and its real
//! manifest digest, never against host zoneinfo. Resolved windows are also fed
//! to slice B's pure evaluator where the contract fixture states counts, so the
//! UTC bucket shape and coverage are validated by the shared boundary types.

use chrono::{NaiveDate, Weekday};
use litany_core::target::{
    evaluate, CalendarContextId, CountMode, EvidenceScope, FactId, OccurrenceFact, Partiality,
    PeriodKind, PolicyVersionId, ResolvedTargetWindow, RulesManifestId, SnapshotId,
    TargetEvaluation, TargetPeriod, TargetPolicy, TargetVerdict, Timestamp, UtcInterval,
    WindowMode, WindowSelector,
};
use litany_server::target_calendar::{
    sha256_hex, AnchoredOrigin, BoundaryRule, CalendarContext, EffectiveStart, PolicySelector,
    ResolveTargetRequest, ResolverPolicyVersion, RulesBundle, TargetCalendarResolver,
    RULES_MANIFEST_JSON, RULES_PAYLOAD,
};

const MANIFEST_ID: &str = "iana-tzif-2026f-main-1";
const UTC_CONTEXT: &str = "cal-utc-1";
const DENVER_CONTEXT: &str = "cal-denver-1";
const DENVER: &str = "America/Denver";
const RESTORED_ZONES: [&str; 9] = [
    "America/Edmonton",
    "America/Inuvik",
    "America/Rainy_River",
    "America/Vancouver",
    "America/Winnipeg",
    "America/Yellowknife",
    "Canada/Central",
    "Canada/Mountain",
    "Canada/Pacific",
];

fn ts(value: &str) -> Timestamp {
    value.parse().expect("valid RFC3339 UTC timestamp")
}

fn day(value: &str) -> NaiveDate {
    value.parse().expect("valid ISO date")
}

fn context(id: &str, zone: &str) -> CalendarContext {
    CalendarContext {
        calendar_context_id: CalendarContextId::new(id),
        zone_id: zone.to_owned(),
        rules_manifest_id: RulesManifestId::new(MANIFEST_ID),
        boundary_rule: BoundaryRule::EarlierUtcCandidate,
    }
}

fn contexts() -> Vec<CalendarContext> {
    vec![
        context(UTC_CONTEXT, "UTC"),
        context(DENVER_CONTEXT, DENVER),
        CalendarContext {
            calendar_context_id: CalendarContextId::new("cal-missing-rules"),
            zone_id: "UTC".to_owned(),
            rules_manifest_id: RulesManifestId::new("iana-tzif-2019a-missing"),
            boundary_rule: BoundaryRule::EarlierUtcCandidate,
        },
    ]
}

#[allow(clippy::too_many_arguments)]
fn policy(
    id: &str,
    context_id: &str,
    zone: &str,
    mode: WindowMode,
    kind: PeriodKind,
    target: u32,
    count_mode: CountMode,
    effective_start: &str,
    effective_end: Option<&str>,
) -> TargetPolicy {
    TargetPolicy {
        policy_version_id: PolicyVersionId::new(id),
        calendar_context_id: CalendarContextId::new(context_id),
        zone_id: zone.to_owned(),
        rules_manifest_id: RulesManifestId::new(MANIFEST_ID),
        count_mode,
        target,
        period: TargetPeriod { mode, kind },
        duration_threshold_seconds: None,
        effective_start: ts(effective_start),
        effective_end: effective_end.map(ts),
    }
}

#[allow(clippy::too_many_arguments)]
fn version(
    id: &str,
    context_id: &str,
    zone: &str,
    mode: WindowMode,
    kind: PeriodKind,
    target: u32,
    effective_start: &str,
    effective_end: Option<&str>,
    origin: Option<AnchoredOrigin>,
    start_kind: EffectiveStart,
) -> ResolverPolicyVersion {
    ResolverPolicyVersion {
        policy: policy(
            id,
            context_id,
            zone,
            mode,
            kind,
            target,
            CountMode::Completion,
            effective_start,
            effective_end,
        ),
        anchored_origin: origin,
        effective_start_kind: start_kind,
    }
}

fn utc_anchored_days(
    id: &str,
    span: u32,
    target: u32,
    origin: &str,
    effective_start: &str,
) -> ResolverPolicyVersion {
    version(
        id,
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span },
        target,
        effective_start,
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day(origin),
        }),
        EffectiveStart::Adoption,
    )
}

fn utc_rolling_days(
    id: &str,
    span: u32,
    target: u32,
    effective_start: &str,
) -> ResolverPolicyVersion {
    version(
        id,
        UTC_CONTEXT,
        "UTC",
        WindowMode::Rolling,
        PeriodKind::Days { span },
        target,
        effective_start,
        None,
        None,
        EffectiveStart::Adoption,
    )
}

fn resolver(versions: Vec<ResolverPolicyVersion>) -> TargetCalendarResolver {
    TargetCalendarResolver::new(versions, contexts()).expect("resolver catalog is valid")
}

fn explicit(id: &str, context_id: &str, index: i64) -> WindowSelector {
    WindowSelector::AnchoredPeriod {
        policy_version_id: PolicyVersionId::new(id),
        calendar_context_id: CalendarContextId::new(context_id),
        period_index: index,
    }
}

fn request(id: &str, cutoff: &str, selector: WindowSelector) -> ResolveTargetRequest {
    ResolveTargetRequest {
        policy_selector: PolicySelector::ExplicitVersion(PolicyVersionId::new(id)),
        cutoff_utc: ts(cutoff),
        window_selection: selector,
    }
}

fn fact(id: &str, completed_at: &str) -> OccurrenceFact {
    OccurrenceFact {
        id: FactId::new(id),
        task_id: 1,
        completed_at: ts(completed_at),
        duration_seconds: None,
    }
}

fn evaluated(
    policy: &TargetPolicy,
    window: &ResolvedTargetWindow,
    facts: &[OccurrenceFact],
    snapshot: &str,
) -> TargetEvaluation {
    let evidence = EvidenceScope {
        snapshot_id: SnapshotId::new(snapshot),
        covered: vec![UtcInterval::new(
            window.evaluated_start,
            window.evaluated_end,
        )],
        complete_through: window.cutoff,
        gaps: Vec::new(),
    };
    evaluate(policy, window, facts, &evidence)
        .expect("the pure evaluator accepts the resolved window")
}

fn in_mode(policy: &TargetPolicy, count_mode: CountMode) -> TargetPolicy {
    let mut policy = policy.clone();
    policy.count_mode = count_mode;
    policy
}

fn assert_bounds(
    window: &ResolvedTargetWindow,
    nominal_start: &str,
    nominal_end: &str,
    evaluated_start: &str,
    evaluated_end: &str,
) {
    assert_eq!(window.nominal_start, ts(nominal_start), "nominal start");
    assert_eq!(window.nominal_end, ts(nominal_end), "nominal end");
    assert_eq!(
        window.evaluated_start,
        ts(evaluated_start),
        "evaluated start"
    );
    assert_eq!(window.evaluated_end, ts(evaluated_end), "evaluated end");
}

fn assert_buckets(window: &ResolvedTargetWindow, expected: &[(&str, &str)]) {
    let actual: Vec<(Timestamp, Timestamp)> = window
        .buckets
        .iter()
        .map(|bucket| (bucket.start, bucket.end))
        .collect();
    let expected: Vec<(Timestamp, Timestamp)> = expected
        .iter()
        .map(|(start, end)| (ts(start), ts(end)))
        .collect();
    assert_eq!(actual, expected, "bucket intervals");
}

#[test]
fn bundled_manifest_records_the_real_payload_digest() {
    // Known SHA-256 vectors prove the digest helper before it is trusted.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let bundle = RulesBundle::bundled().expect("bundled payload verifies against its manifest");
    let manifest = bundle.manifest();
    assert_eq!(manifest.manifest_id, MANIFEST_ID);
    assert_eq!(manifest.iana_release, "2026f");
    assert_eq!(manifest.payload_sha256, sha256_hex(RULES_PAYLOAD));
    assert_eq!(manifest.payload_bytes, RULES_PAYLOAD.len() as u64);
    assert_eq!(manifest.zone_count, 597);
    assert_eq!(manifest.blob_count, 344);
    assert!(bundle.has_zone(DENVER));
    assert!(bundle.has_zone("UTC"));
    for zone in RESTORED_ZONES {
        assert!(bundle.has_zone(zone), "{zone} must be bundled");
    }
    let manifest_json: serde_json::Value =
        serde_json::from_str(RULES_MANIFEST_JSON).expect("manifest is valid JSON");
    assert_eq!(
        manifest_json["excluded_zones"],
        serde_json::json!([]),
        "no zone may be excluded once all nine names are restored"
    );
    assert_eq!(
        manifest
            .dependency_versions
            .get("tz-rs")
            .map(String::as_str),
        Some("0.7.3")
    );

    // A corrupted payload fails closed instead of silently substituting rules.
    let mut corrupt = RULES_PAYLOAD.to_vec();
    let index = corrupt.len() / 2;
    corrupt[index] ^= 0xff;
    let error = RulesBundle::from_parts(&corrupt, RULES_MANIFEST_JSON)
        .expect_err("digest mismatch must fail closed");
    assert_eq!(error.literal_name(), "rules_unavailable");
}

#[test]
fn resolving_is_independent_of_the_host_timezone() {
    let resolver = resolver(vec![utc_anchored_days(
        "tz-v1",
        3,
        1,
        "2026-11-01",
        "2026-10-01T00:00:00Z",
    )]);
    let request = request(
        "tz-v1",
        "2026-11-03T12:00:00Z",
        WindowSelector::AnchoredContainingCutoff,
    );
    let before = resolver.resolve(&request).expect("baseline resolution");
    let previous = std::env::var("TZ").ok();
    std::env::set_var("TZ", "Pacific/Kiritimati");
    let after = resolver
        .resolve(&request)
        .expect("resolution under changed host TZ");
    match previous {
        Some(value) => std::env::set_var("TZ", value),
        None => std::env::remove_var("TZ"),
    }
    assert_eq!(before, after, "host timezone must not change resolution");
}

#[test]
fn version_at_cutoff_selects_the_single_effective_version() {
    let old = version(
        "vt-old",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        1,
        "2026-10-01T00:00:00Z",
        Some("2026-11-02T00:00:00Z"),
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::VersionBoundary,
    );
    let new = version(
        "vt-new",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        1,
        "2026-11-02T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::VersionBoundary,
    );
    let resolver = resolver(vec![old, new]);

    let mut request = request(
        "vt-new",
        "2026-11-02T12:00:00Z",
        WindowSelector::AnchoredContainingCutoff,
    );
    request.policy_selector = PolicySelector::VersionAtCutoff;
    let window = resolver
        .resolve(&request)
        .expect("cutoff selects the new version");
    assert_eq!(window.policy_version_id, PolicyVersionId::new("vt-new"));
    assert_bounds(
        &window,
        "2026-11-01T00:00:00Z",
        "2026-11-04T00:00:00Z",
        "2026-11-02T00:00:00Z",
        "2026-11-02T12:00:00Z",
    );
    assert_eq!(window.partiality, Some(Partiality::VersionBoundary));

    let mut before = request.clone();
    before.cutoff_utc = ts("2026-09-30T00:00:00Z");
    let error = resolver
        .resolve(&before)
        .expect_err("cutoff before every version must fail");
    assert_eq!(error.literal_name(), "not_effective_at_cutoff");

    let mut boundary = request.clone();
    boundary.cutoff_utc = ts("2026-11-02T00:00:00Z");
    let window = resolver
        .resolve(&boundary)
        .expect("exclusive old end selects the new version");
    assert_eq!(window.policy_version_id, PolicyVersionId::new("vt-new"));
}

// ---------------------------------------------------------------------------
// Fixture C: explicit anchored-period versus containing-period selection.
// ---------------------------------------------------------------------------

#[test]
fn fixture_c_anchored_previous_containing_and_rolling() {
    let c = utc_anchored_days("c-v1", 13, 6, "2026-11-01", "2026-10-01T00:00:00Z");
    let c_policy = c.policy.clone();
    let c_roll = utc_rolling_days("c-roll-v1", 13, 6, "2026-10-01T00:00:00Z");
    let c_roll_policy = c_roll.policy.clone();
    let resolver = resolver(vec![c, c_roll]);

    let negative = [
        fact("c1", "2026-11-01T10:00:00Z"),
        fact("c2", "2026-11-01T10:00:00Z"),
        fact("c3", "2026-11-03T10:00:00Z"),
        fact("c4", "2026-11-05T10:00:00Z"),
        fact("c5", "2026-11-07T10:00:00Z"),
        fact("c6", "2026-11-09T10:00:00Z"),
    ];
    let positive = [
        fact("c1", "2026-11-01T10:00:00Z"),
        fact("c2", "2026-11-02T10:00:00Z"),
        fact("c3", "2026-11-03T10:00:00Z"),
        fact("c4", "2026-11-05T10:00:00Z"),
        fact("c5", "2026-11-07T10:00:00Z"),
        fact("c6", "2026-11-09T10:00:00Z"),
    ];

    // C-previous: negative control, explicit index zero.
    let window = resolver
        .resolve(&request(
            "c-v1",
            "2026-11-14T00:00:00Z",
            explicit("c-v1", UTC_CONTEXT, 0),
        ))
        .expect("C-previous resolves");
    assert_bounds(
        &window,
        "2026-11-01T00:00:00Z",
        "2026-11-14T00:00:00Z",
        "2026-11-01T00:00:00Z",
        "2026-11-14T00:00:00Z",
    );
    assert_eq!(window.period_index, Some(0));
    assert_eq!(window.capacity, 13);
    assert_eq!(window.buckets.len(), 13);
    assert_eq!(window.partiality, None);
    let completion = evaluated(&c_policy, &window, &negative, "c-negative");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (6, Some(6))
    );
    assert!(completion.count_exact);
    assert_eq!(completion.remaining_lower_bound, 0);
    assert_eq!(completion.remaining_upper_bound, 0);
    assert_eq!(completion.verdict, TargetVerdict::Satisfied);
    let distinct = evaluated(
        &in_mode(&c_policy, CountMode::DistinctDay),
        &window,
        &negative,
        "c-negative-days",
    );
    assert_eq!((distinct.known_count, distinct.upper_count), (5, Some(5)));
    assert!(distinct.count_exact);
    assert_eq!(
        (
            distinct.remaining_lower_bound,
            distinct.remaining_upper_bound
        ),
        (1, 1)
    );
    assert_eq!(distinct.verdict, TargetVerdict::Unsatisfied);

    // C-six-dates: separately named positive control on the same period.
    let window = resolver
        .resolve(&request(
            "c-v1",
            "2026-11-14T00:00:00Z",
            explicit("c-v1", UTC_CONTEXT, 0),
        ))
        .expect("C-six-dates resolves");
    let distinct = evaluated(
        &in_mode(&c_policy, CountMode::DistinctDay),
        &window,
        &positive,
        "c-positive-days",
    );
    assert_eq!((distinct.known_count, distinct.upper_count), (6, Some(6)));
    assert!(distinct.count_exact);
    assert_eq!(distinct.verdict, TargetVerdict::Satisfied);

    // C-containing: index one starts exactly at the cutoff; valid empty slice.
    let window = resolver
        .resolve(&request(
            "c-v1",
            "2026-11-14T00:00:00Z",
            WindowSelector::AnchoredContainingCutoff,
        ))
        .expect("C-containing resolves");
    assert_bounds(
        &window,
        "2026-11-14T00:00:00Z",
        "2026-11-27T00:00:00Z",
        "2026-11-14T00:00:00Z",
        "2026-11-14T00:00:00Z",
    );
    assert_eq!(window.period_index, Some(1));
    assert_eq!(window.capacity, 13);
    assert!(window.buckets.is_empty());
    assert_eq!(window.partiality, None);
    let completion = evaluated(&c_policy, &window, &negative, "c-containing");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (0, Some(0))
    );
    assert!(completion.count_exact);
    assert_eq!(
        (
            completion.remaining_lower_bound,
            completion.remaining_upper_bound
        ),
        (6, 6)
    );
    assert_eq!(completion.verdict, TargetVerdict::NotYetSatisfied);

    // C-rolling: explicit rolling control over the same negative fact set.
    let window = resolver
        .resolve(&request(
            "c-roll-v1",
            "2026-11-14T00:00:00Z",
            WindowSelector::RollingLookback,
        ))
        .expect("C-rolling resolves");
    assert_bounds(
        &window,
        "2026-11-01T00:00:00Z",
        "2026-11-14T00:00:00Z",
        "2026-11-01T00:00:00Z",
        "2026-11-14T00:00:00Z",
    );
    assert_eq!(window.period_index, None);
    assert_eq!(window.capacity, 13);
    let completion = evaluated(&c_roll_policy, &window, &negative, "c-rolling");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (6, Some(6))
    );
    assert_eq!(completion.verdict, TargetVerdict::Satisfied);
    let distinct = evaluated(
        &in_mode(&c_roll_policy, CountMode::DistinctDay),
        &window,
        &negative,
        "c-rolling-days",
    );
    assert_eq!((distinct.known_count, distinct.upper_count), (5, Some(5)));
    assert_eq!(distinct.verdict, TargetVerdict::Unsatisfied);

    // C-selector-error: mode and identity mismatches fail before counting.
    let error = resolver
        .resolve(&request(
            "c-roll-v1",
            "2026-11-14T00:00:00Z",
            explicit("c-roll-v1", UTC_CONTEXT, 0),
        ))
        .expect_err("anchored selector on a rolling policy must fail");
    assert_eq!(error.literal_name(), "selection_mode_mismatch");
    let error = resolver
        .resolve(&request(
            "c-v1",
            "2026-11-14T00:00:00Z",
            explicit("c-v1", "wrong-calendar", 0),
        ))
        .expect_err("wrong selector context must fail");
    assert_eq!(error.literal_name(), "selection_identity_mismatch");
}

// ---------------------------------------------------------------------------
// Fixture D: explicit Monday-week selection.
// ---------------------------------------------------------------------------

#[test]
fn fixture_d_monday_week_selection() {
    let d = version(
        "d-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Week,
        4,
        "2026-10-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Week {
            local_origin: day("2026-11-02"),
            week_start: Weekday::Mon,
        }),
        EffectiveStart::Adoption,
    );
    let d_policy = d.policy.clone();
    let resolver = resolver(vec![d]);
    let facts = [
        fact("d1", "2026-11-02T12:00:00Z"),
        fact("d2", "2026-11-03T12:00:00Z"),
        fact("d3", "2026-11-04T12:00:00Z"),
        fact("d4", "2026-11-08T12:00:00Z"),
        fact("d5", "2026-11-09T00:00:00Z"),
    ];

    let window = resolver
        .resolve(&request(
            "d-v1",
            "2026-11-09T00:00:00Z",
            explicit("d-v1", UTC_CONTEXT, 0),
        ))
        .expect("D-previous resolves");
    assert_bounds(
        &window,
        "2026-11-02T00:00:00Z",
        "2026-11-09T00:00:00Z",
        "2026-11-02T00:00:00Z",
        "2026-11-09T00:00:00Z",
    );
    assert_eq!(window.period_index, Some(0));
    assert_eq!(window.capacity, 7);
    assert_eq!(window.buckets.len(), 7);
    let completion = evaluated(&d_policy, &window, &facts, "d-previous");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (4, Some(4))
    );
    assert_eq!(completion.verdict, TargetVerdict::Satisfied);
    let distinct = evaluated(
        &in_mode(&d_policy, CountMode::DistinctDay),
        &window,
        &facts,
        "d-previous-days",
    );
    assert_eq!((distinct.known_count, distinct.upper_count), (4, Some(4)));
    assert_eq!(distinct.verdict, TargetVerdict::Satisfied);

    let window = resolver
        .resolve(&request(
            "d-v1",
            "2026-11-09T00:00:00Z",
            WindowSelector::AnchoredContainingCutoff,
        ))
        .expect("D-containing resolves");
    assert_bounds(
        &window,
        "2026-11-09T00:00:00Z",
        "2026-11-16T00:00:00Z",
        "2026-11-09T00:00:00Z",
        "2026-11-09T00:00:00Z",
    );
    assert_eq!(window.period_index, Some(1));
    assert!(window.buckets.is_empty());
    let completion = evaluated(&d_policy, &window, &facts, "d-containing");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (0, Some(0))
    );
    assert_eq!(
        (
            completion.remaining_lower_bound,
            completion.remaining_upper_bound
        ),
        (4, 4)
    );
    assert_eq!(completion.verdict, TargetVerdict::NotYetSatisfied);
}

// ---------------------------------------------------------------------------
// Fixture E: rolling month/year clamping and anchored leap year.
// ---------------------------------------------------------------------------

#[test]
fn fixture_e_rolling_month_and_year_clamping() {
    let cases = [
        (
            "e-month-2026-v1",
            PeriodKind::Month,
            "2026-03-31T12:00:00Z",
            "2026-02-28T12:00:00Z",
            "2026-03-31T12:00:00Z",
            "e26-start",
            "e26-cutoff",
        ),
        (
            "e-month-leap-v1",
            PeriodKind::Month,
            "2024-03-31T12:00:00Z",
            "2024-02-29T12:00:00Z",
            "2024-03-31T12:00:00Z",
            "em-start",
            "em-cutoff",
        ),
        (
            "e-year-2025-v1",
            PeriodKind::Year,
            "2025-02-28T12:00:00Z",
            "2024-02-28T12:00:00Z",
            "2025-02-28T12:00:00Z",
            "ey25-start",
            "ey25-cutoff",
        ),
        (
            "e-year-leap-v1",
            PeriodKind::Year,
            "2024-02-29T12:00:00Z",
            "2023-02-28T12:00:00Z",
            "2024-02-29T12:00:00Z",
            "ey24-start",
            "ey24-cutoff",
        ),
    ];
    for (id, kind, cutoff, start, end, start_fact, cutoff_fact) in cases {
        let e = version(
            id,
            UTC_CONTEXT,
            "UTC",
            WindowMode::Rolling,
            kind,
            1,
            "2020-01-01T00:00:00Z",
            None,
            None,
            EffectiveStart::Adoption,
        );
        let e_policy = e.policy.clone();
        let resolver = resolver(vec![e]);
        let window = resolver
            .resolve(&request(id, cutoff, WindowSelector::RollingLookback))
            .expect("E rolling case resolves");
        assert_bounds(&window, start, end, start, end);
        let facts = [fact(start_fact, start), fact(cutoff_fact, cutoff)];
        for mode in [CountMode::Completion, CountMode::DistinctDay] {
            let evaluation = evaluated(&in_mode(&e_policy, mode), &window, &facts, id);
            assert_eq!(
                (evaluation.known_count, evaluation.upper_count),
                (1, Some(1)),
                "{id} {mode:?}"
            );
            assert!(evaluation.count_exact);
            assert_eq!(
                (
                    evaluation.remaining_lower_bound,
                    evaluation.remaining_upper_bound
                ),
                (0, 0),
                "{id} {mode:?}"
            );
            assert_eq!(
                evaluation.verdict,
                TargetVerdict::Satisfied,
                "{id} {mode:?}"
            );
        }
    }
}

#[test]
fn fixture_e_anchored_leap_year_capacity() {
    let e = version(
        "e-year-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Year,
        2,
        "2020-01-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Year { year: 2024 }),
        EffectiveStart::Adoption,
    );
    let e_policy = e.policy.clone();
    let resolver = resolver(vec![e]);
    let window = resolver
        .resolve(&request(
            "e-year-v1",
            "2025-01-01T00:00:00Z",
            explicit("e-year-v1", UTC_CONTEXT, 0),
        ))
        .expect("E-anchored-year resolves");
    assert_bounds(
        &window,
        "2024-01-01T00:00:00Z",
        "2025-01-01T00:00:00Z",
        "2024-01-01T00:00:00Z",
        "2025-01-01T00:00:00Z",
    );
    assert_eq!(window.capacity, 366);
    assert_eq!(window.buckets.len(), 366);
    let facts = [
        fact("ey-leap", "2024-02-29T12:00:00Z"),
        fact("ey-last", "2024-12-31T12:00:00Z"),
        fact("ey-end", "2025-01-01T00:00:00Z"),
    ];
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&e_policy, mode), &window, &facts, "e-year");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (2, Some(2)),
            "{mode:?}"
        );
        assert!(evaluation.count_exact);
        assert_eq!(evaluation.verdict, TargetVerdict::Satisfied);
    }
}

// ---------------------------------------------------------------------------
// Fixture F: Denver calendar-day and repeated-hour fixtures.
// ---------------------------------------------------------------------------

#[test]
fn fixture_f_denver_spring_and_fall_windows() {
    let spring = version(
        "denver-spring-v1",
        DENVER_CONTEXT,
        DENVER,
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        3,
        "2020-01-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-03-07"),
        }),
        EffectiveStart::Adoption,
    );
    let spring_policy = spring.policy.clone();
    let fall = version(
        "denver-fall-v1",
        DENVER_CONTEXT,
        DENVER,
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        3,
        "2020-01-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-10-31"),
        }),
        EffectiveStart::Adoption,
    );
    let fall_policy = fall.policy.clone();
    let resolver = resolver(vec![spring, fall]);

    let window = resolver
        .resolve(&request(
            "denver-spring-v1",
            "2026-03-10T06:00:00Z",
            explicit("denver-spring-v1", DENVER_CONTEXT, 0),
        ))
        .expect("F-spring-days resolves");
    assert_bounds(
        &window,
        "2026-03-07T07:00:00Z",
        "2026-03-10T06:00:00Z",
        "2026-03-07T07:00:00Z",
        "2026-03-10T06:00:00Z",
    );
    assert_eq!(window.capacity, 3);
    assert_buckets(
        &window,
        &[
            ("2026-03-07T07:00:00Z", "2026-03-08T07:00:00Z"),
            ("2026-03-08T07:00:00Z", "2026-03-09T06:00:00Z"),
            ("2026-03-09T06:00:00Z", "2026-03-10T06:00:00Z"),
        ],
    );
    let facts = [
        fact("fs1", "2026-03-07T12:00:00Z"),
        fact("fs2", "2026-03-08T12:00:00Z"),
        fact("fs3", "2026-03-09T12:00:00Z"),
    ];
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&spring_policy, mode), &window, &facts, "f-spring");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (3, Some(3)),
            "{mode:?}"
        );
        assert!(evaluation.count_exact);
        assert_eq!(evaluation.verdict, TargetVerdict::Satisfied);
    }

    let window = resolver
        .resolve(&request(
            "denver-fall-v1",
            "2026-11-03T07:00:00Z",
            explicit("denver-fall-v1", DENVER_CONTEXT, 0),
        ))
        .expect("F-fall-days resolves");
    assert_bounds(
        &window,
        "2026-10-31T06:00:00Z",
        "2026-11-03T07:00:00Z",
        "2026-10-31T06:00:00Z",
        "2026-11-03T07:00:00Z",
    );
    assert_eq!(window.capacity, 3);
    assert_buckets(
        &window,
        &[
            ("2026-10-31T06:00:00Z", "2026-11-01T06:00:00Z"),
            ("2026-11-01T06:00:00Z", "2026-11-02T07:00:00Z"),
            ("2026-11-02T07:00:00Z", "2026-11-03T07:00:00Z"),
        ],
    );
    let facts = [
        fact("ff1", "2026-10-31T12:00:00Z"),
        fact("ff2", "2026-11-01T07:45:00Z"),
        fact("ff3", "2026-11-01T08:45:00Z"),
        fact("ff4", "2026-11-02T12:00:00Z"),
    ];
    let completion = evaluated(&fall_policy, &window, &facts, "f-fall");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (4, Some(4))
    );
    assert_eq!(completion.verdict, TargetVerdict::Satisfied);
    let distinct = evaluated(
        &in_mode(&fall_policy, CountMode::DistinctDay),
        &window,
        &facts,
        "f-fall-days",
    );
    assert_eq!((distinct.known_count, distinct.upper_count), (3, Some(3)));
    assert_eq!(distinct.verdict, TargetVerdict::Satisfied);
}

// ---------------------------------------------------------------------------
// Fixture K: ambiguous and nonexistent rolling boundaries.
// ---------------------------------------------------------------------------

#[test]
fn fixture_k_ambiguous_and_nonexistent_boundaries() {
    let fall = version(
        "k-fall-v1",
        DENVER_CONTEXT,
        DENVER,
        WindowMode::Rolling,
        PeriodKind::Days { span: 3 },
        2,
        "2020-01-01T00:00:00Z",
        None,
        None,
        EffectiveStart::Adoption,
    );
    let fall_policy = fall.policy.clone();
    let spring = version(
        "k-spring-v1",
        DENVER_CONTEXT,
        DENVER,
        WindowMode::Rolling,
        PeriodKind::Days { span: 3 },
        2,
        "2020-01-01T00:00:00Z",
        None,
        None,
        EffectiveStart::Adoption,
    );
    let resolver = resolver(vec![fall, spring]);

    let window = resolver
        .resolve(&request(
            "k-fall-v1",
            "2026-11-04T08:30:00Z",
            WindowSelector::RollingLookback,
        ))
        .expect("K-ambiguous-start resolves to the earlier UTC candidate");
    assert_bounds(
        &window,
        "2026-11-01T07:30:00Z",
        "2026-11-04T08:30:00Z",
        "2026-11-01T07:30:00Z",
        "2026-11-04T08:30:00Z",
    );
    let facts = [
        fact("k1", "2026-11-01T07:45:00Z"),
        fact("k2", "2026-11-01T08:45:00Z"),
    ];
    let completion = evaluated(&fall_policy, &window, &facts, "k-fall");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (2, Some(2))
    );
    assert_eq!(completion.verdict, TargetVerdict::Satisfied);
    let distinct = evaluated(
        &in_mode(&fall_policy, CountMode::DistinctDay),
        &window,
        &facts,
        "k-fall-days",
    );
    assert_eq!((distinct.known_count, distinct.upper_count), (1, Some(1)));
    assert_eq!(
        (
            distinct.remaining_lower_bound,
            distinct.remaining_upper_bound
        ),
        (1, 1)
    );
    assert_eq!(distinct.verdict, TargetVerdict::Unsatisfied);

    let error = resolver
        .resolve(&request(
            "k-spring-v1",
            "2026-03-11T08:30:00Z",
            WindowSelector::RollingLookback,
        ))
        .expect_err("nonexistent derived boundary must fail");
    assert_eq!(error.literal_name(), "nonexistent_local_boundary");
}

// ---------------------------------------------------------------------------
// Fixture L: anchored calendar month/year and nominal capacity.
// ---------------------------------------------------------------------------

#[test]
fn fixture_l_anchored_month_and_year_capacity() {
    let month = version(
        "l-month-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Month,
        2,
        "2020-01-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Month {
            year: 2024,
            month: 2,
        }),
        EffectiveStart::Adoption,
    );
    let month_policy = month.policy.clone();
    let mut month_capacity = month.clone();
    month_capacity.policy.policy_version_id = PolicyVersionId::new("l-month-cap-v1");
    month_capacity.policy.count_mode = CountMode::DistinctDay;
    month_capacity.policy.target = 30;
    let year = version(
        "l-year-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Year,
        2,
        "2020-01-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Year { year: 2024 }),
        EffectiveStart::Adoption,
    );
    let year_policy = year.policy.clone();
    let resolver = resolver(vec![month, month_capacity, year]);

    let window = resolver
        .resolve(&request(
            "l-month-v1",
            "2024-03-01T00:00:00Z",
            explicit("l-month-v1", UTC_CONTEXT, 0),
        ))
        .expect("L-month resolves");
    assert_bounds(
        &window,
        "2024-02-01T00:00:00Z",
        "2024-03-01T00:00:00Z",
        "2024-02-01T00:00:00Z",
        "2024-03-01T00:00:00Z",
    );
    assert_eq!(window.capacity, 29);
    assert_eq!(window.buckets.len(), 29);
    let facts = [
        fact("lm1", "2024-02-01T00:00:00Z"),
        fact("lm2", "2024-02-29T12:00:00Z"),
        fact("lm-end", "2024-03-01T00:00:00Z"),
    ];
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&month_policy, mode), &window, &facts, "l-month");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (2, Some(2)),
            "{mode:?}"
        );
        assert_eq!(evaluation.verdict, TargetVerdict::Satisfied);
    }

    let error = resolver
        .resolve(&request(
            "l-month-cap-v1",
            "2024-03-01T00:00:00Z",
            explicit("l-month-cap-v1", UTC_CONTEXT, 0),
        ))
        .expect_err("distinct-day target above nominal capacity is unattainable");
    assert_eq!(error.literal_name(), "unattainable_target");

    let window = resolver
        .resolve(&request(
            "l-year-v1",
            "2025-01-01T00:00:00Z",
            explicit("l-year-v1", UTC_CONTEXT, 0),
        ))
        .expect("L-year resolves");
    assert_bounds(
        &window,
        "2024-01-01T00:00:00Z",
        "2025-01-01T00:00:00Z",
        "2024-01-01T00:00:00Z",
        "2025-01-01T00:00:00Z",
    );
    assert_eq!(window.capacity, 366);
    let facts = [
        fact("ly1", "2024-02-29T12:00:00Z"),
        fact("ly2", "2024-12-31T12:00:00Z"),
        fact("ly-end", "2025-01-01T00:00:00Z"),
    ];
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&year_policy, mode), &window, &facts, "l-year");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (2, Some(2)),
            "{mode:?}"
        );
        assert_eq!(evaluation.verdict, TargetVerdict::Satisfied);
    }
}

// ---------------------------------------------------------------------------
// Fixture O: startup and rolling warm-up.
// ---------------------------------------------------------------------------

#[test]
fn fixture_o_startup_and_rolling_warmup() {
    let anchored = version(
        "o-anchored-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        2,
        "2026-11-02T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::Adoption,
    );
    let anchored_policy = anchored.policy.clone();
    let rolling = version(
        "o-rolling-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Rolling,
        PeriodKind::Days { span: 3 },
        2,
        "2026-11-02T00:00:00Z",
        None,
        None,
        EffectiveStart::Adoption,
    );
    let rolling_policy = rolling.policy.clone();
    let empty_full = version(
        "o-empty-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Rolling,
        PeriodKind::Days { span: 3 },
        2,
        "2026-10-01T00:00:00Z",
        None,
        None,
        EffectiveStart::Adoption,
    );
    let empty_policy = empty_full.policy.clone();
    let resolver = resolver(vec![anchored, rolling, empty_full]);

    let window = resolver
        .resolve(&request(
            "o-anchored-v1",
            "2026-11-03T00:00:00Z",
            WindowSelector::AnchoredContainingCutoff,
        ))
        .expect("O-anchored resolves");
    assert_bounds(
        &window,
        "2026-11-01T00:00:00Z",
        "2026-11-04T00:00:00Z",
        "2026-11-02T00:00:00Z",
        "2026-11-03T00:00:00Z",
    );
    assert_eq!(window.partiality, Some(Partiality::StartupPartial));
    let one = [fact("o1", "2026-11-02T12:00:00Z")];
    let two = [
        fact("o1", "2026-11-02T12:00:00Z"),
        fact("o2", "2026-11-02T13:00:00Z"),
    ];
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&anchored_policy, mode), &window, &one, "o-one");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (1, Some(1)),
            "O-one {mode:?}"
        );
        assert!(evaluation.count_exact);
        assert_eq!(
            (
                evaluation.remaining_lower_bound,
                evaluation.remaining_upper_bound
            ),
            (0, 1),
            "O-one {mode:?}"
        );
        assert!(!evaluation.remaining_exact);
        assert_eq!(evaluation.verdict, TargetVerdict::Unknown);
    }
    let completion = evaluated(&anchored_policy, &window, &two, "o-two");
    assert_eq!(
        (completion.known_count, completion.upper_count),
        (2, Some(2))
    );
    assert_eq!(completion.verdict, TargetVerdict::Satisfied);
    let distinct = evaluated(
        &in_mode(&anchored_policy, CountMode::DistinctDay),
        &window,
        &two,
        "o-two-days",
    );
    assert_eq!((distinct.known_count, distinct.upper_count), (1, Some(1)));
    assert_eq!(
        (
            distinct.remaining_lower_bound,
            distinct.remaining_upper_bound
        ),
        (0, 1)
    );
    assert_eq!(distinct.verdict, TargetVerdict::Unknown);

    let window = resolver
        .resolve(&request(
            "o-rolling-v1",
            "2026-11-03T00:00:00Z",
            WindowSelector::RollingLookback,
        ))
        .expect("O rolling clipped resolves");
    assert_bounds(
        &window,
        "2026-10-31T00:00:00Z",
        "2026-11-03T00:00:00Z",
        "2026-11-02T00:00:00Z",
        "2026-11-03T00:00:00Z",
    );
    assert_eq!(window.partiality, Some(Partiality::StartupPartial));
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(
            &in_mode(&rolling_policy, mode),
            &window,
            &[],
            "o-empty-clipped",
        );
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (0, Some(0)),
            "O-empty-clipped {mode:?}"
        );
        assert!(evaluation.count_exact);
        assert_eq!(
            (
                evaluation.remaining_lower_bound,
                evaluation.remaining_upper_bound
            ),
            (0, 2),
            "O-empty-clipped {mode:?}"
        );
        assert!(!evaluation.remaining_exact);
        assert_eq!(evaluation.verdict, TargetVerdict::Unknown);
    }

    let window = resolver
        .resolve(&request(
            "o-empty-v1",
            "2026-11-04T00:00:00Z",
            WindowSelector::RollingLookback,
        ))
        .expect("O-empty-full resolves");
    assert_bounds(
        &window,
        "2026-11-01T00:00:00Z",
        "2026-11-04T00:00:00Z",
        "2026-11-01T00:00:00Z",
        "2026-11-04T00:00:00Z",
    );
    assert_eq!(window.partiality, None);
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&empty_policy, mode), &window, &[], "o-empty-full");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (0, Some(0)),
            "O-empty-full {mode:?}"
        );
        assert_eq!(
            (
                evaluation.remaining_lower_bound,
                evaluation.remaining_upper_bound
            ),
            (2, 2),
            "O-empty-full {mode:?}"
        );
        assert!(evaluation.remaining_exact);
        assert_eq!(evaluation.verdict, TargetVerdict::Unsatisfied);
    }
}

// ---------------------------------------------------------------------------
// Fixture P: retained historical timezone/version contexts.
// ---------------------------------------------------------------------------

#[test]
fn fixture_p_retained_historical_contexts() {
    let v1 = version(
        "p-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        2,
        "2026-10-01T00:00:00Z",
        Some("2026-11-02T00:00:00Z"),
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::VersionBoundary,
    );
    let v1_policy = v1.policy.clone();
    let v2 = version(
        "p-v2",
        DENVER_CONTEXT,
        DENVER,
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        2,
        "2026-11-02T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::VersionBoundary,
    );
    let v2_policy = v2.policy.clone();
    let roll = version(
        "p-roll-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Rolling,
        PeriodKind::Days { span: 3 },
        2,
        "2026-10-01T00:00:00Z",
        Some("2026-11-02T00:00:00Z"),
        None,
        EffectiveStart::VersionBoundary,
    );
    let roll_policy = roll.policy.clone();
    let missing = version(
        "p-missing-v1",
        "cal-missing-rules",
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        2,
        "2026-10-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::Adoption,
    );
    let mut missing = missing;
    missing.policy.rules_manifest_id = RulesManifestId::new("iana-tzif-2019a-missing");
    let resolver = resolver(vec![v1, v2, roll, missing]);
    let facts = [
        fact("p-x", "2026-11-01T12:00:00Z"),
        fact("p-y", "2026-11-02T12:00:00Z"),
    ];

    let window = resolver
        .resolve(&request(
            "p-v1",
            "2026-11-03T00:00:00Z",
            explicit("p-v1", UTC_CONTEXT, 0),
        ))
        .expect("P-v1-index0 resolves");
    assert_bounds(
        &window,
        "2026-11-01T00:00:00Z",
        "2026-11-04T00:00:00Z",
        "2026-11-01T00:00:00Z",
        "2026-11-02T00:00:00Z",
    );
    assert_eq!(window.partiality, Some(Partiality::VersionBoundary));
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&v1_policy, mode), &window, &facts, "p-v1");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (1, Some(1)),
            "P-v1 {mode:?}"
        );
        assert!(evaluation.count_exact);
        assert_eq!(
            (
                evaluation.remaining_lower_bound,
                evaluation.remaining_upper_bound
            ),
            (0, 1),
            "P-v1 {mode:?}"
        );
        assert!(!evaluation.remaining_exact);
        assert_eq!(evaluation.verdict, TargetVerdict::Unknown);
    }

    let window = resolver
        .resolve(&request(
            "p-v2",
            "2026-11-03T00:00:00Z",
            explicit("p-v2", DENVER_CONTEXT, 0),
        ))
        .expect("P-v2-index0 resolves");
    assert_bounds(
        &window,
        "2026-11-01T06:00:00Z",
        "2026-11-04T07:00:00Z",
        "2026-11-02T00:00:00Z",
        "2026-11-03T00:00:00Z",
    );
    assert_eq!(window.capacity, 3);
    assert_eq!(window.partiality, Some(Partiality::VersionBoundary));
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&v2_policy, mode), &window, &facts, "p-v2");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (1, Some(1)),
            "P-v2 {mode:?}"
        );
        assert_eq!(evaluation.verdict, TargetVerdict::Unknown);
    }

    let window = resolver
        .resolve(&request(
            "p-roll-v1",
            "2026-11-02T00:00:00Z",
            WindowSelector::RollingLookback,
        ))
        .expect("P-v1-historical-rolling resolves");
    assert_bounds(
        &window,
        "2026-10-30T00:00:00Z",
        "2026-11-02T00:00:00Z",
        "2026-10-30T00:00:00Z",
        "2026-11-02T00:00:00Z",
    );
    assert_eq!(window.partiality, None);
    for mode in [CountMode::Completion, CountMode::DistinctDay] {
        let evaluation = evaluated(&in_mode(&roll_policy, mode), &window, &facts, "p-roll");
        assert_eq!(
            (evaluation.known_count, evaluation.upper_count),
            (1, Some(1)),
            "P-roll {mode:?}"
        );
        assert_eq!(
            (
                evaluation.remaining_lower_bound,
                evaluation.remaining_upper_bound
            ),
            (1, 1),
            "P-roll {mode:?}"
        );
        assert_eq!(evaluation.verdict, TargetVerdict::Unsatisfied);
    }

    let error = resolver
        .resolve(&request(
            "p-missing-v1",
            "2026-11-03T00:00:00Z",
            explicit("p-missing-v1", "cal-missing-rules", 0),
        ))
        .expect_err("missing retained rules manifest must fail closed");
    assert_eq!(error.literal_name(), "rules_unavailable");
}

// ---------------------------------------------------------------------------
// Fixture Q: numeric, identity and representability errors.
// ---------------------------------------------------------------------------

#[test]
fn fixture_q_range_and_selector_errors() {
    let zero_target = utc_anchored_days("q-target0", 1, 0, "2026-11-01", "2026-10-01T00:00:00Z");
    let zero_span = utc_anchored_days("q-span0", 0, 1, "2026-11-01", "2026-10-01T00:00:00Z");
    let rolling = utc_rolling_days("q-roll-v1", 3, 1, "2026-10-01T00:00:00Z");
    let anchored = utc_anchored_days("q-anchor-v1", 3, 1, "2026-11-01", "2026-10-01T00:00:00Z");
    let resolver = resolver(vec![zero_target, zero_span, rolling, anchored]);

    let error = resolver
        .resolve(&request(
            "q-target0",
            "2026-11-02T00:00:00Z",
            explicit("q-target0", UTC_CONTEXT, 0),
        ))
        .expect_err("zero target must fail");
    assert_eq!(error.literal_name(), "invalid_range");
    let error = resolver
        .resolve(&request(
            "q-span0",
            "2026-11-02T00:00:00Z",
            explicit("q-span0", UTC_CONTEXT, 0),
        ))
        .expect_err("zero span must fail");
    assert_eq!(error.literal_name(), "invalid_range");

    let error = resolver
        .resolve(&request(
            "q-roll-v1",
            "2026-11-04T00:00:00Z",
            explicit("q-roll-v1", UTC_CONTEXT, 0),
        ))
        .expect_err("anchored selector on a rolling policy must fail");
    assert_eq!(error.literal_name(), "selection_mode_mismatch");
    let error = resolver
        .resolve(&request(
            "q-anchor-v1",
            "2026-11-04T00:00:00Z",
            explicit("q-anchor-v1", "wrong-calendar", 0),
        ))
        .expect_err("selector identity mismatch must fail");
    assert_eq!(error.literal_name(), "selection_identity_mismatch");
}

#[test]
fn fixture_q_representability_and_capacity() {
    let underflow = utc_rolling_days("q-underflow-v1", 1, 1, "2026-10-01T00:00:00Z");
    let overflow = utc_anchored_days("q-overflow-v1", 1, 1, "9999-12-31", "2026-10-01T00:00:00Z");
    let mut capacity = version(
        "q-cap-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        4,
        "2026-10-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::Adoption,
    );
    capacity.policy.count_mode = CountMode::DistinctDay;
    let mut capacity_policy = capacity.clone();
    capacity_policy.policy.policy_version_id = PolicyVersionId::new("q-cap2-v1");
    capacity_policy.policy.target = 2;
    let span_overflow = version(
        "q-span-overflow-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: u32::MAX },
        1,
        "2026-10-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::Adoption,
    );
    let resolver = resolver(vec![
        underflow,
        overflow,
        capacity,
        capacity_policy,
        span_overflow,
    ]);

    let error = resolver
        .resolve(&request(
            "q-underflow-v1",
            "0001-01-01T00:00:00Z",
            WindowSelector::RollingLookback,
        ))
        .expect_err("start before year 1 must be unrepresentable");
    assert_eq!(error.literal_name(), "unrepresentable_window");

    let error = resolver
        .resolve(&request(
            "q-overflow-v1",
            "9999-12-31T12:00:00Z",
            explicit("q-overflow-v1", UTC_CONTEXT, 0),
        ))
        .expect_err("end in year 10000 must be unrepresentable");
    assert_eq!(error.literal_name(), "unrepresentable_window");

    let error = resolver
        .resolve(&request(
            "q-span-overflow-v1",
            "2026-11-04T00:00:00Z",
            explicit("q-span-overflow-v1", UTC_CONTEXT, i64::MAX),
        ))
        .expect_err("index times span overflow must fail closed");
    assert_eq!(error.literal_name(), "unrepresentable_window");

    let error = resolver
        .resolve(&request(
            "q-cap-v1",
            "2026-11-04T00:00:00Z",
            explicit("q-cap-v1", UTC_CONTEXT, 0),
        ))
        .expect_err("distinct-day target above capacity is unattainable");
    assert_eq!(error.literal_name(), "unattainable_target");

    let window = resolver
        .resolve(&request(
            "q-cap2-v1",
            "2026-11-02T12:00:00Z",
            explicit("q-cap2-v1", UTC_CONTEXT, 0),
        ))
        .expect("partial feasible target resolves");
    assert_bounds(
        &window,
        "2026-11-01T00:00:00Z",
        "2026-11-04T00:00:00Z",
        "2026-11-01T00:00:00Z",
        "2026-11-02T12:00:00Z",
    );
    let policy = policy(
        "q-cap2-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        2,
        CountMode::DistinctDay,
        "2026-10-01T00:00:00Z",
        None,
    );
    let evaluation = evaluated(
        &policy,
        &window,
        &[fact("q-cap-known", "2026-11-01T12:00:00Z")],
        "q-cap2",
    );
    assert_eq!(
        (evaluation.known_count, evaluation.upper_count),
        (1, Some(1))
    );
    assert!(evaluation.count_exact);
    assert_eq!(
        (
            evaluation.remaining_lower_bound,
            evaluation.remaining_upper_bound
        ),
        (1, 1)
    );
    assert_eq!(evaluation.verdict, TargetVerdict::NotYetSatisfied);
}

// ---------------------------------------------------------------------------
// Review regressions: version overlap, upper supported instant, month origins.
// ---------------------------------------------------------------------------

#[test]
fn review_no_overlap_boundaries_and_allowed_empty_slice() {
    // Version effective from Nov 4 with a 3-day anchored origin Nov 1.
    let adoption = utc_anchored_days(
        "r-overlap-adopt-v1",
        3,
        1,
        "2026-11-01",
        "2026-11-04T00:00:00Z",
    );
    // Historical version whose exclusive end is exactly the origin midnight.
    let historical = version(
        "r-overlap-hist-v1",
        UTC_CONTEXT,
        "UTC",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        1,
        "2026-10-01T00:00:00Z",
        Some("2026-11-01T00:00:00Z"),
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-11-01"),
        }),
        EffectiveStart::VersionBoundary,
    );
    let resolver = resolver(vec![adoption, historical]);

    // Nominal [Nov 1, Nov 4) ends exactly at the version start: no overlap.
    let error = resolver
        .resolve(&request(
            "r-overlap-adopt-v1",
            "2026-11-05T00:00:00Z",
            explicit("r-overlap-adopt-v1", UTC_CONTEXT, 0),
        ))
        .expect_err("a period that only touches the version start must fail");
    assert_eq!(error.literal_name(), "unrepresentable_window");

    // Nominal [Nov 1, Nov 4) starts exactly at the version's exclusive end.
    let error = resolver
        .resolve(&request(
            "r-overlap-hist-v1",
            "2026-11-05T00:00:00Z",
            explicit("r-overlap-hist-v1", UTC_CONTEXT, 0),
        ))
        .expect_err("a period that only touches the version end must fail");
    assert_eq!(error.literal_name(), "unrepresentable_window");

    // Index 1 [Nov 4, Nov 7) contains the cutoff at its exact start; that
    // otherwise-valid period keeps the allowed empty evaluated slice.
    let window = resolver
        .resolve(&request(
            "r-overlap-adopt-v1",
            "2026-11-04T00:00:00Z",
            explicit("r-overlap-adopt-v1", UTC_CONTEXT, 1),
        ))
        .expect("cutoff at an otherwise valid period start resolves");
    assert_bounds(
        &window,
        "2026-11-04T00:00:00Z",
        "2026-11-07T00:00:00Z",
        "2026-11-04T00:00:00Z",
        "2026-11-04T00:00:00Z",
    );
    assert_eq!(window.capacity, 3);
    assert!(window.buckets.is_empty());
    assert_eq!(window.partiality, None);
}

#[test]
fn review_upper_supported_instant_resolves() {
    let rolling = utc_rolling_days("r-max-v1", 1, 1, "2020-01-01T00:00:00Z");
    let rolling_policy = rolling.policy.clone();
    let resolver = resolver(vec![rolling]);

    let window = resolver
        .resolve(&request(
            "r-max-v1",
            "9999-12-31T23:59:59.999999999Z",
            WindowSelector::RollingLookback,
        ))
        .expect("the declared upper supported instant resolves");
    assert_bounds(
        &window,
        "9999-12-30T23:59:59.999999999Z",
        "9999-12-31T23:59:59.999999999Z",
        "9999-12-30T23:59:59.999999999Z",
        "9999-12-31T23:59:59.999999999Z",
    );
    assert_eq!(window.capacity, 2);
    assert_eq!(window.partiality, None);
    assert_eq!(window.buckets.len(), 2);
    assert_eq!(
        window.buckets[0].start,
        ts("9999-12-30T23:59:59.999999999Z")
    );
    assert_eq!(window.buckets[0].end, ts("9999-12-31T00:00:00Z"));
    assert_eq!(window.buckets[1].start, ts("9999-12-31T00:00:00Z"));
    assert_eq!(window.buckets[1].end, ts("9999-12-31T23:59:59.999999999Z"));

    let evaluation = evaluated(&rolling_policy, &window, &[], "r-max");
    assert_eq!(
        (evaluation.known_count, evaluation.upper_count),
        (0, Some(0))
    );
    assert!(evaluation.count_exact);
    assert_eq!(
        (
            evaluation.remaining_lower_bound,
            evaluation.remaining_upper_bound
        ),
        (1, 1)
    );
    assert_eq!(evaluation.verdict, TargetVerdict::Unsatisfied);
}

#[test]
fn review_invalid_month_origin_is_rejected() {
    fn month_version(id: &str, month: u32) -> ResolverPolicyVersion {
        version(
            id,
            UTC_CONTEXT,
            "UTC",
            WindowMode::Anchored,
            PeriodKind::Month,
            1,
            "2020-01-01T00:00:00Z",
            None,
            Some(AnchoredOrigin::Month { year: 2024, month }),
            EffectiveStart::Adoption,
        )
    }
    let resolver = resolver(vec![
        month_version("r-month0-v1", 0),
        month_version("r-month13-v1", 13),
    ]);

    for (id, selector) in [
        ("r-month0-v1", explicit("r-month0-v1", UTC_CONTEXT, 0)),
        ("r-month13-v1", explicit("r-month13-v1", UTC_CONTEXT, 0)),
    ] {
        let error = resolver
            .resolve(&request(id, "2024-03-01T00:00:00Z", selector))
            .expect_err("an invalid anchored month origin must fail");
        assert_eq!(error.literal_name(), "invalid_window", "{id}");
    }

    let error = resolver
        .resolve(&request(
            "r-month0-v1",
            "2024-02-15T00:00:00Z",
            WindowSelector::AnchoredContainingCutoff,
        ))
        .expect_err("containing selection must reject the invalid month origin too");
    assert_eq!(error.literal_name(), "invalid_window");
}

#[test]
fn review_restored_zones_resolve_real_local_boundaries() {
    // Every formerly excluded name resolves the 2026-03-08 spring-forward day
    // against the committed payload. The local midnight before the transition
    // uses standard time and the next local midnight uses the permanent offset,
    // so each named local day is a real 23-hour UTC window.
    let cases: [(&str, &str, &str, &str); 9] = [
        (
            "America/Vancouver",
            "cal-vancouver",
            "2026-03-08T08:00:00Z",
            "2026-03-09T07:00:00Z",
        ),
        (
            "Canada/Pacific",
            "cal-canada-pacific",
            "2026-03-08T08:00:00Z",
            "2026-03-09T07:00:00Z",
        ),
        (
            "America/Edmonton",
            "cal-edmonton",
            "2026-03-08T07:00:00Z",
            "2026-03-09T06:00:00Z",
        ),
        (
            "America/Inuvik",
            "cal-inuvik",
            "2026-03-08T07:00:00Z",
            "2026-03-09T06:00:00Z",
        ),
        (
            "America/Yellowknife",
            "cal-yellowknife",
            "2026-03-08T07:00:00Z",
            "2026-03-09T06:00:00Z",
        ),
        (
            "Canada/Mountain",
            "cal-canada-mountain",
            "2026-03-08T07:00:00Z",
            "2026-03-09T06:00:00Z",
        ),
        (
            "America/Winnipeg",
            "cal-winnipeg",
            "2026-03-08T06:00:00Z",
            "2026-03-09T05:00:00Z",
        ),
        (
            "America/Rainy_River",
            "cal-rainy-river",
            "2026-03-08T06:00:00Z",
            "2026-03-09T05:00:00Z",
        ),
        (
            "Canada/Central",
            "cal-canada-central",
            "2026-03-08T06:00:00Z",
            "2026-03-09T05:00:00Z",
        ),
    ];
    let mut versions = Vec::new();
    let mut contexts = Vec::new();
    for (zone, context_id, _, _) in cases {
        let version_id = format!("restored-{context_id}");
        versions.push(version(
            &version_id,
            context_id,
            zone,
            WindowMode::Anchored,
            PeriodKind::Days { span: 1 },
            1,
            "2020-01-01T00:00:00Z",
            None,
            Some(AnchoredOrigin::Day {
                local_origin: day("2026-03-08"),
            }),
            EffectiveStart::Adoption,
        ));
        contexts.push(context(context_id, zone));
    }
    let resolver =
        TargetCalendarResolver::new(versions, contexts).expect("resolver catalog is valid");

    for (zone, context_id, start, end) in cases {
        let version_id = format!("restored-{context_id}");
        let window = resolver
            .resolve(&request(
                &version_id,
                "2026-03-10T00:00:00Z",
                explicit(&version_id, context_id, 0),
            ))
            .unwrap_or_else(|error| panic!("{zone} must resolve: {error:?}"));
        assert_bounds(&window, start, end, start, end);
        assert_eq!(window.capacity, 1, "{zone}");
        assert_buckets(&window, &[(start, end)]);
    }
}

#[test]
fn review_unknown_zone_fails_closed() {
    let unknown = version(
        "r-unknown-v1",
        "cal-unknown",
        "America/Not_A_Zone",
        WindowMode::Anchored,
        PeriodKind::Days { span: 1 },
        1,
        "2020-01-01T00:00:00Z",
        None,
        Some(AnchoredOrigin::Day {
            local_origin: day("2026-03-08"),
        }),
        EffectiveStart::Adoption,
    );
    let resolver = TargetCalendarResolver::new(
        vec![unknown],
        vec![context("cal-unknown", "America/Not_A_Zone")],
    )
    .expect("resolver catalog is valid");

    let error = resolver
        .resolve(&request(
            "r-unknown-v1",
            "2026-03-10T00:00:00Z",
            explicit("r-unknown-v1", "cal-unknown", 0),
        ))
        .expect_err("a zone absent from the bundled payload must fail closed");
    assert_eq!(error.literal_name(), "rules_unavailable");
}

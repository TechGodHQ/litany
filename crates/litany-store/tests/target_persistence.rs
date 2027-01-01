//! Slice D acceptance: immutable target-policy versions, occurrence duration
//! evidence and qualification-evidence persistence.
//!
//! Every fixture here is synthetic. The R fixtures follow
//! `docs/flexible-targets.md` section 5 (R-reopen, R-late-fact,
//! R-duration-legacy, R-attribution) against an isolated SQLite file or an
//! in-memory database; no live task data is read or written.

use std::path::Path;

use chrono::{NaiveDate, NaiveDateTime};
use litany_core::target::{
    evaluate, CalendarContextId, CountMode, PeriodKind, PolicyVersionId, ResolvedTargetWindow,
    RulesManifestId, TargetPolicy, TargetVerdict, Timestamp, UtcBucket, WindowMode, WindowSelector,
};
use litany_core::{streak, AdvanceMode, Recurrence, Task};
use litany_store::{EvidenceScopeRecord, Store, StoreError, StoredTargetPolicy};
use rusqlite::Connection;

const BASE: &str = "2026-10-01T00:00:00Z";

fn ts(value: &str) -> Timestamp {
    value.parse::<Timestamp>().expect("valid UTC timestamp")
}

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
}

fn midnight(value: NaiveDate) -> Timestamp {
    value
        .and_hms_opt(0, 0, 0)
        .expect("valid midnight")
        .and_utc()
}

fn time(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> NaiveDateTime {
    date(year, month, day)
        .and_hms_opt(hour, minute, 0)
        .expect("valid time")
}

fn task_input(due: Option<NaiveDate>) -> Task {
    Task {
        id: 0,
        name: "synthetic".into(),
        due,
        recurrence: None,
        anchor: date(2026, 11, 1),
        collapse: false,
        advance: AdvanceMode::Anchor,
        created_at: time(2026, 11, 1, 0, 0),
        archived: false,
    }
}

fn stored_policy(
    version: &str,
    count_mode: CountMode,
    target: u32,
    period_kind: PeriodKind,
    threshold: Option<u32>,
) -> StoredTargetPolicy {
    StoredTargetPolicy {
        policy_id: "policy-r".to_owned(),
        policy_version_id: PolicyVersionId::from(version),
        calendar_context_id: CalendarContextId::from("cal-utc-1"),
        zone_id: "UTC".to_owned(),
        rules_manifest_id: RulesManifestId::from("utc-rules-1"),
        window_mode: WindowMode::Anchored,
        period_kind,
        period_anchor: Some(ts("2026-11-01T00:00:00Z")),
        week_start: None,
        count_mode,
        target,
        duration_threshold_seconds: threshold,
        effective_start: ts(BASE),
        effective_end: None,
        created_at: time(2026, 12, 1, 0, 0),
    }
}

fn evidence_scope(
    scope_id: &str,
    policy: &StoredTargetPolicy,
    complete_through: &str,
) -> EvidenceScopeRecord {
    EvidenceScopeRecord {
        scope_id: scope_id.to_owned(),
        policy_version_id: policy.policy_version_id.clone(),
        calendar_context_id: policy.calendar_context_id.clone(),
        covered: Vec::new(),
        complete_through: ts(complete_through),
        gaps: Vec::new(),
        created_at: time(2026, 12, 1, 0, 0),
    }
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
        partiality: None,
    }
}

fn explicit_selector(policy: &TargetPolicy, index: i64) -> WindowSelector {
    WindowSelector::AnchoredPeriod {
        policy_version_id: policy.policy_version_id.clone(),
        calendar_context_id: policy.calendar_context_id.clone(),
        period_index: index,
    }
}

fn with_count_mode(policy: &TargetPolicy, count_mode: CountMode) -> TargetPolicy {
    let mut variant = policy.clone();
    variant.count_mode = count_mode;
    variant
}

fn month_window(policy: &TargetPolicy) -> ResolvedTargetWindow {
    window(
        policy,
        WindowSelector::AnchoredContainingCutoff,
        None,
        "2026-11-03T00:00:00Z",
        "2026-11-01T00:00:00Z",
        "2026-11-04T00:00:00Z",
    )
}

/// Build the exact legacy v2 database shape used by `R-reopen`: schema v0 plus
/// the v2 migration, one task and two occurrences without a duration column.
fn create_v2_fixture(path: &Path) {
    let connection = Connection::open(path).expect("open legacy database");
    connection
        .execute_batch(include_str!("../src/schema.sql"))
        .expect("apply v0 schema");
    connection
        .execute_batch(include_str!("../src/migration_v2.sql"))
        .expect("apply v2 migration");
    connection
        .pragma_update(None, "user_version", 2)
        .expect("mark database as v2");
    connection
        .execute(
            "INSERT INTO tasks (id, name, due, recurrence_json, anchor, collapse, advance_mode, created_at, archived) VALUES (1, 'legacy reopen', '2026-11-01', NULL, '2026-11-01', 0, 'anchor', '2026-11-01T00:00:00', 0)",
            [],
        )
        .expect("insert legacy task");
    connection
        .execute(
            "INSERT INTO occurrences (id, task_id, due_date, completed_at) VALUES (1, 1, '2026-11-01', '2026-11-01T10:00:00'), (2, 1, '2026-11-02', '2026-11-02T11:00:00')",
            [],
        )
        .expect("insert legacy occurrences");
}

/// Raw ordered dump of task and occurrence rows, including the added duration
/// column. Used to prove a read-only evaluation mutates no state.
fn raw_dump(path: &Path) -> String {
    let connection = Connection::open(path).expect("open dump connection");
    let mut dump = String::new();
    let mut statement = connection
        .prepare("SELECT id, name, due, recurrence_json, anchor, collapse, advance_mode, created_at, archived FROM tasks ORDER BY id")
        .expect("prepare task dump");
    let mut rows = statement.query([]).expect("query task dump");
    while let Some(row) = rows.next().expect("read task row") {
        dump.push_str(&format!(
            "task|{}|{}|{:?}|{:?}|{}|{}|{}|{}|{}\n",
            row.get::<_, i64>(0).unwrap(),
            row.get::<_, String>(1).unwrap(),
            row.get::<_, Option<String>>(2).unwrap(),
            row.get::<_, Option<String>>(3).unwrap(),
            row.get::<_, String>(4).unwrap(),
            row.get::<_, i64>(5).unwrap(),
            row.get::<_, String>(6).unwrap(),
            row.get::<_, String>(7).unwrap(),
            row.get::<_, i64>(8).unwrap(),
        ));
    }
    drop(rows);
    drop(statement);
    let mut statement = connection
        .prepare("SELECT id, task_id, due_date, completed_at, duration_seconds FROM occurrences ORDER BY id")
        .expect("prepare occurrence dump");
    let mut rows = statement.query([]).expect("query occurrence dump");
    while let Some(row) = rows.next().expect("read occurrence row") {
        dump.push_str(&format!(
            "occurrence|{}|{}|{}|{}|{:?}\n",
            row.get::<_, i64>(0).unwrap(),
            row.get::<_, i64>(1).unwrap(),
            row.get::<_, String>(2).unwrap(),
            row.get::<_, String>(3).unwrap(),
            row.get::<_, Option<i64>>(4).unwrap(),
        ));
    }
    dump
}

fn user_version(path: &Path) -> u32 {
    Connection::open(path)
        .expect("open version probe")
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read user_version")
}

#[test]
fn r_reopen_upgrade_preserves_legacy_rows_and_reproduces_evaluation() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("litany-v2.db");
    create_v2_fixture(&path);
    assert_eq!(user_version(&path), 2);

    let mut store = Store::open(&path).expect("upgrade legacy database");
    assert_eq!(user_version(&path), 3);

    let legacy = store
        .occurrences_with_evidence(1)
        .expect("read upgraded occurrences");
    assert_eq!(legacy.len(), 2);
    assert_eq!(legacy[0].occurrence.id, 1);
    assert_eq!(legacy[0].occurrence.due_date, date(2026, 11, 1));
    assert_eq!(legacy[0].occurrence.completed_at, time(2026, 11, 1, 10, 0));
    assert_eq!(legacy[0].duration_seconds, None);
    assert_eq!(legacy[1].occurrence.id, 2);
    assert_eq!(legacy[1].occurrence.due_date, date(2026, 11, 2));
    assert_eq!(legacy[1].occurrence.completed_at, time(2026, 11, 2, 11, 0));
    assert_eq!(legacy[1].duration_seconds, None);
    let task = store.get_task(1).expect("read task").expect("task exists");
    assert_eq!(task.name, "legacy reopen");
    assert_eq!(task.due, Some(date(2026, 11, 1)));

    let record = stored_policy(
        "r-v1",
        CountMode::Completion,
        3,
        PeriodKind::Days { span: 3 },
        None,
    );
    store
        .create_target_policy_version(&record)
        .expect("insert policy version");
    store
        .create_evidence_scope(&evidence_scope("scope-r", &record, "2026-11-03T00:00:00Z"))
        .expect("insert evidence scope");
    let loaded = store
        .target_policy_version(&PolicyVersionId::from("r-v1"))
        .expect("read policy version")
        .expect("policy version exists");
    assert_eq!(loaded, record);
    assert_eq!(
        store.target_policy_versions(Some("policy-r")).unwrap(),
        vec![record.clone()]
    );

    let snapshot = store
        .read_target_snapshot("scope-r")
        .expect("read snapshot")
        .expect("snapshot exists");
    assert_eq!(snapshot.facts.len(), 2);
    assert_eq!(snapshot.facts[0].completed_at, ts("2026-11-01T10:00:00Z"));
    assert_eq!(snapshot.facts[0].duration_seconds, None);
    assert_eq!(snapshot.facts[0].task_id, 1);

    let policy = loaded.target_policy();
    let window = month_window(&policy);
    let rows_before = raw_dump(&path);
    let completion =
        evaluate(&policy, &window, &snapshot.facts, &snapshot.evidence).expect("evaluate reopen");
    assert_eq!(completion.known_count, 2);
    assert_eq!(completion.upper_count, Some(2));
    assert!(completion.count_exact);
    assert_eq!(completion.remaining_lower_bound, 1);
    assert_eq!(completion.remaining_upper_bound, 1);
    assert!(completion.remaining_exact);
    assert_eq!(completion.verdict, TargetVerdict::NotYetSatisfied);

    let days_policy = with_count_mode(&policy, CountMode::DistinctDay);
    let days = evaluate(&days_policy, &window, &snapshot.facts, &snapshot.evidence)
        .expect("evaluate distinct-day reopen");
    assert_eq!(days.known_count, 2);
    assert_eq!(days.upper_count, Some(2));
    assert_eq!(days.remaining_lower_bound, 1);
    assert_eq!(days.remaining_upper_bound, 1);
    assert_eq!(days.verdict, TargetVerdict::NotYetSatisfied);

    drop(store);
    let reopened = Store::open(&path).expect("reopen migrated database");
    assert_eq!(user_version(&path), 3);
    let reopened_snapshot = reopened
        .read_target_snapshot("scope-r")
        .expect("read reopened snapshot")
        .expect("snapshot exists");
    assert_eq!(reopened_snapshot.snapshot_id, snapshot.snapshot_id);
    assert_eq!(reopened_snapshot.facts, snapshot.facts);
    let repeated = evaluate(
        &policy,
        &window,
        &reopened_snapshot.facts,
        &reopened_snapshot.evidence,
    )
    .expect("evaluate reopened snapshot");
    assert_eq!(repeated, completion);
    let rows_after = raw_dump(&path);
    assert_eq!(rows_before, rows_after, "evaluation must not mutate rows");
}

#[test]
fn r_late_fact_changes_snapshot_identity_and_preserves_mode_difference() {
    let mut store = Store::open_in_memory().expect("open store");
    let first_task = store
        .create_task(&task_input(Some(date(2026, 11, 1))))
        .expect("create first task");
    let second_task = store
        .create_task(&task_input(Some(date(2026, 11, 2))))
        .expect("create second task");
    store
        .record_occurrence(first_task.id, date(2026, 11, 1), time(2026, 11, 1, 10, 0))
        .expect("record r1");
    store
        .record_occurrence(second_task.id, date(2026, 11, 2), time(2026, 11, 2, 11, 0))
        .expect("record r2");

    let record = stored_policy(
        "r-v1",
        CountMode::Completion,
        3,
        PeriodKind::Days { span: 3 },
        None,
    );
    store
        .create_target_policy_version(&record)
        .expect("insert policy version");
    store
        .create_evidence_scope(&evidence_scope("scope-r", &record, "2026-11-03T00:00:00Z"))
        .expect("insert evidence scope");

    let before = store
        .read_target_snapshot("scope-r")
        .expect("read snapshot before")
        .expect("snapshot before exists");
    assert_eq!(before.facts.len(), 2);
    let policy = record.target_policy();
    let window = month_window(&policy);
    let completion_before =
        evaluate(&policy, &window, &before.facts, &before.evidence).expect("evaluate before");
    assert_eq!(completion_before.known_count, 2);
    assert_eq!(completion_before.verdict, TargetVerdict::NotYetSatisfied);

    // Backdated distinct fact at Nov 2 12:00Z in a new snapshot.
    store
        .record_occurrence(second_task.id, date(2026, 11, 2), time(2026, 11, 2, 12, 0))
        .expect("record r3");

    let after = store
        .read_target_snapshot("scope-r")
        .expect("read snapshot after")
        .expect("snapshot after exists");
    assert_eq!(after.facts.len(), 3);
    assert_ne!(
        after.snapshot_id, before.snapshot_id,
        "a new backdated fact must change the snapshot identity"
    );

    let completion_after =
        evaluate(&policy, &window, &after.facts, &after.evidence).expect("evaluate after");
    assert_eq!(completion_after.known_count, 3);
    assert_eq!(completion_after.upper_count, Some(3));
    assert!(completion_after.count_exact);
    assert_eq!(completion_after.remaining_lower_bound, 0);
    assert_eq!(completion_after.remaining_upper_bound, 0);
    assert_eq!(completion_after.verdict, TargetVerdict::Satisfied);

    let days_policy = with_count_mode(&policy, CountMode::DistinctDay);
    let days_after = evaluate(&days_policy, &window, &after.facts, &after.evidence)
        .expect("evaluate days after");
    assert_eq!(
        days_after.known_count, 2,
        "r2 and r3 share the Nov 2 bucket"
    );
    assert_eq!(days_after.upper_count, Some(2));
    assert_eq!(days_after.remaining_lower_bound, 1);
    assert_eq!(days_after.remaining_upper_bound, 1);
    assert_eq!(days_after.verdict, TargetVerdict::NotYetSatisfied);
}

#[test]
fn r_duration_legacy_absent_duration_stays_unknown() {
    let mut store = Store::open_in_memory().expect("open store");
    let first_task = store
        .create_task(&task_input(Some(date(2026, 11, 1))))
        .expect("create first task");
    let second_task = store
        .create_task(&task_input(Some(date(2026, 11, 2))))
        .expect("create second task");
    store
        .record_occurrence(first_task.id, date(2026, 11, 1), time(2026, 11, 1, 10, 0))
        .expect("record r1");
    store
        .record_occurrence(second_task.id, date(2026, 11, 2), time(2026, 11, 2, 11, 0))
        .expect("record r2");

    let record = stored_policy(
        "r-duration-v1",
        CountMode::Completion,
        3,
        PeriodKind::Days { span: 3 },
        Some(600),
    );
    store
        .create_target_policy_version(&record)
        .expect("insert policy version");
    store
        .create_evidence_scope(&evidence_scope(
            "scope-r-duration",
            &record,
            "2026-11-03T00:00:00Z",
        ))
        .expect("insert evidence scope");
    let snapshot = store
        .read_target_snapshot("scope-r-duration")
        .expect("read snapshot")
        .expect("snapshot exists");
    assert!(snapshot
        .facts
        .iter()
        .all(|fact| fact.duration_seconds.is_none()));

    let policy = record.target_policy();
    let window = month_window(&policy);
    let completion =
        evaluate(&policy, &window, &snapshot.facts, &snapshot.evidence).expect("evaluate legacy");
    assert_eq!(completion.known_count, 0);
    assert_eq!(completion.upper_count, Some(2));
    assert!(!completion.count_exact);
    assert_eq!(completion.remaining_lower_bound, 1);
    assert_eq!(completion.remaining_upper_bound, 3);
    assert!(!completion.remaining_exact);
    assert_eq!(completion.unknown_duration_count, 2);
    assert_eq!(completion.verdict, TargetVerdict::Unknown);

    let days_policy = with_count_mode(&policy, CountMode::DistinctDay);
    let days = evaluate(&days_policy, &window, &snapshot.facts, &snapshot.evidence)
        .expect("evaluate legacy distinct-day");
    assert_eq!(days.known_count, 0);
    assert_eq!(days.upper_count, Some(2));
    assert!(!days.count_exact);
    assert_eq!(days.remaining_lower_bound, 1);
    assert_eq!(days.remaining_upper_bound, 3);
    assert!(!days.remaining_exact);
    assert_eq!(days.verdict, TargetVerdict::Unknown);
}

#[test]
fn r_attribution_uses_completion_time_without_touching_history() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("attribution.db");
    let mut store = Store::open(&path).expect("open store");

    let mut early_input = task_input(Some(date(2026, 11, 3)));
    early_input.name = "j-early".into();
    early_input.recurrence = Some(Recurrence::Daily);
    early_input.anchor = date(2026, 11, 1);
    let early_task = store.create_task(&early_input).expect("create early task");
    store
        .record_occurrence(early_task.id, date(2026, 11, 3), time(2026, 11, 1, 12, 0))
        .expect("record j-early");

    let mut late_input = task_input(Some(date(2026, 11, 1)));
    late_input.name = "j-late".into();
    late_input.recurrence = Some(Recurrence::Daily);
    late_input.anchor = date(2026, 11, 1);
    let late_task = store.create_task(&late_input).expect("create late task");
    store
        .record_occurrence(late_task.id, date(2026, 11, 1), time(2026, 11, 3, 12, 0))
        .expect("record j-late");

    let early_occurrences = store
        .occurrences_for_task(early_task.id)
        .expect("read early occurrences");
    let late_occurrences = store
        .occurrences_for_task(late_task.id)
        .expect("read late occurrences");
    assert_eq!(early_occurrences[0].due_date, date(2026, 11, 3));
    assert_eq!(early_occurrences[0].completed_at, time(2026, 11, 1, 12, 0));
    assert_eq!(late_occurrences[0].due_date, date(2026, 11, 1));
    assert_eq!(late_occurrences[0].completed_at, time(2026, 11, 3, 12, 0));

    let streak_before = streak::current(
        &early_occurrences,
        &Recurrence::Daily,
        date(2026, 11, 1),
        date(2026, 11, 1),
        date(2026, 11, 4),
    );

    let record = stored_policy(
        "j-v1",
        CountMode::Completion,
        1,
        PeriodKind::Days { span: 1 },
        None,
    );
    store
        .create_target_policy_version(&record)
        .expect("insert policy version");
    store
        .create_evidence_scope(&evidence_scope("scope-j", &record, "2026-11-04T00:00:00Z"))
        .expect("insert evidence scope");
    let snapshot = store
        .read_target_snapshot("scope-j")
        .expect("read snapshot")
        .expect("snapshot exists");
    let rows_before = raw_dump(&path);

    let policy = record.target_policy();
    let early_window = window(
        &policy,
        explicit_selector(&policy, 0),
        Some(0),
        "2026-11-02T00:00:00Z",
        "2026-11-01T00:00:00Z",
        "2026-11-02T00:00:00Z",
    );
    let early = evaluate(&policy, &early_window, &snapshot.facts, &snapshot.evidence)
        .expect("evaluate j-early");
    assert_eq!(early.known_count, 1);
    assert_eq!(early.upper_count, Some(1));
    assert_eq!(early.remaining_lower_bound, 0);
    assert_eq!(early.remaining_upper_bound, 0);
    assert_eq!(early.verdict, TargetVerdict::Satisfied);

    let late_window = window(
        &policy,
        explicit_selector(&policy, 2),
        Some(2),
        "2026-11-04T00:00:00Z",
        "2026-11-03T00:00:00Z",
        "2026-11-04T00:00:00Z",
    );
    let late = evaluate(&policy, &late_window, &snapshot.facts, &snapshot.evidence)
        .expect("evaluate j-late");
    assert_eq!(late.known_count, 1);
    assert_eq!(late.upper_count, Some(1));
    assert_eq!(late.remaining_lower_bound, 0);
    assert_eq!(late.remaining_upper_bound, 0);
    assert_eq!(late.verdict, TargetVerdict::Satisfied);

    let early_days = evaluate(
        &with_count_mode(&policy, CountMode::DistinctDay),
        &early_window,
        &snapshot.facts,
        &snapshot.evidence,
    )
    .expect("evaluate j-early days");
    assert_eq!(early_days.known_count, 1);
    assert_eq!(early_days.verdict, TargetVerdict::Satisfied);
    let late_days = evaluate(
        &with_count_mode(&policy, CountMode::DistinctDay),
        &late_window,
        &snapshot.facts,
        &snapshot.evidence,
    )
    .expect("evaluate j-late days");
    assert_eq!(late_days.known_count, 1);
    assert_eq!(late_days.verdict, TargetVerdict::Satisfied);

    // The target read creates no occurrence and advances no due date; streak
    // attribution still uses the original due dates.
    let rows_after = raw_dump(&path);
    assert_eq!(
        rows_before, rows_after,
        "target evaluation must not mutate task or occurrence rows"
    );
    assert_eq!(
        store.get_task(early_task.id).unwrap().unwrap().due,
        Some(date(2026, 11, 4))
    );
    assert_eq!(
        store.get_task(late_task.id).unwrap().unwrap().due,
        Some(date(2026, 11, 2))
    );
    assert_eq!(store.occurrences_for_task(early_task.id).unwrap().len(), 1);
    assert_eq!(store.occurrences_for_task(late_task.id).unwrap().len(), 1);
    let streak_after = streak::current(
        &store.occurrences_for_task(early_task.id).unwrap(),
        &Recurrence::Daily,
        date(2026, 11, 1),
        date(2026, 11, 1),
        date(2026, 11, 4),
    );
    assert_eq!(streak_before, streak_after);
}

#[test]
fn policy_versions_are_insert_only_and_immutable() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("policies.db");
    let mut store = Store::open(&path).expect("open store");

    let first = stored_policy(
        "policy-v1",
        CountMode::Completion,
        2,
        PeriodKind::Days { span: 7 },
        None,
    );
    store
        .create_target_policy_version(&first)
        .expect("insert first version");
    let mut second = first.clone();
    second.policy_version_id = PolicyVersionId::from("policy-v2");
    second.effective_start = ts("2026-12-01T00:00:00Z");
    second.period_anchor = Some(ts("2026-12-01T00:00:00Z"));
    store
        .create_target_policy_version(&second)
        .expect("insert second version");
    assert_eq!(
        store.target_policy_versions(Some("policy-r")).unwrap(),
        vec![first.clone(), second.clone()]
    );

    assert!(matches!(
        store.create_target_policy_version(&first),
        Err(StoreError::PolicyVersionExists(_))
    ));

    let connection = Connection::open(&path).expect("raw connection");
    assert!(connection
        .execute(
            "UPDATE target_policy_versions SET target_count=9 WHERE policy_version_id='policy-v1'",
            [],
        )
        .is_err());
    assert!(connection
        .execute(
            "DELETE FROM target_policy_versions WHERE policy_version_id='policy-v1'",
            [],
        )
        .is_err());
    // REPLACE deletes the conflicting row before inserting, and the DELETE
    // trigger stays silent with the default `recursive_triggers=OFF`; the
    // BEFORE INSERT guard must reject the replacement instead.
    let replace_error = connection
        .execute(
            "INSERT OR REPLACE INTO target_policy_versions (policy_id, policy_version_id, calendar_context_id, zone_id, rules_manifest_id, window_mode, period_kind, period_span_days, period_anchor, week_start, count_mode, target_count, duration_threshold_seconds, effective_start, effective_end, created_at) VALUES ('policy-r', 'policy-v1', 'cal-utc-1', 'UTC', 'utc-rules-1', 'anchored', 'days', 7, '2026-11-01T00:00:00', NULL, 'completion', 9, NULL, '2026-10-01T00:00:00', NULL, '2026-12-01T00:00:00')",
            [],
        )
        .expect_err("INSERT OR REPLACE must not bypass version immutability");
    assert!(replace_error.to_string().contains("insert-only"));

    store
        .create_evidence_scope(&evidence_scope(
            "scope-immutable",
            &first,
            "2026-11-02T00:00:00Z",
        ))
        .expect("insert evidence scope");
    let scope_replace_error = connection
        .execute(
            "INSERT OR REPLACE INTO target_evidence_scopes (scope_id, policy_version_id, calendar_context_id, covered_json, complete_through, gaps_json, created_at) VALUES ('scope-immutable', 'policy-v1', 'cal-utc-1', '[]', '2026-12-31T00:00:00', '[]', '2026-12-01T00:00:00')",
            [],
        )
        .expect_err("INSERT OR REPLACE must not bypass evidence-scope immutability");
    assert!(scope_replace_error.to_string().contains("insert-only"));

    let stored = store
        .target_policy_version(&PolicyVersionId::from("policy-v1"))
        .expect("read first version")
        .expect("first version exists");
    assert_eq!(stored, first);
    let stored_scope = store
        .evidence_scope("scope-immutable")
        .expect("read evidence scope")
        .expect("evidence scope exists");
    assert_eq!(stored_scope.complete_through, ts("2026-11-02T00:00:00Z"));
}

#[test]
fn occurrence_duration_round_trips_and_distinguishes_zero_from_unknown() {
    let mut store = Store::open_in_memory().expect("open store");
    let task = store
        .create_task(&task_input(Some(date(2026, 11, 1))))
        .expect("create task");
    store
        .record_occurrence_with_duration(
            task.id,
            date(2026, 11, 1),
            time(2026, 11, 1, 10, 0),
            Some(0),
        )
        .expect("record known zero duration");
    store
        .record_occurrence(task.id, date(2026, 11, 1), time(2026, 11, 1, 11, 0))
        .expect("record unknown duration");
    let rows = store
        .occurrences_with_evidence(task.id)
        .expect("read occurrence evidence");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].duration_seconds, Some(0));
    assert_eq!(rows[1].duration_seconds, None);

    // Evidence scopes are bound to their policy version and calendar context.
    let record = stored_policy(
        "policy-evidence",
        CountMode::Completion,
        1,
        PeriodKind::Days { span: 1 },
        None,
    );
    store
        .create_target_policy_version(&record)
        .expect("insert policy version");
    let mut mismatched = evidence_scope("scope-mismatch", &record, "2026-11-02T00:00:00Z");
    mismatched.calendar_context_id = CalendarContextId::from("cal-other");
    assert!(matches!(
        store.create_evidence_scope(&mismatched),
        Err(StoreError::InvalidTargetPolicy(_))
    ));
    store
        .create_evidence_scope(&evidence_scope("scope-ok", &record, "2026-11-02T00:00:00Z"))
        .expect("insert matching scope");
    assert!(matches!(
        store.create_evidence_scope(&evidence_scope("scope-ok", &record, "2026-11-02T00:00:00Z",)),
        Err(StoreError::EvidenceScopeExists(_))
    ));
    let snapshot = store
        .read_target_snapshot("scope-ok")
        .expect("read snapshot")
        .expect("snapshot exists");
    assert_eq!(snapshot.facts.len(), 2);
    assert_eq!(snapshot.facts[0].duration_seconds, Some(0));
    assert_eq!(snapshot.facts[1].duration_seconds, None);
    // Read-only: the target read writes nothing.
    assert_eq!(store.occurrences_with_evidence(task.id).unwrap().len(), 2);
}

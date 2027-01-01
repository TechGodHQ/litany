//! Slice E acceptance: the `target_progress` dispatch projection.
//!
//! Every fixture is synthetic and isolated. The tests drive
//! `execute_operation` through the generated `GeneratedOperationInput`, seed
//! slice D's store directly, and assert the exact `TargetEvaluation`
//! projection for the contract's anchored-containing-cutoff, explicit-index
//! and rolling-lookback rows plus the four typed refusals.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{NaiveDate, NaiveDateTime};
use litany_core::target::{
    CalendarContextId, CountMode, PeriodKind, PolicyVersionId, RulesManifestId, Timestamp,
    WindowMode,
};
use litany_core::{AdvanceMode, Task};
use litany_server::generated::GeneratedOperationInput;
use litany_server::{execute_operation, AppState};
use litany_store::{EvidenceScopeRecord, Store, StoredTargetPolicy};
use serde_json::Value;

const CONTEXT: &str = "cal-utc-1";
const MANIFEST: &str = "iana-tzif-2026f-main-1";

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
}

fn time(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> NaiveDateTime {
    date(year, month, day)
        .and_hms_opt(hour, minute, 0)
        .expect("valid time")
}

fn ts(value: &str) -> Timestamp {
    value.parse().expect("valid UTC timestamp")
}

fn task_input(due: Option<NaiveDate>) -> Task {
    Task {
        id: 0,
        name: "synthetic-target".into(),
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
    policy_id: &str,
    window_mode: WindowMode,
    period_kind: PeriodKind,
    period_anchor: Option<&str>,
    target: u32,
    threshold: Option<u32>,
) -> StoredTargetPolicy {
    let mut policy = stored_policy_in(
        version,
        policy_id,
        CONTEXT,
        "UTC",
        window_mode,
        period_kind,
        period_anchor,
        target,
    );
    policy.duration_threshold_seconds = threshold;
    policy
}

#[allow(clippy::too_many_arguments)]
fn stored_policy_in(
    version: &str,
    policy_id: &str,
    calendar_context_id: &str,
    zone_id: &str,
    window_mode: WindowMode,
    period_kind: PeriodKind,
    period_anchor: Option<&str>,
    target: u32,
) -> StoredTargetPolicy {
    StoredTargetPolicy {
        policy_id: policy_id.to_owned(),
        policy_version_id: PolicyVersionId::from(version),
        calendar_context_id: CalendarContextId::from(calendar_context_id),
        zone_id: zone_id.to_owned(),
        rules_manifest_id: RulesManifestId::from(MANIFEST),
        window_mode,
        period_kind,
        period_anchor: period_anchor.map(ts),
        week_start: None,
        count_mode: CountMode::Completion,
        target,
        duration_threshold_seconds: None,
        effective_start: ts("2026-10-01T00:00:00Z"),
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

fn seed_policy(path: &Path, policy: &StoredTargetPolicy, scope_id: &str, complete_through: &str) {
    let mut store = Store::open(path).expect("open synthetic database");
    store
        .create_target_policy_version(policy)
        .expect("insert policy version");
    store
        .create_evidence_scope(&evidence_scope(scope_id, policy, complete_through))
        .expect("insert evidence scope");
}

fn add_task(path: &Path, due: Option<NaiveDate>) -> i64 {
    let mut store = Store::open(path).expect("open synthetic database");
    store.create_task(&task_input(due)).expect("create task").id
}

fn seed_store(
    path: &Path,
    policy: &StoredTargetPolicy,
    scope_id: &str,
    complete_through: &str,
) -> i64 {
    seed_policy(path, policy, scope_id, complete_through);
    add_task(path, None)
}

fn record(path: &Path, task_id: i64, due: NaiveDate, completed_at: &str, duration: Option<u32>) {
    let mut store = Store::open(path).expect("reopen synthetic database");
    store
        .record_occurrence_with_duration(task_id, due, ts(completed_at).naive_utc(), duration)
        .expect("record synthetic occurrence");
}

fn input(
    task_id: i64,
    as_of: &str,
    policy_version_id: &str,
    evidence_scope_id: &str,
    window_selector: &str,
    period_index: Option<&str>,
    calendar_context_id: &str,
) -> GeneratedOperationInput {
    let mut query = BTreeMap::new();
    query.insert("as_of".to_owned(), as_of.to_owned());
    query.insert("policy_version_id".to_owned(), policy_version_id.to_owned());
    query.insert("evidence_scope_id".to_owned(), evidence_scope_id.to_owned());
    query.insert("window_selector".to_owned(), window_selector.to_owned());
    query.insert(
        "calendar_context_id".to_owned(),
        calendar_context_id.to_owned(),
    );
    if let Some(period_index) = period_index {
        query.insert("period_index".to_owned(), period_index.to_owned());
    }
    let mut path = BTreeMap::new();
    path.insert("task_id".to_owned(), task_id.to_string());
    GeneratedOperationInput {
        path,
        query,
        body: Value::Null,
    }
}

fn assert_time(value: &Value, key: &str, expected: &str) {
    assert_eq!(value[key].as_str(), Some(expected), "field {key}");
}

#[tokio::test]
async fn anchored_containing_cutoff_reproduces_across_reopen() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let policy = stored_policy(
        "r-v1",
        "policy-r",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        3,
        None,
    );
    let task_id = seed_store(&database, &policy, "scope-r", "2026-11-03T00:00:00Z");
    record(
        &database,
        task_id,
        date(2026, 11, 1),
        "2026-11-01T10:00:00Z",
        None,
    );
    record(
        &database,
        task_id,
        date(2026, 11, 2),
        "2026-11-02T11:00:00Z",
        None,
    );

    let request = input(
        task_id,
        "2026-11-03T00:00:00",
        "r-v1",
        "scope-r",
        "anchored_containing_cutoff",
        None,
        CONTEXT,
    );

    let first = {
        let state = AppState::open(&database).expect("open state");
        execute_operation(&state, "target_progress", request.clone())
            .await
            .expect("evaluate target progress")
    };

    assert_eq!(first["policy_version_id"], "r-v1");
    assert_eq!(first["calendar_context_id"], CONTEXT);
    assert_eq!(first["rules_manifest_id"], MANIFEST);
    assert_eq!(first["count_mode"], "completion");
    assert_eq!(first["target"], 3);
    assert_time(&first, "cutoff", "2026-11-03T00:00:00Z");
    assert_time(&first, "nominal_start", "2026-11-01T00:00:00Z");
    assert_time(&first, "nominal_end", "2026-11-04T00:00:00Z");
    assert_time(&first, "effective_start", "2026-10-01T00:00:00Z");
    assert!(first["effective_end"].is_null(), "effective_end");
    assert_time(&first, "evaluated_start", "2026-11-01T00:00:00Z");
    assert_time(&first, "evaluated_end", "2026-11-03T00:00:00Z");
    assert_eq!(first["period_index"], 0);
    assert_eq!(first["capacity"], 3);
    assert_eq!(first["known_count"], 2);
    assert_eq!(first["upper_count"], 2);
    assert_eq!(first["count_exact"], true);
    assert_eq!(first["remaining_lower_bound"], 1);
    assert_eq!(first["remaining_upper_bound"], 1);
    assert_eq!(first["remaining_exact"], true);
    assert_eq!(first["verdict"], "not_yet_satisfied");
    assert_eq!(first["unknown_duration_count"], 0);
    assert_eq!(first["gaps"], serde_json::json!([]));
    assert!(first["partiality"].is_null(), "partiality");
    assert!(
        first["snapshot_id"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "snapshot identity is present"
    );

    // Reopening the same persisted snapshot, policy and context reproduces the
    // same semantic result at the same cutoff.
    let reopened = {
        let state = AppState::open(&database).expect("reopen state");
        execute_operation(&state, "target_progress", request)
            .await
            .expect("re-evaluate target progress")
    };
    assert_eq!(first, reopened);
}

#[tokio::test]
async fn explicit_index_counts_only_its_resolved_period() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let policy = stored_policy(
        "j-v1",
        "policy-j",
        WindowMode::Anchored,
        PeriodKind::Days { span: 1 },
        Some("2026-11-01T00:00:00Z"),
        1,
        None,
    );
    seed_policy(&database, &policy, "scope-j", "2026-11-04T00:00:00Z");
    let early_task = add_task(&database, Some(date(2026, 11, 3)));
    let late_task = add_task(&database, Some(date(2026, 11, 1)));
    record(
        &database,
        early_task,
        date(2026, 11, 3),
        "2026-11-01T12:00:00Z",
        None,
    );
    record(
        &database,
        late_task,
        date(2026, 11, 1),
        "2026-11-03T12:00:00Z",
        None,
    );

    let state = AppState::open(&database).expect("open state");
    let output = execute_operation(
        &state,
        "target_progress",
        input(
            early_task,
            "2026-11-02T00:00:00",
            "j-v1",
            "scope-j",
            "anchored_period",
            Some("0"),
            CONTEXT,
        ),
    )
    .await
    .expect("evaluate explicit index");

    assert_time(&output, "nominal_start", "2026-11-01T00:00:00Z");
    assert_time(&output, "nominal_end", "2026-11-02T00:00:00Z");
    assert_time(&output, "evaluated_start", "2026-11-01T00:00:00Z");
    assert_time(&output, "evaluated_end", "2026-11-02T00:00:00Z");
    assert_eq!(output["period_index"], 0);
    assert_eq!(output["capacity"], 1);
    assert_eq!(output["known_count"], 1);
    assert_eq!(output["upper_count"], 1);
    assert_eq!(output["count_exact"], true);
    assert_eq!(output["remaining_lower_bound"], 0);
    assert_eq!(output["remaining_upper_bound"], 0);
    assert_eq!(output["remaining_exact"], true);
    assert_eq!(output["verdict"], "satisfied");
}

#[tokio::test]
async fn rolling_lookback_uses_cutoff_closed_window() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let policy = stored_policy(
        "q-range-v1",
        "policy-q",
        WindowMode::Rolling,
        PeriodKind::Days { span: 3 },
        None,
        1,
        Some(u32::MAX),
    );
    let task_id = seed_store(&database, &policy, "scope-q", "2026-11-04T00:00:00Z");
    record(
        &database,
        task_id,
        date(2026, 11, 1),
        "2026-11-01T12:00:00Z",
        Some(u32::MAX),
    );

    let state = AppState::open(&database).expect("open state");
    let output = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-04T00:00:00",
            "q-range-v1",
            "scope-q",
            "rolling_lookback",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect("evaluate rolling lookback");

    assert_time(&output, "nominal_start", "2026-11-01T00:00:00Z");
    assert_time(&output, "nominal_end", "2026-11-04T00:00:00Z");
    assert_time(&output, "evaluated_start", "2026-11-01T00:00:00Z");
    assert_time(&output, "evaluated_end", "2026-11-04T00:00:00Z");
    assert!(output["period_index"].is_null(), "period_index");
    assert_eq!(output["capacity"], 3);
    assert_eq!(output["known_count"], 1);
    assert_eq!(output["upper_count"], 1);
    assert_eq!(output["remaining_lower_bound"], 0);
    assert_eq!(output["remaining_upper_bound"], 0);
    assert_eq!(output["verdict"], "satisfied");
}

#[tokio::test]
async fn refused_inputs_are_typed_dispatch_errors() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let policy = stored_policy(
        "r-v1",
        "policy-r",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        3,
        None,
    );
    let task_id = seed_store(&database, &policy, "scope-r", "2026-11-03T00:00:00Z");
    let state = AppState::open(&database).expect("open state");

    let unsupported = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "r-v1",
            "scope-r",
            "anchored_daily",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect_err("unsupported selector");
    assert!(
        unsupported.message.contains("unsupported window selector"),
        "message: {}",
        unsupported.message
    );

    let missing_index = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "r-v1",
            "scope-r",
            "anchored_period",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect_err("missing period index");
    assert!(
        missing_index
            .message
            .contains("missing period_index for anchored_period"),
        "message: {}",
        missing_index.message
    );

    let unknown_version = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "no-such-version",
            "scope-r",
            "anchored_containing_cutoff",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect_err("unknown policy version");
    assert!(
        unknown_version
            .message
            .contains("unknown policy version: no-such-version"),
        "message: {}",
        unknown_version.message
    );

    let unknown_context = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "r-v1",
            "scope-r",
            "anchored_containing_cutoff",
            None,
            "cal-wrong",
        ),
    )
    .await
    .expect_err("unknown calendar context");
    assert!(
        unknown_context
            .message
            .contains("unknown calendar context: cal-wrong"),
        "message: {}",
        unknown_context.message
    );
}

#[tokio::test]
async fn only_the_requested_tasks_facts_are_counted() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let policy = stored_policy(
        "r-v1",
        "policy-r",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        3,
        None,
    );
    seed_policy(&database, &policy, "scope-r", "2026-11-03T00:00:00Z");
    let task_a = add_task(&database, Some(date(2026, 11, 1)));
    let task_b = add_task(&database, Some(date(2026, 11, 2)));
    // Both facts fall inside the selected window; only the requested task's
    // fact may count.
    record(
        &database,
        task_a,
        date(2026, 11, 1),
        "2026-11-01T10:00:00Z",
        None,
    );
    record(
        &database,
        task_b,
        date(2026, 11, 2),
        "2026-11-02T11:00:00Z",
        None,
    );

    let state = AppState::open(&database).expect("open state");
    let output_a = execute_operation(
        &state,
        "target_progress",
        input(
            task_a,
            "2026-11-03T00:00:00",
            "r-v1",
            "scope-r",
            "anchored_containing_cutoff",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect("evaluate task A");

    assert_eq!(
        output_a["known_count"], 1,
        "task A must not count task B's occurrence"
    );
    assert_eq!(output_a["upper_count"], 1);
    assert_eq!(output_a["verdict"], "not_yet_satisfied");

    let output_b = execute_operation(
        &state,
        "target_progress",
        input(
            task_b,
            "2026-11-03T00:00:00",
            "r-v1",
            "scope-r",
            "anchored_containing_cutoff",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect("evaluate task B");

    assert_eq!(
        output_b["known_count"], 1,
        "task B must not count task A's occurrence"
    );
}

#[tokio::test]
async fn anchored_origin_uses_the_policy_zone_local_midnight() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let policy = stored_policy_in(
        "berlin-v1",
        "policy-berlin",
        "cal-berlin-1",
        "Europe/Berlin",
        WindowMode::Anchored,
        PeriodKind::Days { span: 1 },
        // 2026-11-01 00:00 CET (UTC+1) is 2026-10-31T23:00:00Z.
        Some("2026-10-31T23:00:00Z"),
        1,
    );
    let task_id = seed_store(&database, &policy, "scope-berlin", "2026-11-02T00:00:00Z");
    let state = AppState::open(&database).expect("open state");

    let output = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-01T12:00:00",
            "berlin-v1",
            "scope-berlin",
            "anchored_period",
            Some("0"),
            "cal-berlin-1",
        ),
    )
    .await
    .expect("evaluate Berlin anchored period");

    assert_time(&output, "nominal_start", "2026-10-31T23:00:00Z");
    assert_time(&output, "nominal_end", "2026-11-01T23:00:00Z");
    assert_time(&output, "evaluated_start", "2026-10-31T23:00:00Z");
    assert_time(&output, "evaluated_end", "2026-11-01T12:00:00Z");
    assert_eq!(output["period_index"], 0);

    let containing = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-01T12:00:00",
            "berlin-v1",
            "scope-berlin",
            "anchored_containing_cutoff",
            None,
            "cal-berlin-1",
        ),
    )
    .await
    .expect("evaluate Berlin containing period");

    assert_time(&containing, "nominal_start", "2026-10-31T23:00:00Z");
    assert_time(&containing, "nominal_end", "2026-11-01T23:00:00Z");
    assert_eq!(containing["period_index"], 0);
}

#[tokio::test]
async fn version_lineage_with_a_gap_is_a_version_boundary() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let mut g_v1 = stored_policy(
        "g-v1",
        "policy-g",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        1,
        None,
    );
    g_v1.effective_start = ts("2026-10-01T00:00:00Z");
    g_v1.effective_end = Some(ts("2026-11-01T00:00:00Z"));
    let mut g_v2 = stored_policy(
        "g-v2",
        "policy-g",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        1,
        None,
    );
    // The schema permits a one-day gap between the two immutable versions.
    g_v2.effective_start = ts("2026-11-02T00:00:00Z");
    let mut solo = stored_policy(
        "solo-v1",
        "policy-solo",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        1,
        None,
    );
    solo.effective_start = ts("2026-11-02T00:00:00Z");

    {
        let mut store = Store::open(&database).expect("open synthetic database");
        store
            .create_target_policy_version(&g_v1)
            .expect("insert g-v1");
        store
            .create_target_policy_version(&g_v2)
            .expect("insert g-v2");
        store
            .create_evidence_scope(&evidence_scope("scope-g2", &g_v2, "2026-11-04T00:00:00Z"))
            .expect("insert g-v2 scope");
        store
            .create_target_policy_version(&solo)
            .expect("insert solo");
        store
            .create_evidence_scope(&evidence_scope("scope-solo", &solo, "2026-11-04T00:00:00Z"))
            .expect("insert solo scope");
    }
    let task_id = add_task(&database, None);
    let state = AppState::open(&database).expect("open state");

    let boundary = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "g-v2",
            "scope-g2",
            "anchored_containing_cutoff",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect("evaluate g-v2");

    assert_time(&boundary, "nominal_start", "2026-11-01T00:00:00Z");
    assert_time(&boundary, "evaluated_start", "2026-11-02T00:00:00Z");
    assert_time(&boundary, "evaluated_end", "2026-11-03T00:00:00Z");
    assert_eq!(boundary["partiality"], "version_boundary");
    assert_eq!(boundary["verdict"], "unknown");

    let adoption = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "solo-v1",
            "scope-solo",
            "anchored_containing_cutoff",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect("evaluate solo version");

    assert_eq!(adoption["partiality"], "startup_partial");
}

#[tokio::test]
async fn evidence_scope_must_exist_and_match_the_selected_bindings() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let policy = stored_policy(
        "r-v1",
        "policy-r",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        3,
        None,
    );
    let other = stored_policy(
        "other-v1",
        "policy-other",
        WindowMode::Anchored,
        PeriodKind::Days { span: 3 },
        Some("2026-11-01T00:00:00Z"),
        3,
        None,
    );
    seed_policy(&database, &policy, "scope-r", "2026-11-03T00:00:00Z");
    let task_id = add_task(&database, None);
    seed_policy(&database, &other, "scope-other", "2026-11-03T00:00:00Z");
    let state = AppState::open(&database).expect("open state");

    let missing = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "r-v1",
            "scope-missing",
            "anchored_containing_cutoff",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect_err("unknown evidence scope");
    assert!(
        missing
            .message
            .contains("unknown target snapshot: scope-missing"),
        "message: {}",
        missing.message
    );

    let mismatched = execute_operation(
        &state,
        "target_progress",
        input(
            task_id,
            "2026-11-03T00:00:00",
            "r-v1",
            "scope-other",
            "anchored_containing_cutoff",
            None,
            CONTEXT,
        ),
    )
    .await
    .expect_err("scope bound to another policy version");
    assert!(
        mismatched
            .message
            .contains("target snapshot scope-other is bound to a different policy version"),
        "message: {}",
        mismatched.message
    );

    let mut missing_parameter = input(
        task_id,
        "2026-11-03T00:00:00",
        "r-v1",
        "scope-r",
        "anchored_containing_cutoff",
        None,
        CONTEXT,
    );
    missing_parameter.query.remove("evidence_scope_id");
    let absent = execute_operation(&state, "target_progress", missing_parameter)
        .await
        .expect_err("missing evidence scope parameter");
    assert!(
        absent.message.contains("missing evidence_scope_id"),
        "message: {}",
        absent.message
    );
}

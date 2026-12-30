//! SQLite persistence for Litany's occurrence-sourced domain model.
//!
//! This crate owns I/O only. Callers provide every date and timestamp; it
//! never reads a clock.

use chrono::{Datelike, NaiveDate, NaiveDateTime, SecondsFormat};
use litany_core::target::{
    CalendarContextId, CountMode, EvidenceScope, FactId, OccurrenceFact, PeriodKind,
    PolicyVersionId, RulesManifestId, SnapshotId, TargetPeriod, TargetPolicy, Timestamp,
    UtcInterval, WindowMode,
};
use litany_core::{
    most_recent_satisfied_due, next_due, next_due_for_mode, AdvanceMode, Occurrence, Recurrence,
    Task,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

const SCHEMA_V0: &str = include_str!("schema.sql");
const MIGRATION_V2: &str = include_str!("migration_v2.sql");
const MIGRATION_V3: &str = include_str!("migration_v3.sql");
const SATISFIED_ONE_OFF_SQL: &str = "(tasks.recurrence_json IS NULL AND tasks.due IS NOT NULL AND EXISTS (SELECT 1 FROM occurrences WHERE occurrences.task_id = tasks.id AND occurrences.due_date = tasks.due))";

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    Json(serde_json::Error),
    Chrono(chrono::ParseError),
    InvalidCompletion(&'static str),
    UnrepresentableNextDue,
    InvalidTargetPolicy(&'static str),
    PolicyVersionExists(String),
    EvidenceScopeExists(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sql(error) => write!(f, "sqlite error: {error}"),
            Self::Json(error) => write!(f, "recurrence JSON error: {error}"),
            Self::Chrono(error) => write!(f, "stored date/time error: {error}"),
            Self::InvalidCompletion(reason) => write!(f, "invalid completion: {reason}"),
            Self::UnrepresentableNextDue => {
                write!(f, "recurrence has no representable next due date")
            }
            Self::InvalidTargetPolicy(reason) => write!(f, "invalid target policy: {reason}"),
            Self::PolicyVersionExists(id) => {
                write!(f, "target policy version already exists: {id}")
            }
            Self::EvidenceScopeExists(id) => write!(f, "evidence scope already exists: {id}"),
        }
    }
}

impl std::error::Error for StoreError {}
impl From<rusqlite::Error> for StoreError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sql(value)
    }
}
impl From<serde_json::Error> for StoreError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}
impl From<chrono::ParseError> for StoreError {
    fn from(value: chrono::ParseError) -> Self {
        Self::Chrono(value)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub struct Store {
    connection: Connection,
}

/// Selects active tasks by their occurrence-backed one-off satisfaction state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SatisfactionFilter {
    /// Preserve the existing list behavior, regardless of satisfaction.
    All,
    /// Include only satisfied, dated, non-recurring tasks.
    Satisfied,
    /// Exclude satisfied, dated, non-recurring tasks; keep recurring and null-due tasks.
    Unsatisfied,
}

/// Selects active tasks, archived tasks, or both.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchivedFilter {
    /// Preserve the existing active-task list behavior.
    Active,
    /// Include only archived tasks.
    Archived,
    /// Include active and archived tasks.
    All,
}

/// One immutable target-policy version as persisted by slice D.
///
/// Rows are insert-only: an edit is a new `policy_version_id`, and historical
/// versions are never updated or deleted. `policy_id` is the stable policy
/// identity that groups successive versions; `policy_version_id` is the
/// immutable version identity consumed by the pure evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTargetPolicy {
    /// Stable policy identity grouping immutable versions.
    pub policy_id: String,
    /// Immutable policy-version identity.
    pub policy_version_id: PolicyVersionId,
    /// Calendar/rules context identity bound to this version.
    pub calendar_context_id: CalendarContextId,
    /// IANA zone identity retained by the version.
    pub zone_id: String,
    /// Immutable bundled rules-manifest identity.
    pub rules_manifest_id: RulesManifestId,
    /// Anchored or rolling window mode.
    pub window_mode: WindowMode,
    /// Day span or calendar week/month/year period shape.
    pub period_kind: PeriodKind,
    /// Local-midnight period origin for anchored versions.
    pub period_anchor: Option<Timestamp>,
    /// Explicit week-start weekday (0 = Monday) for calendar-week versions.
    pub week_start: Option<u32>,
    /// Completion-ID or distinct-day counting.
    pub count_mode: CountMode,
    /// Target count `N`, 1 through 4,294,967,295.
    pub target: u32,
    /// Optional per-occurrence duration threshold in integer seconds.
    pub duration_threshold_seconds: Option<u32>,
    /// First instant at which this version is effective.
    pub effective_start: Timestamp,
    /// Exclusive instant at which this version stops being effective.
    pub effective_end: Option<Timestamp>,
    /// Store-supplied record timestamp.
    pub created_at: NaiveDateTime,
}

impl StoredTargetPolicy {
    /// The data-only core policy view consumed by `litany_core::evaluate`.
    /// Resolver-owned origin fields (`period_anchor`, `week_start`) stay in the
    /// stored record because the pure evaluator consumes already-resolved UTC
    /// bounds.
    pub fn target_policy(&self) -> TargetPolicy {
        TargetPolicy {
            policy_version_id: self.policy_version_id.clone(),
            calendar_context_id: self.calendar_context_id.clone(),
            zone_id: self.zone_id.clone(),
            rules_manifest_id: self.rules_manifest_id.clone(),
            count_mode: self.count_mode,
            target: self.target,
            period: TargetPeriod {
                mode: self.window_mode,
                kind: self.period_kind,
            },
            duration_threshold_seconds: self.duration_threshold_seconds,
            effective_start: self.effective_start,
            effective_end: self.effective_end,
        }
    }
}

/// One persisted qualification-evidence scope bound to an immutable policy
/// version and calendar context. Scopes are insert-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceScopeRecord {
    /// Caller-supplied stable scope name.
    pub scope_id: String,
    /// Policy version this evidence was recorded for.
    pub policy_version_id: PolicyVersionId,
    /// Calendar context this evidence was recorded for.
    pub calendar_context_id: CalendarContextId,
    /// Actually covered UTC intervals.
    pub covered: Vec<UtcInterval>,
    /// Exclusive completeness watermark.
    pub complete_through: Timestamp,
    /// Explicit uncovered gaps.
    pub gaps: Vec<UtcInterval>,
    /// Store-supplied record timestamp.
    pub created_at: NaiveDateTime,
}

/// One persisted occurrence together with its optional duration evidence.
#[derive(Debug, Clone)]
pub struct OccurrenceEvidence {
    /// The stored occurrence row.
    pub occurrence: Occurrence,
    /// Known duration in whole seconds; `None` means genuinely unknown.
    pub duration_seconds: Option<u32>,
}

/// A read-only snapshot of occurrence facts plus their evidence scope, ready
/// for `litany_core::evaluate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFactSnapshot {
    /// Content-derived snapshot identity bound to facts, coverage, policy
    /// version and calendar context.
    pub snapshot_id: SnapshotId,
    /// All stored occurrence facts in stable ID order.
    pub facts: Vec<OccurrenceFact>,
    /// The stored evidence scope with the derived snapshot identity.
    pub evidence: EvidenceScope,
}

impl Store {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let mut store = Self {
            connection: Connection::open(path)?,
        };
        store.configure()?;
        store.migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let mut store = Self {
            connection: Connection::open_in_memory()?,
        };
        store.configure()?;
        store.migrate()?;
        Ok(store)
    }

    fn configure(&mut self) -> Result<()> {
        self.connection.pragma_update(None, "foreign_keys", "ON")?;
        Ok(())
    }

    /// Applies embedded migrations, tracked by SQLite's `user_version`.
    pub fn migrate(&mut self) -> Result<()> {
        let mut version: u32 = self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > 3 {
            return Err(StoreError::InvalidCompletion(
                "database schema is newer than this store",
            ));
        }
        if version == 0 {
            let tx = self.connection.transaction()?;
            tx.execute_batch(SCHEMA_V0)?;
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
            version = 1;
        }
        if version == 1 {
            let tx = self.connection.transaction()?;
            tx.execute_batch(MIGRATION_V2)?;
            tx.pragma_update(None, "user_version", 2)?;
            tx.commit()?;
            version = 2;
        }
        if version == 2 {
            let tx = self.connection.transaction()?;
            tx.execute_batch(MIGRATION_V3)?;
            tx.pragma_update(None, "user_version", 3)?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn create_task(&mut self, task: &Task) -> Result<Task> {
        validate_task(task)?;
        let tx = self.connection.transaction()?;
        tx.execute(
            "INSERT INTO tasks (name, due, recurrence_json, anchor, collapse, advance_mode, created_at, archived) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![task.name, date_text(task.due), recurrence_text(task.recurrence.as_ref())?, task.anchor.to_string(), task.collapse, advance_text(task.advance), timestamp_text(task.created_at), task.archived],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        self.task(id)?
            .ok_or(StoreError::InvalidCompletion("created task disappeared"))
    }

    pub fn update_task(&mut self, task: &Task) -> Result<()> {
        validate_task(task)?;
        let changed = self.connection.execute(
            "UPDATE tasks SET name=?1, due=?2, recurrence_json=?3, anchor=?4, collapse=?5, advance_mode=?6, created_at=?7, archived=?8 WHERE id=?9",
            params![task.name, date_text(task.due), recurrence_text(task.recurrence.as_ref())?, task.anchor.to_string(), task.collapse, advance_text(task.advance), timestamp_text(task.created_at), task.archived, task.id],
        )?;
        if changed == 0 {
            return Err(StoreError::InvalidCompletion("task does not exist"));
        }
        Ok(())
    }

    pub fn archive_task(&mut self, id: i64) -> Result<()> {
        let changed = self
            .connection
            .execute("UPDATE tasks SET archived=1 WHERE id=?1", [id])?;
        if changed == 0 {
            return Err(StoreError::InvalidCompletion("task does not exist"));
        }
        Ok(())
    }

    /// Unarchives a task without changing any other task field or occurrence.
    /// Returns `None` only when the stable ID does not exist.
    pub fn unarchive_task(&mut self, id: i64) -> Result<Option<Task>> {
        let tx = self.connection.transaction()?;
        if task_in_transaction(&tx, id)?.is_none() {
            tx.rollback()?;
            return Ok(None);
        }
        tx.execute("UPDATE tasks SET archived=0 WHERE id=?1", [id])?;
        let task = task_in_transaction(&tx, id)?;
        tx.commit()?;
        Ok(task)
    }

    pub fn list_tasks(&self, due_before: Option<NaiveDate>) -> Result<Vec<Task>> {
        self.list_tasks_with_satisfaction(due_before, SatisfactionFilter::All)
    }

    /// Lists active tasks with optional due-date and occurrence-backed satisfaction filters.
    /// Satisfaction is defined only for non-recurring tasks whose current due matches an
    /// occurrence; completion timestamps do not alter this projection.
    pub fn list_tasks_with_satisfaction(
        &self,
        due_before: Option<NaiveDate>,
        satisfaction: SatisfactionFilter,
    ) -> Result<Vec<Task>> {
        self.list_tasks_with_filters(due_before, satisfaction, ArchivedFilter::Active, None)
    }

    /// Lists tasks with due-date, satisfaction, archive, and literal name filters.
    /// Name matching is Unicode-lowercased substring matching; SQL wildcard
    /// characters such as `%` and `_` therefore remain literal.
    pub fn list_tasks_with_filters(
        &self,
        due_before: Option<NaiveDate>,
        satisfaction: SatisfactionFilter,
        archived: ArchivedFilter,
        name_query: Option<&str>,
    ) -> Result<Vec<Task>> {
        let archived_clause = match archived {
            ArchivedFilter::Active => "tasks.archived=0",
            ArchivedFilter::Archived => "tasks.archived=1",
            ArchivedFilter::All => "1=1",
        };
        let due_clause = if due_before.is_some() {
            " AND tasks.due <= ?1"
        } else {
            ""
        };
        let satisfaction_clause = match satisfaction {
            SatisfactionFilter::All => String::new(),
            SatisfactionFilter::Satisfied => format!(" AND {SATISFIED_ONE_OFF_SQL}"),
            SatisfactionFilter::Unsatisfied => format!(" AND NOT {SATISFIED_ONE_OFF_SQL}"),
        };
        let ordering = if due_before.is_some() {
            "tasks.due, tasks.id"
        } else {
            "tasks.due IS NULL, tasks.due, tasks.id"
        };
        let query = format!(
            "SELECT tasks.id, tasks.name, tasks.due, tasks.recurrence_json, tasks.anchor, tasks.collapse, tasks.advance_mode, tasks.created_at, tasks.archived FROM tasks WHERE {archived_clause}{due_clause}{satisfaction_clause} ORDER BY {ordering}"
        );
        let mut statement = self.connection.prepare(&query)?;
        let mut rows = match due_before {
            Some(date) => statement.query([date.to_string()])?,
            None => statement.query([])?,
        };
        let mut tasks = Vec::new();
        while let Some(row) = rows.next()? {
            tasks.push(task_from_row(row)?);
        }
        if let Some(name_query) = name_query.filter(|query| !query.is_empty()) {
            let name_query = name_query.to_lowercase();
            tasks.retain(|task| task.name.to_lowercase().contains(&name_query));
        }
        Ok(tasks)
    }

    pub fn occurrences_for_task(&self, task_id: i64) -> Result<Vec<Occurrence>> {
        let mut statement = self.connection.prepare("SELECT id, task_id, due_date, completed_at FROM occurrences WHERE task_id=?1 ORDER BY due_date, id")?;
        let rows = statement.query_map([task_id], occurrence_from_row)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Records a completion and advances a recurring task atomically. In
    /// collapse mode, a late completion is attributed to the most recent
    /// scheduled due on or before its UTC date; missed periods are not
    /// materialized. Early completions retain the legacy one-step behavior.
    /// For no-due tasks, callers attribute the occurrence to the UTC date of
    /// `completed_at`; such tasks cannot carry a recurrence.
    pub fn record_occurrence(
        &mut self,
        task_id: i64,
        due_date: NaiveDate,
        completed_at: NaiveDateTime,
    ) -> Result<Occurrence> {
        self.record_occurrence_with_duration(task_id, due_date, completed_at, None)
    }

    /// Records a completion with optional per-occurrence duration evidence.
    /// `None` persists a genuinely unknown duration as NULL (never zero); a
    /// known zero is persisted as `Some(0)`. Completion validation, due-date
    /// attribution and recurrence advancement match [`Store::record_occurrence`]
    /// exactly.
    pub fn record_occurrence_with_duration(
        &mut self,
        task_id: i64,
        due_date: NaiveDate,
        completed_at: NaiveDateTime,
        duration_seconds: Option<u32>,
    ) -> Result<Occurrence> {
        let tx = self.connection.transaction()?;
        let task = task_in_transaction(&tx, task_id)?
            .ok_or(StoreError::InvalidCompletion("task does not exist"))?;
        if task.archived {
            return Err(StoreError::InvalidCompletion("task is archived"));
        }
        match (task.due, task.recurrence.as_ref()) {
            (Some(current_due), _) if current_due != due_date => {
                return Err(StoreError::InvalidCompletion(
                    "due date does not match task",
                ))
            }
            (None, Some(_)) => {
                return Err(StoreError::InvalidCompletion(
                    "recurring task requires a due date",
                ))
            }
            (None, None) if due_date != completed_at.date() => {
                return Err(StoreError::InvalidCompletion(
                    "no-due task uses completion's UTC date",
                ))
            }
            _ => {}
        }

        let (recorded_due, next) = if let Some(rule) = task.recurrence.as_ref() {
            let current_due = task.due.ok_or(StoreError::InvalidCompletion(
                "recurring task requires a due date",
            ))?;
            if task.collapse && completed_at.date() >= current_due {
                let recorded_due = most_recent_satisfied_due(
                    rule,
                    current_due,
                    task.anchor,
                    completed_at.date(),
                    task.advance,
                );
                let advance_from = match task.advance {
                    AdvanceMode::Anchor => recorded_due,
                    AdvanceMode::Slide => completed_at.date(),
                };
                let next = next_due_for_mode(rule, advance_from, task.anchor, task.advance)
                    .ok_or(StoreError::UnrepresentableNextDue)?;
                (recorded_due, Some(next))
            } else {
                // Stacking (and early completion) always preserves the legacy
                // single-step advance, independent of the configured mode.
                let next = next_due(rule, current_due, task.anchor)
                    .ok_or(StoreError::UnrepresentableNextDue)?;
                (current_due, Some(next))
            }
        } else {
            (due_date, None)
        };

        tx.execute(
            "INSERT INTO occurrences (task_id, due_date, completed_at, duration_seconds) VALUES (?1, ?2, ?3, ?4)",
            params![
                task_id,
                recorded_due.to_string(),
                timestamp_text(completed_at),
                duration_seconds
            ],
        )?;
        let id = tx.last_insert_rowid();
        if let Some(next) = next {
            tx.execute(
                "UPDATE tasks SET due=?1 WHERE id=?2",
                params![next.to_string(), task_id],
            )?;
        }
        tx.commit()?;
        Ok(Occurrence {
            id,
            task_id,
            due_date: recorded_due,
            completed_at,
        })
    }

    /// Inserts one immutable target-policy version. An edit is a new version
    /// row; an existing historical version is never updated or deleted.
    pub fn create_target_policy_version(&mut self, version: &StoredTargetPolicy) -> Result<()> {
        validate_target_policy(version)?;
        let tx = self.connection.transaction()?;
        if policy_version_in_transaction(&tx, &version.policy_version_id)?.is_some() {
            return Err(StoreError::PolicyVersionExists(
                version.policy_version_id.to_string(),
            ));
        }
        tx.execute(
            "INSERT INTO target_policy_versions (policy_id, policy_version_id, calendar_context_id, zone_id, rules_manifest_id, window_mode, period_kind, period_span_days, period_anchor, week_start, count_mode, target_count, duration_threshold_seconds, effective_start, effective_end, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                version.policy_id,
                version.policy_version_id.as_str(),
                version.calendar_context_id.as_str(),
                version.zone_id,
                version.rules_manifest_id.as_str(),
                window_mode_text(version.window_mode),
                period_kind_text(version.period_kind),
                period_span(version.period_kind),
                version.period_anchor.map(instant_text),
                version.week_start,
                count_mode_text(version.count_mode),
                version.target,
                version.duration_threshold_seconds,
                instant_text(version.effective_start),
                version.effective_end.map(instant_text),
                timestamp_text(version.created_at)
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Reads one immutable target-policy version by its exact identity.
    pub fn target_policy_version(
        &self,
        policy_version_id: &PolicyVersionId,
    ) -> Result<Option<StoredTargetPolicy>> {
        self.connection
            .query_row(
                "SELECT policy_id, policy_version_id, calendar_context_id, zone_id, rules_manifest_id, window_mode, period_kind, period_span_days, period_anchor, week_start, count_mode, target_count, duration_threshold_seconds, effective_start, effective_end, created_at FROM target_policy_versions WHERE policy_version_id=?1",
                [policy_version_id.as_str()],
                stored_target_policy_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Lists immutable target-policy versions, optionally restricted to one
    /// stable policy identity, ordered by policy and effective start.
    pub fn target_policy_versions(
        &self,
        policy_id: Option<&str>,
    ) -> Result<Vec<StoredTargetPolicy>> {
        const COLUMNS: &str = "policy_id, policy_version_id, calendar_context_id, zone_id, rules_manifest_id, window_mode, period_kind, period_span_days, period_anchor, week_start, count_mode, target_count, duration_threshold_seconds, effective_start, effective_end, created_at";
        let mut versions = Vec::new();
        match policy_id {
            Some(policy_id) => {
                let mut statement = self.connection.prepare(&format!(
                    "SELECT {COLUMNS} FROM target_policy_versions WHERE policy_id=?1 ORDER BY effective_start, id"
                ))?;
                let rows = statement.query_map([policy_id], stored_target_policy_from_row)?;
                for row in rows {
                    versions.push(row?);
                }
            }
            None => {
                let mut statement = self.connection.prepare(&format!(
                    "SELECT {COLUMNS} FROM target_policy_versions ORDER BY policy_id, effective_start, id"
                ))?;
                let rows = statement.query_map([], stored_target_policy_from_row)?;
                for row in rows {
                    versions.push(row?);
                }
            }
        }
        Ok(versions)
    }

    /// Records one immutable qualification-evidence scope for an existing
    /// policy version. The scope's calendar context must match the version.
    pub fn create_evidence_scope(&mut self, scope: &EvidenceScopeRecord) -> Result<()> {
        let tx = self.connection.transaction()?;
        if evidence_scope_in_transaction(&tx, &scope.scope_id)?.is_some() {
            return Err(StoreError::EvidenceScopeExists(scope.scope_id.clone()));
        }
        let policy = policy_version_in_transaction(&tx, &scope.policy_version_id)?.ok_or(
            StoreError::InvalidTargetPolicy(
                "evidence scope requires an existing target policy version",
            ),
        )?;
        if policy.calendar_context_id != scope.calendar_context_id {
            return Err(StoreError::InvalidTargetPolicy(
                "evidence scope calendar context must match its policy version",
            ));
        }
        tx.execute(
            "INSERT INTO target_evidence_scopes (scope_id, policy_version_id, calendar_context_id, covered_json, complete_through, gaps_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                scope.scope_id,
                scope.policy_version_id.as_str(),
                scope.calendar_context_id.as_str(),
                serde_json::to_string(&scope.covered)?,
                instant_text(scope.complete_through),
                serde_json::to_string(&scope.gaps)?,
                timestamp_text(scope.created_at)
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Reads one recorded qualification-evidence scope by its stable name.
    pub fn evidence_scope(&self, scope_id: &str) -> Result<Option<EvidenceScopeRecord>> {
        self.connection
            .query_row(
                "SELECT scope_id, policy_version_id, calendar_context_id, covered_json, complete_through, gaps_json, created_at FROM target_evidence_scopes WHERE scope_id=?1",
                [scope_id],
                evidence_scope_record_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Reads one task's occurrences together with their optional duration
    /// evidence, ordered by due date and id.
    pub fn occurrences_with_evidence(&self, task_id: i64) -> Result<Vec<OccurrenceEvidence>> {
        let mut statement = self.connection.prepare(
            "SELECT id, task_id, due_date, completed_at, duration_seconds FROM occurrences WHERE task_id=?1 ORDER BY due_date, id",
        )?;
        let rows = statement.query_map([task_id], occurrence_evidence_from_row)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Reads occurrence facts plus one recorded evidence scope as a read-only
    /// evaluation snapshot. The snapshot identity is derived from the exact
    /// facts, coverage, policy version and calendar context, so adding a
    /// backdated fact changes the identity. No row is written.
    pub fn read_target_snapshot(&self, scope_id: &str) -> Result<Option<TargetFactSnapshot>> {
        let Some(scope) = self.evidence_scope(scope_id)? else {
            return Ok(None);
        };
        let mut statement = self.connection.prepare(
            "SELECT id, task_id, completed_at, duration_seconds FROM occurrences ORDER BY id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(OccurrenceFact {
                id: FactId::new(row.get::<_, i64>(0)?.to_string()),
                task_id: row.get(1)?,
                completed_at: parse_instant(row.get(2)?)?,
                duration_seconds: row.get(3)?,
            })
        })?;
        let facts = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        let snapshot_id = target_snapshot_id(&scope, &facts);
        let evidence = EvidenceScope {
            snapshot_id: snapshot_id.clone(),
            covered: scope.covered.clone(),
            complete_through: scope.complete_through,
            gaps: scope.gaps.clone(),
        };
        Ok(Some(TargetFactSnapshot {
            snapshot_id,
            facts,
            evidence,
        }))
    }

    /// Fetch a task by its stable ID, including archived tasks.
    pub fn get_task(&self, id: i64) -> Result<Option<Task>> {
        self.task(id)
    }

    fn task(&self, id: i64) -> Result<Option<Task>> {
        task_in_connection(&self.connection, id)
    }
}

fn validate_task(task: &Task) -> Result<()> {
    match (task.due, task.recurrence.as_ref()) {
        (None, Some(_)) => Err(StoreError::InvalidCompletion(
            "recurring task requires an initial due date",
        )),
        (Some(due), Some(rule)) if next_due(rule, due, task.anchor).is_none() => Err(
            StoreError::InvalidCompletion("recurrence cannot advance from task due date"),
        ),
        _ => Ok(()),
    }
}

fn date_text(date: Option<NaiveDate>) -> Option<String> {
    date.map(|value| value.to_string())
}
fn timestamp_text(timestamp: NaiveDateTime) -> String {
    timestamp.format("%Y-%m-%dT%H:%M:%S%.f").to_string()
}
fn advance_text(advance: AdvanceMode) -> &'static str {
    match advance {
        AdvanceMode::Anchor => "anchor",
        AdvanceMode::Slide => "slide",
    }
}

fn advance_from_text(value: String) -> rusqlite::Result<AdvanceMode> {
    match value.as_str() {
        "anchor" => Ok(AdvanceMode::Anchor),
        "slide" => Ok(AdvanceMode::Slide),
        _ => Err(conversion_error(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid recurrence advance mode",
        ))),
    }
}

fn recurrence_text(recurrence: Option<&Recurrence>) -> Result<Option<String>> {
    recurrence
        .map(serde_json::to_string)
        .transpose()
        .map_err(Into::into)
}

fn task_in_connection(connection: &Connection, id: i64) -> Result<Option<Task>> {
    connection
        .query_row(
            "SELECT id, name, due, recurrence_json, anchor, collapse, advance_mode, created_at, archived FROM tasks WHERE id=?1",
            [id],
            task_from_row,
        )
        .optional()
        .map_err(Into::into)
}

fn task_in_transaction(transaction: &Transaction<'_>, id: i64) -> Result<Option<Task>> {
    transaction
        .query_row(
            "SELECT id, name, due, recurrence_json, anchor, collapse, advance_mode, created_at, archived FROM tasks WHERE id=?1",
            [id],
            task_from_row,
        )
        .optional()
        .map_err(Into::into)
}

fn conversion_error(error: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
}

fn task_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let due: Option<String> = row.get(2)?;
    let recurrence: Option<String> = row.get(3)?;
    Ok(Task {
        id: row.get(0)?,
        name: row.get(1)?,
        due: due
            .map(|value| value.parse::<NaiveDate>().map_err(conversion_error))
            .transpose()?,
        recurrence: recurrence
            .map(|value| serde_json::from_str(&value).map_err(conversion_error))
            .transpose()?,
        anchor: row
            .get::<_, String>(4)?
            .parse::<NaiveDate>()
            .map_err(conversion_error)?,
        collapse: row.get(5)?,
        advance: advance_from_text(row.get(6)?)?,
        created_at: row
            .get::<_, String>(7)?
            .parse::<NaiveDateTime>()
            .map_err(conversion_error)?,
        archived: row.get(8)?,
    })
}

fn occurrence_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Occurrence> {
    Ok(Occurrence {
        id: row.get(0)?,
        task_id: row.get(1)?,
        due_date: row
            .get::<_, String>(2)?
            .parse::<NaiveDate>()
            .map_err(conversion_error)?,
        completed_at: row
            .get::<_, String>(3)?
            .parse::<NaiveDateTime>()
            .map_err(conversion_error)?,
    })
}

fn occurrence_evidence_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OccurrenceEvidence> {
    Ok(OccurrenceEvidence {
        occurrence: occurrence_from_row(row)?,
        duration_seconds: row.get(4)?,
    })
}

fn instant_text(timestamp: Timestamp) -> String {
    timestamp
        .naive_utc()
        .format("%Y-%m-%dT%H:%M:%S%.f")
        .to_string()
}

fn parse_instant(text: String) -> rusqlite::Result<Timestamp> {
    text.parse::<NaiveDateTime>()
        .map(|value| value.and_utc())
        .map_err(conversion_error)
}

fn invalid_text(message: &'static str) -> rusqlite::Error {
    conversion_error(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message,
    ))
}

fn window_mode_text(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Anchored => "anchored",
        WindowMode::Rolling => "rolling",
    }
}

fn window_mode_from_text(value: String) -> rusqlite::Result<WindowMode> {
    match value.as_str() {
        "anchored" => Ok(WindowMode::Anchored),
        "rolling" => Ok(WindowMode::Rolling),
        _ => Err(invalid_text("invalid target window mode")),
    }
}

fn count_mode_text(mode: CountMode) -> &'static str {
    match mode {
        CountMode::Completion => "completion",
        CountMode::DistinctDay => "distinct_day",
    }
}

fn count_mode_from_text(value: String) -> rusqlite::Result<CountMode> {
    match value.as_str() {
        "completion" => Ok(CountMode::Completion),
        "distinct_day" => Ok(CountMode::DistinctDay),
        _ => Err(invalid_text("invalid target count mode")),
    }
}

fn period_kind_text(kind: PeriodKind) -> &'static str {
    match kind {
        PeriodKind::Days { .. } => "days",
        PeriodKind::Week => "week",
        PeriodKind::Month => "month",
        PeriodKind::Year => "year",
    }
}

fn period_span(kind: PeriodKind) -> Option<u32> {
    match kind {
        PeriodKind::Days { span } => Some(span),
        _ => None,
    }
}

fn period_kind_from_text(kind: String, span: Option<u32>) -> rusqlite::Result<PeriodKind> {
    match kind.as_str() {
        "days" => span
            .map(|span| PeriodKind::Days { span })
            .ok_or_else(|| invalid_text("day periods require a positive day span")),
        "week" => Ok(PeriodKind::Week),
        "month" => Ok(PeriodKind::Month),
        "year" => Ok(PeriodKind::Year),
        _ => Err(invalid_text("invalid target period kind")),
    }
}

fn stored_target_policy_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredTargetPolicy> {
    let period_anchor: Option<String> = row.get(8)?;
    let effective_end: Option<String> = row.get(14)?;
    Ok(StoredTargetPolicy {
        policy_id: row.get(0)?,
        policy_version_id: PolicyVersionId::new(row.get::<_, String>(1)?),
        calendar_context_id: CalendarContextId::new(row.get::<_, String>(2)?),
        zone_id: row.get(3)?,
        rules_manifest_id: RulesManifestId::new(row.get::<_, String>(4)?),
        window_mode: window_mode_from_text(row.get(5)?)?,
        period_kind: period_kind_from_text(row.get(6)?, row.get(7)?)?,
        period_anchor: period_anchor.map(parse_instant).transpose()?,
        week_start: row.get(9)?,
        count_mode: count_mode_from_text(row.get(10)?)?,
        target: row.get(11)?,
        duration_threshold_seconds: row.get(12)?,
        effective_start: parse_instant(row.get(13)?)?,
        effective_end: effective_end.map(parse_instant).transpose()?,
        created_at: row
            .get::<_, String>(15)?
            .parse::<NaiveDateTime>()
            .map_err(conversion_error)?,
    })
}

fn evidence_scope_record_from_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<EvidenceScopeRecord> {
    Ok(EvidenceScopeRecord {
        scope_id: row.get(0)?,
        policy_version_id: PolicyVersionId::new(row.get::<_, String>(1)?),
        calendar_context_id: CalendarContextId::new(row.get::<_, String>(2)?),
        covered: serde_json::from_str(&row.get::<_, String>(3)?).map_err(conversion_error)?,
        complete_through: parse_instant(row.get(4)?)?,
        gaps: serde_json::from_str(&row.get::<_, String>(5)?).map_err(conversion_error)?,
        created_at: row
            .get::<_, String>(6)?
            .parse::<NaiveDateTime>()
            .map_err(conversion_error)?,
    })
}

fn policy_version_in_transaction(
    transaction: &Transaction<'_>,
    policy_version_id: &PolicyVersionId,
) -> Result<Option<StoredTargetPolicy>> {
    transaction
        .query_row(
            "SELECT policy_id, policy_version_id, calendar_context_id, zone_id, rules_manifest_id, window_mode, period_kind, period_span_days, period_anchor, week_start, count_mode, target_count, duration_threshold_seconds, effective_start, effective_end, created_at FROM target_policy_versions WHERE policy_version_id=?1",
            [policy_version_id.as_str()],
            stored_target_policy_from_row,
        )
        .optional()
        .map_err(Into::into)
}

fn evidence_scope_in_transaction(
    transaction: &Transaction<'_>,
    scope_id: &str,
) -> Result<Option<EvidenceScopeRecord>> {
    transaction
        .query_row(
            "SELECT scope_id, policy_version_id, calendar_context_id, covered_json, complete_through, gaps_json, created_at FROM target_evidence_scopes WHERE scope_id=?1",
            [scope_id],
            evidence_scope_record_from_row,
        )
        .optional()
        .map_err(Into::into)
}

fn validate_target_policy(version: &StoredTargetPolicy) -> Result<()> {
    if version.policy_id.trim().is_empty() || version.policy_version_id.as_str().is_empty() {
        return Err(StoreError::InvalidTargetPolicy(
            "policy identity and version identity must not be empty",
        ));
    }
    if version.calendar_context_id.as_str().is_empty() {
        return Err(StoreError::InvalidTargetPolicy(
            "calendar context identity must not be empty",
        ));
    }
    if version.target == 0 {
        return Err(StoreError::InvalidTargetPolicy(
            "target must be within 1..=4294967295",
        ));
    }
    if let PeriodKind::Days { span } = version.period_kind {
        if span == 0 {
            return Err(StoreError::InvalidTargetPolicy(
                "day span must be within 1..=4294967295",
            ));
        }
    }
    if version.period_kind == PeriodKind::Week && version.week_start.is_none() {
        return Err(StoreError::InvalidTargetPolicy(
            "calendar-week policies require an explicit week start",
        ));
    }
    if version.week_start.is_some_and(|week_start| week_start > 6) {
        return Err(StoreError::InvalidTargetPolicy(
            "week start must be within 0..=6",
        ));
    }
    if version.window_mode == WindowMode::Anchored && version.period_anchor.is_none() {
        return Err(StoreError::InvalidTargetPolicy(
            "anchored policies require a period anchor",
        ));
    }
    if version.window_mode == WindowMode::Rolling && version.period_anchor.is_some() {
        return Err(StoreError::InvalidTargetPolicy(
            "rolling policies carry no period anchor",
        ));
    }
    if let Some(end) = version.effective_end {
        if end <= version.effective_start {
            return Err(StoreError::InvalidTargetPolicy(
                "effective interval must be positive",
            ));
        }
    }
    for timestamp in std::iter::once(version.effective_start).chain(version.effective_end) {
        if !(1..=9999).contains(&timestamp.year()) {
            return Err(StoreError::InvalidTargetPolicy(
                "timestamps must be within years 0001-9999",
            ));
        }
    }
    Ok(())
}

fn push_field(buffer: &mut String, value: &str) {
    buffer.push_str(value);
    buffer.push('\u{1f}');
}

fn instant_rfc3339(timestamp: Timestamp) -> String {
    timestamp.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// Deterministic content identity for one evaluation snapshot. It binds the
/// exact occurrence facts, coverage, policy-version identity and calendar
/// context, so a backdated fact yields a different snapshot identity.
fn target_snapshot_id(scope: &EvidenceScopeRecord, facts: &[OccurrenceFact]) -> SnapshotId {
    let mut canonical = String::new();
    push_field(&mut canonical, "litany-target-snapshot-v1");
    push_field(&mut canonical, scope.policy_version_id.as_str());
    push_field(&mut canonical, scope.calendar_context_id.as_str());
    push_field(&mut canonical, &instant_rfc3339(scope.complete_through));
    for interval in &scope.covered {
        push_field(&mut canonical, &instant_rfc3339(interval.start));
        push_field(&mut canonical, &instant_rfc3339(interval.end));
    }
    push_field(&mut canonical, "gaps");
    for gap in &scope.gaps {
        push_field(&mut canonical, &instant_rfc3339(gap.start));
        push_field(&mut canonical, &instant_rfc3339(gap.end));
    }
    push_field(&mut canonical, "facts");
    for fact in facts {
        push_field(&mut canonical, fact.id.as_str());
        push_field(&mut canonical, &fact.task_id.to_string());
        push_field(&mut canonical, &instant_rfc3339(fact.completed_at));
        match fact.duration_seconds {
            Some(duration) => push_field(&mut canonical, &duration.to_string()),
            None => push_field(&mut canonical, "unknown"),
        }
    }
    SnapshotId::new(format!("snap-{:032x}", fnv1a_128(canonical.as_bytes())))
}

fn fnv1a_128(bytes: &[u8]) -> u128 {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for byte in bytes {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, NaiveDateTime};
    use litany_core::{Recurrence, Task};

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }
    fn time(year: i32, month: u32, day: u32) -> NaiveDateTime {
        date(year, month, day).and_hms_opt(12, 0, 0).unwrap()
    }
    fn task(due: Option<NaiveDate>, recurrence: Option<Recurrence>) -> Task {
        Task {
            id: 0,
            name: "wash teeth".into(),
            due,
            recurrence,
            anchor: date(2026, 1, 31),
            collapse: false,
            advance: AdvanceMode::Anchor,
            created_at: time(2026, 1, 1),
            archived: false,
        }
    }

    #[test]
    fn create_complete_and_relist_round_trip() {
        let mut store = Store::open_in_memory().unwrap();
        let task = store
            .create_task(&task(
                Some(date(2026, 9, 23)),
                Some(Recurrence::Weekly { weekday: Some(2) }),
            ))
            .unwrap();
        let occurrence = store
            .record_occurrence(task.id, date(2026, 9, 23), time(2026, 9, 24))
            .unwrap();
        assert_eq!(occurrence.due_date, date(2026, 9, 23));
        let listed = store.list_tasks(Some(date(2026, 9, 30))).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].due, Some(date(2026, 9, 30)));
        assert_eq!(store.occurrences_for_task(task.id).unwrap().len(), 1);
    }

    #[test]
    fn monthly_completion_advances_from_satisfied_due_and_clamps() {
        let mut store = Store::open_in_memory().unwrap();
        let task = store
            .create_task(&task(
                Some(date(2026, 1, 31)),
                Some(Recurrence::Monthly { day: Some(31) }),
            ))
            .unwrap();
        store
            .record_occurrence(task.id, date(2026, 1, 31), time(2026, 2, 4))
            .unwrap();
        assert_eq!(
            store.list_tasks(None).unwrap()[0].due,
            Some(date(2026, 2, 28))
        );
    }

    #[test]
    fn failed_next_due_rolls_back_occurrence() {
        let mut store = Store::open_in_memory().unwrap();
        let task = store
            .create_task(&task(
                Some(NaiveDate::MAX.pred_opt().unwrap()),
                Some(Recurrence::Daily),
            ))
            .unwrap();
        // Simulate a legacy database row at the representable date boundary.
        store
            .connection
            .execute(
                "UPDATE tasks SET due=?1 WHERE id=?2",
                [NaiveDate::MAX.to_string(), task.id.to_string()],
            )
            .unwrap();
        assert!(matches!(
            store.record_occurrence(
                task.id,
                NaiveDate::MAX,
                NaiveDate::MAX.and_hms_opt(0, 0, 0).unwrap()
            ),
            Err(StoreError::UnrepresentableNextDue)
        ));
        assert!(store.occurrences_for_task(task.id).unwrap().is_empty());
    }

    #[test]
    fn invalid_recurring_tasks_are_rejected() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(matches!(
            store.create_task(&task(None, Some(Recurrence::Daily))),
            Err(StoreError::InvalidCompletion(_))
        ));
    }

    #[test]
    fn archive_filters_name_search_and_unarchive_preserve_task_and_history() {
        let mut store = Store::open_in_memory().unwrap();
        let mut matched_input = task(Some(date(2026, 11, 1)), None);
        matched_input.name = "Routine 100%_Done".into();
        let matched = store.create_task(&matched_input).unwrap();
        store
            .record_occurrence(matched.id, date(2026, 11, 1), time(2026, 11, 1))
            .unwrap();
        store.archive_task(matched.id).unwrap();

        let mut active_input = task(Some(date(2026, 11, 2)), None);
        active_input.name = "Routine 100xyDone".into();
        let active = store.create_task(&active_input).unwrap();

        let default = store.list_tasks(None).unwrap();
        let default_ids = default.iter().map(|task| task.id).collect::<Vec<_>>();
        assert_eq!(default_ids, vec![active.id]);
        let explicit_active = store
            .list_tasks_with_filters(None, SatisfactionFilter::All, ArchivedFilter::Active, None)
            .unwrap();
        assert_eq!(
            explicit_active
                .iter()
                .map(|task| task.id)
                .collect::<Vec<_>>(),
            default_ids
        );

        let archived = store
            .list_tasks_with_filters(
                None,
                SatisfactionFilter::All,
                ArchivedFilter::Archived,
                None,
            )
            .unwrap();
        assert_eq!(
            archived.iter().map(|task| task.id).collect::<Vec<_>>(),
            vec![matched.id]
        );
        let all = store
            .list_tasks_with_filters(None, SatisfactionFilter::All, ArchivedFilter::All, None)
            .unwrap();
        assert_eq!(
            all.iter().map(|task| task.id).collect::<Vec<_>>(),
            vec![matched.id, active.id]
        );

        let literal = store
            .list_tasks_with_filters(
                None,
                SatisfactionFilter::All,
                ArchivedFilter::All,
                Some("%_"),
            )
            .unwrap();
        assert_eq!(
            literal.iter().map(|task| task.id).collect::<Vec<_>>(),
            vec![matched.id]
        );
        let case_insensitive = store
            .list_tasks_with_filters(
                None,
                SatisfactionFilter::All,
                ArchivedFilter::All,
                Some("rOuTiNe"),
            )
            .unwrap();
        assert_eq!(case_insensitive.len(), 2);
        assert!(case_insensitive
            .iter()
            .all(|task| task.name.to_lowercase().contains("routine")));

        let history_before = store.occurrences_for_task(matched.id).unwrap();
        let archived_task = store.get_task(matched.id).unwrap().unwrap();
        assert!(archived_task.archived);
        let first = store.unarchive_task(matched.id).unwrap().unwrap();
        let second = store.unarchive_task(matched.id).unwrap().unwrap();
        assert!(!first.archived);
        assert_eq!(first.name, archived_task.name);
        assert_eq!(first.due, archived_task.due);
        assert_eq!(first.anchor, archived_task.anchor);
        assert_eq!(first.recurrence, archived_task.recurrence);
        assert_eq!(first.collapse, archived_task.collapse);
        assert_eq!(first.advance, archived_task.advance);
        assert_eq!(first.created_at, archived_task.created_at);
        assert_eq!(second.name, first.name);
        assert_eq!(second.due, first.due);
        assert!(!second.archived);
        assert_eq!(
            serde_json::to_value(store.occurrences_for_task(matched.id).unwrap()).unwrap(),
            serde_json::to_value(history_before).unwrap()
        );
        assert!(store.unarchive_task(i64::MAX).unwrap().is_none());
    }

    #[test]
    fn foreign_key_enforcement_rejects_orphan_occurrences() {
        let store = Store::open_in_memory().unwrap();
        let result = store.connection.execute(
            "INSERT INTO occurrences (task_id, due_date, completed_at) VALUES (999, '2026-01-01', '2026-01-01T00:00:00')",
            [],
        );
        assert!(matches!(result, Err(rusqlite::Error::SqliteFailure(_, _))));
    }

    #[test]
    fn collapse_records_only_the_latest_satisfied_daily_due() {
        let mut store = Store::open_in_memory().unwrap();
        let mut input = task(Some(date(2026, 11, 1)), Some(Recurrence::Daily));
        input.anchor = date(2026, 11, 1);
        input.collapse = true;
        let created = store.create_task(&input).unwrap();
        let completed_at = date(2026, 11, 5).and_hms_opt(23, 59, 12).unwrap();

        let occurrence = store
            .record_occurrence(created.id, date(2026, 11, 1), completed_at)
            .unwrap();
        assert_eq!(occurrence.due_date, date(2026, 11, 5));
        assert_eq!(occurrence.completed_at, completed_at);
        let history = store.occurrences_for_task(created.id).unwrap();
        assert_eq!(history.len(), 1, "missed dates must not be backfilled");
        assert_eq!(history[0].due_date, date(2026, 11, 5));
        let stored = store.get_task(created.id).unwrap().unwrap();
        assert_eq!(stored.due, Some(date(2026, 11, 6)));
        assert!(stored.collapse);
        assert_eq!(stored.advance, AdvanceMode::Anchor);
    }

    #[test]
    fn slide_month_collapse_uses_completion_day_and_persists_across_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("litany.db");
        let mut input = task(
            Some(date(2026, 1, 31)),
            Some(Recurrence::Monthly { day: Some(31) }),
        );
        input.collapse = true;
        input.advance = AdvanceMode::Slide;
        let created = {
            let mut store = Store::open(&database).unwrap();
            let created = store.create_task(&input).unwrap();
            let completed_at = date(2026, 4, 30).and_hms_opt(7, 8, 9).unwrap();
            let occurrence = store
                .record_occurrence(created.id, date(2026, 1, 31), completed_at)
                .unwrap();
            assert_eq!(occurrence.due_date, date(2026, 4, 28));
            created
        };

        let reopened = Store::open(&database).unwrap();
        let stored = reopened.get_task(created.id).unwrap().unwrap();
        assert_eq!(stored.due, Some(date(2026, 5, 30)));
        assert!(stored.collapse);
        assert_eq!(stored.advance, AdvanceMode::Slide);
        let history = reopened.occurrences_for_task(created.id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].due_date, date(2026, 4, 28));
        assert_eq!(
            history[0].completed_at,
            date(2026, 4, 30).and_hms_opt(7, 8, 9).unwrap()
        );
    }

    #[test]
    fn advance_mode_does_not_enable_collapse_and_early_completion_consumes_one_step() {
        let mut store = Store::open_in_memory().unwrap();
        let mut stacking = task(Some(date(2026, 11, 1)), Some(Recurrence::Daily));
        stacking.anchor = date(2026, 11, 1);
        stacking.advance = AdvanceMode::Slide;
        let created = store.create_task(&stacking).unwrap();
        let occurrence = store
            .record_occurrence(
                created.id,
                date(2026, 11, 1),
                date(2026, 11, 5).and_hms_opt(12, 0, 0).unwrap(),
            )
            .unwrap();
        assert_eq!(occurrence.due_date, date(2026, 11, 1));
        assert_eq!(
            store.get_task(created.id).unwrap().unwrap().due,
            Some(date(2026, 11, 2))
        );

        let mut early = task(Some(date(2026, 11, 1)), Some(Recurrence::Daily));
        early.anchor = date(2026, 11, 1);
        early.collapse = true;
        early.advance = AdvanceMode::Slide;
        let early = store.create_task(&early).unwrap();
        let occurrence = store
            .record_occurrence(
                early.id,
                date(2026, 11, 1),
                date(2026, 10, 31).and_hms_opt(12, 0, 0).unwrap(),
            )
            .unwrap();
        assert_eq!(occurrence.due_date, date(2026, 11, 1));
        assert_eq!(
            store.get_task(early.id).unwrap().unwrap().due,
            Some(date(2026, 11, 2))
        );

        let mut monthly = task(
            Some(date(2026, 1, 31)),
            Some(Recurrence::Monthly { day: Some(31) }),
        );
        monthly.anchor = date(2026, 1, 31);
        monthly.collapse = true;
        monthly.advance = AdvanceMode::Slide;
        let monthly = store.create_task(&monthly).unwrap();
        let occurrence = store
            .record_occurrence(
                monthly.id,
                date(2026, 1, 31),
                date(2026, 1, 15).and_hms_opt(12, 0, 0).unwrap(),
            )
            .unwrap();
        assert_eq!(occurrence.due_date, date(2026, 1, 31));
        assert_eq!(
            store.get_task(monthly.id).unwrap().unwrap().due,
            Some(date(2026, 2, 28)),
            "early completion preserves the legacy step from the outstanding due"
        );
    }

    #[test]
    fn completion_uses_utc_date_boundary_for_overdue_and_on_time_collapses() {
        let mut store = Store::open_in_memory().unwrap();
        let mut input = task(Some(date(2026, 11, 1)), Some(Recurrence::Daily));
        input.anchor = date(2026, 11, 1);
        input.collapse = true;
        let created = store.create_task(&input).unwrap();

        let before_midnight = date(2026, 11, 4).and_hms_opt(23, 59, 59).unwrap();
        let first = store
            .record_occurrence(created.id, date(2026, 11, 1), before_midnight)
            .unwrap();
        assert_eq!(first.due_date, date(2026, 11, 4));
        assert_eq!(first.completed_at, before_midnight);

        let after_midnight = date(2026, 11, 5).and_hms_opt(0, 0, 1).unwrap();
        let second = store
            .record_occurrence(created.id, date(2026, 11, 5), after_midnight)
            .unwrap();
        assert_eq!(second.due_date, date(2026, 11, 5));
        assert_eq!(second.completed_at, after_midnight);
        assert_eq!(
            store
                .occurrences_for_task(created.id)
                .unwrap()
                .iter()
                .map(|row| row.due_date)
                .collect::<Vec<_>>(),
            vec![date(2026, 11, 4), date(2026, 11, 5)]
        );
    }

    #[test]
    fn satisfaction_filters_use_exact_current_due_occurrences_without_hiding_recurring_tasks() {
        let mut store = Store::open_in_memory().unwrap();
        let satisfied = store
            .create_task(&task(Some(date(2026, 11, 1)), None))
            .unwrap();
        store
            .record_occurrence(satisfied.id, date(2026, 11, 1), time(2026, 11, 10))
            .unwrap();

        let same_date_different_task = store
            .create_task(&task(Some(date(2026, 11, 1)), None))
            .unwrap();
        let unsatisfied = store
            .create_task(&task(Some(date(2026, 11, 2)), None))
            .unwrap();

        let changed_due = store
            .create_task(&task(Some(date(2026, 11, 3)), None))
            .unwrap();
        store
            .record_occurrence(changed_due.id, date(2026, 11, 3), time(2026, 11, 3))
            .unwrap();
        let mut changed_due_task = store.get_task(changed_due.id).unwrap().unwrap();
        changed_due_task.due = Some(date(2026, 11, 4));
        store.update_task(&changed_due_task).unwrap();

        let wrong_occurrence_date = store
            .create_task(&task(Some(date(2026, 11, 5)), None))
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO occurrences (task_id, due_date, completed_at) VALUES (?1, ?2, ?3)",
                params![
                    wrong_occurrence_date.id,
                    date(2026, 11, 4).to_string(),
                    timestamp_text(time(2026, 11, 5))
                ],
            )
            .unwrap();

        let duplicate_history = store
            .create_task(&task(Some(date(2026, 11, 6)), None))
            .unwrap();
        store
            .record_occurrence(duplicate_history.id, date(2026, 11, 6), time(2026, 11, 6))
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO occurrences (task_id, due_date, completed_at) VALUES (?1, ?2, ?3)",
                params![
                    duplicate_history.id,
                    date(2026, 11, 6).to_string(),
                    timestamp_text(time(2026, 11, 7))
                ],
            )
            .unwrap();

        let recurring = store
            .create_task(&task(Some(date(2026, 11, 7)), Some(Recurrence::Daily)))
            .unwrap();
        store
            .record_occurrence(recurring.id, date(2026, 11, 7), time(2026, 11, 7))
            .unwrap();
        assert_eq!(
            store.get_task(recurring.id).unwrap().unwrap().due,
            Some(date(2026, 11, 8))
        );

        let inconsistent_recurring = store
            .create_task(&task(Some(date(2026, 11, 9)), Some(Recurrence::Daily)))
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO occurrences (task_id, due_date, completed_at) VALUES (?1, ?2, ?3)",
                params![
                    inconsistent_recurring.id,
                    date(2026, 11, 9).to_string(),
                    timestamp_text(time(2026, 11, 9))
                ],
            )
            .unwrap();

        let future_satisfied = store
            .create_task(&task(Some(date(2026, 11, 11)), None))
            .unwrap();
        store
            .record_occurrence(future_satisfied.id, date(2026, 11, 11), time(2026, 11, 9))
            .unwrap();

        let null_due = store.create_task(&task(None, None)).unwrap();
        let archived = store
            .create_task(&task(Some(date(2026, 11, 12)), None))
            .unwrap();
        store.archive_task(archived.id).unwrap();

        let all = store.list_tasks(None).unwrap();
        let all_ids = all.iter().map(|task| task.id).collect::<Vec<_>>();
        assert_eq!(
            all_ids,
            vec![
                satisfied.id,
                same_date_different_task.id,
                unsatisfied.id,
                changed_due.id,
                wrong_occurrence_date.id,
                duplicate_history.id,
                recurring.id,
                inconsistent_recurring.id,
                future_satisfied.id,
                null_due.id,
            ]
        );

        let satisfied_ids = store
            .list_tasks_with_satisfaction(None, SatisfactionFilter::Satisfied)
            .unwrap()
            .iter()
            .map(|task| task.id)
            .collect::<Vec<_>>();
        assert_eq!(
            satisfied_ids,
            vec![satisfied.id, duplicate_history.id, future_satisfied.id]
        );

        let unsatisfied_ids = store
            .list_tasks_with_satisfaction(None, SatisfactionFilter::Unsatisfied)
            .unwrap()
            .iter()
            .map(|task| task.id)
            .collect::<Vec<_>>();
        assert_eq!(
            unsatisfied_ids,
            vec![
                same_date_different_task.id,
                unsatisfied.id,
                changed_due.id,
                wrong_occurrence_date.id,
                recurring.id,
                inconsistent_recurring.id,
                null_due.id,
            ]
        );

        let due_as_of_november_3 = store
            .list_tasks_with_satisfaction(Some(date(2026, 11, 3)), SatisfactionFilter::Unsatisfied)
            .unwrap();
        assert_eq!(
            due_as_of_november_3
                .iter()
                .map(|task| task.id)
                .collect::<Vec<_>>(),
            vec![same_date_different_task.id, unsatisfied.id]
        );
        assert!(due_as_of_november_3
            .iter()
            .all(|task| task.due.is_some_and(|due| due <= date(2026, 11, 3))));

        assert_eq!(
            store.occurrences_for_task(satisfied.id).unwrap().len(),
            1,
            "listing must not mutate completion history"
        );
        assert_eq!(
            store
                .occurrences_for_task(duplicate_history.id)
                .unwrap()
                .len(),
            2,
            "duplicate matching occurrence rows still produce one task row"
        );
        assert_eq!(
            store.occurrences_for_task(recurring.id).unwrap()[0].due_date,
            date(2026, 11, 7),
            "recurring history remains unchanged"
        );
    }

    #[test]
    fn migration_applies_v3_and_preserves_legacy_rows_with_stacking_anchor_defaults() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA_V0).unwrap();
        connection.execute(
            "INSERT INTO tasks (id, name, due, recurrence_json, anchor, created_at, archived) VALUES (7, 'legacy', '2026-11-01', '{\"kind\":\"daily\"}', '2026-11-01', '2026-10-01T00:00:00', 0)",
            [],
        ).unwrap();
        connection.execute(
            "INSERT INTO occurrences (task_id, due_date, completed_at) VALUES (7, '2026-10-31', '2026-10-31T12:00:00')",
            [],
        ).unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        let mut store = Store { connection };

        store.migrate().unwrap();
        let version: u32 = store
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 3);
        let legacy = store.get_task(7).unwrap().unwrap();
        assert!(!legacy.collapse);
        assert_eq!(legacy.advance, AdvanceMode::Anchor);
        let history = store.occurrences_for_task(7).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].due_date, date(2026, 10, 31));
    }
}

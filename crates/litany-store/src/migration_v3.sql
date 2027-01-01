-- Litany slice D: immutable target-policy versions, per-occurrence duration
-- evidence and optional qualification-evidence scope storage.
--
-- Additive only. Every existing task and occurrence row keeps its current
-- values; an absent duration stays NULL (never zero), and historical policy
-- versions are never reinterpreted in place.

CREATE TABLE target_policy_versions (
    id                         INTEGER PRIMARY KEY,
    policy_id                  TEXT NOT NULL,
    policy_version_id          TEXT NOT NULL,
    calendar_context_id        TEXT NOT NULL,
    zone_id                    TEXT NOT NULL,
    rules_manifest_id          TEXT NOT NULL,
    window_mode                TEXT NOT NULL CHECK (window_mode IN ('anchored', 'rolling')),
    period_kind                TEXT NOT NULL CHECK (period_kind IN ('days', 'week', 'month', 'year')),
    period_span_days           INTEGER CHECK (period_span_days IS NULL OR period_span_days BETWEEN 1 AND 4294967295),
    period_anchor              TEXT,
    week_start                 INTEGER CHECK (week_start IS NULL OR week_start BETWEEN 0 AND 6),
    count_mode                 TEXT NOT NULL CHECK (count_mode IN ('completion', 'distinct_day')),
    target_count               INTEGER NOT NULL CHECK (target_count BETWEEN 1 AND 4294967295),
    duration_threshold_seconds INTEGER CHECK (duration_threshold_seconds IS NULL OR duration_threshold_seconds BETWEEN 0 AND 4294967295),
    effective_start            TEXT NOT NULL,
    effective_end              TEXT,
    created_at                 TEXT NOT NULL,
    CHECK ((period_kind = 'days') = (period_span_days IS NOT NULL)),
    CHECK (window_mode <> 'anchored' OR period_anchor IS NOT NULL),
    CHECK (window_mode <> 'rolling' OR period_anchor IS NULL),
    CHECK (period_kind <> 'week' OR week_start IS NOT NULL),
    CHECK (effective_end IS NULL OR effective_end > effective_start),
    UNIQUE (policy_version_id)
);

CREATE INDEX target_policy_versions_policy
    ON target_policy_versions(policy_id, effective_start);

-- A policy edit is a new version row; a historical version is immutable.
CREATE TRIGGER target_policy_versions_no_update
BEFORE UPDATE ON target_policy_versions
BEGIN
    SELECT RAISE(ABORT, 'target policy versions are immutable; create a new version');
END;

CREATE TRIGGER target_policy_versions_no_delete
BEFORE DELETE ON target_policy_versions
BEGIN
    SELECT RAISE(ABORT, 'target policy versions are immutable; create a new version');
END;

-- REPLACE resolves a conflict by deleting the offending row before inserting
-- the new one, and a DELETE trigger fires during that phase only when
-- `recursive_triggers` is enabled (OFF by default). Reject any insert whose
-- identity already exists so `INSERT OR REPLACE` cannot rewrite history.
CREATE TRIGGER target_policy_versions_no_replace
BEFORE INSERT ON target_policy_versions
WHEN EXISTS (
    SELECT 1
    FROM target_policy_versions
    WHERE policy_version_id = NEW.policy_version_id
       OR (NEW.id IS NOT NULL AND id = NEW.id)
)
BEGIN
    SELECT RAISE(ABORT, 'target policy versions are insert-only; an existing version cannot be replaced');
END;

-- Nullable per-occurrence duration evidence in whole seconds. NULL means the
-- duration is genuinely unknown; a known zero is stored as 0.
ALTER TABLE occurrences
    ADD COLUMN duration_seconds INTEGER
    CHECK (duration_seconds IS NULL OR duration_seconds BETWEEN 0 AND 4294967295);

-- Optional qualification-evidence scope bound to one immutable policy version
-- and calendar context. The scope is insert-only historical evidence.
CREATE TABLE target_evidence_scopes (
    id                  INTEGER PRIMARY KEY,
    scope_id            TEXT NOT NULL,
    policy_version_id   TEXT NOT NULL REFERENCES target_policy_versions(policy_version_id),
    calendar_context_id TEXT NOT NULL,
    covered_json        TEXT NOT NULL,
    complete_through    TEXT NOT NULL,
    gaps_json           TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    UNIQUE (scope_id)
);

CREATE TRIGGER target_evidence_scopes_no_update
BEFORE UPDATE ON target_evidence_scopes
BEGIN
    SELECT RAISE(ABORT, 'evidence scopes are immutable; record a new scope');
END;

CREATE TRIGGER target_evidence_scopes_no_delete
BEFORE DELETE ON target_evidence_scopes
BEGIN
    SELECT RAISE(ABORT, 'evidence scopes are immutable; record a new scope');
END;

-- Same REPLACE bypass as the policy-version table: guard the insert phase so
-- an existing scope identity can never be deleted-and-replaced.
CREATE TRIGGER target_evidence_scopes_no_replace
BEFORE INSERT ON target_evidence_scopes
WHEN EXISTS (
    SELECT 1
    FROM target_evidence_scopes
    WHERE scope_id = NEW.scope_id
       OR (NEW.id IS NOT NULL AND id = NEW.id)
)
BEGIN
    SELECT RAISE(ABORT, 'evidence scopes are insert-only; an existing scope cannot be replaced');
END;

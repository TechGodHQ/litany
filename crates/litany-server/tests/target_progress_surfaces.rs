//! Slice F acceptance: one persisted synthetic fixture read back through the
//! four generated surfaces.
//!
//! Each test drives the actual generated HTTP route, an actual `litany-cli`
//! process with `LITANY_DB`, MCP `tools/call` over the merged loopback `/mcp`
//! listener, and node against the committed generated TypeScript client. The
//! fixtures assert half-open membership at the exact evaluated start and cutoff,
//! the explicit-selection identity refusal, and reopen determinism. Every
//! fixture is an isolated temp-directory SQLite database; no live or shared
//! database is opened.

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use chrono::{NaiveDate, NaiveDateTime};
use litany_core::target::{
    CalendarContextId, CountMode, PeriodKind, PolicyVersionId, RulesManifestId, Timestamp,
    WindowMode,
};
use litany_core::{AdvanceMode, Task};
use litany_server::generated::GeneratedOperationInput;
use litany_server::{
    execute_operation, http_router, mcp_http_router, AppState, GENERATED_MCP_JSON,
    GENERATED_TS_CLIENT,
};
use litany_store::{EvidenceScopeRecord, Store, StoredTargetPolicy};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

const CONTEXT: &str = "cal-utc-1";
const MANIFEST: &str = "iana-tzif-2026f-main-1";
const ANCHORED_VERSION: &str = "surface-anchored-v1";
const ANCHORED_SCOPE: &str = "surface-anchored-scope";
const ROLLING_VERSION: &str = "surface-rolling-v1";
const ROLLING_SCOPE: &str = "surface-rolling-scope";
const ANCHORED_CUTOFF: &str = "2026-11-03T12:00:00";
const ROLLING_CUTOFF: &str = "2026-11-04T00:00:00";
const MISMATCHED_CONTEXT: &str = "cal-wrong-surface";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const PROTOCOL_VERSION: &str = "2026-07-28";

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

fn task_input() -> Task {
    Task {
        id: 0,
        name: "surface-target".into(),
        due: None,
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
    period_anchor: Option<&str>,
    target: u32,
) -> StoredTargetPolicy {
    StoredTargetPolicy {
        policy_id: policy_id.to_owned(),
        policy_version_id: PolicyVersionId::from(version),
        calendar_context_id: CalendarContextId::from(CONTEXT),
        zone_id: "UTC".to_owned(),
        rules_manifest_id: RulesManifestId::from(MANIFEST),
        window_mode,
        period_kind: PeriodKind::Days { span: 3 },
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

/// Seed the contract's anchored three-date and rolling three-date spans on one
/// synthetic task. The facts include one occurrence at the exact evaluated
/// start (counted), one at the anchored cutoff/rolling period end and one at
/// the rolling cutoff (both excluded by the half-open intervals).
fn seed_fixture(database: &Path) -> i64 {
    let anchored = stored_policy(
        ANCHORED_VERSION,
        "surface-anchored",
        WindowMode::Anchored,
        Some("2026-11-01T00:00:00Z"),
        2,
    );
    let rolling = stored_policy(
        ROLLING_VERSION,
        "surface-rolling",
        WindowMode::Rolling,
        None,
        5,
    );

    let mut store = Store::open(database).expect("open synthetic database");
    store
        .create_target_policy_version(&anchored)
        .expect("insert anchored policy version");
    store
        .create_target_policy_version(&rolling)
        .expect("insert rolling policy version");
    store
        .create_evidence_scope(&evidence_scope(
            ANCHORED_SCOPE,
            &anchored,
            "2026-11-03T12:00:00Z",
        ))
        .expect("insert anchored evidence scope");
    store
        .create_evidence_scope(&evidence_scope(
            ROLLING_SCOPE,
            &rolling,
            "2026-11-04T00:00:00Z",
        ))
        .expect("insert rolling evidence scope");
    let task = store
        .create_task(&task_input())
        .expect("create synthetic task");
    drop(store);

    let occurrences = [
        ("2026-11-01T00:00:00Z", date(2026, 11, 1)),
        ("2026-11-01T10:00:00Z", date(2026, 11, 1)),
        ("2026-11-01T11:00:00Z", date(2026, 11, 1)),
        ("2026-11-03T12:00:00Z", date(2026, 11, 3)),
        ("2026-11-04T00:00:00Z", date(2026, 11, 4)),
    ];
    for (completed_at, due) in occurrences {
        let mut store = Store::open(database).expect("reopen synthetic database");
        store
            .record_occurrence_with_duration(task.id, due, ts(completed_at).naive_utc(), None)
            .expect("record synthetic occurrence");
    }
    task.id
}

#[derive(Clone, Copy)]
struct SurfaceRequest {
    task_id: i64,
    as_of: &'static str,
    policy_version_id: &'static str,
    window_selector: &'static str,
    period_index: Option<&'static str>,
    calendar_context_id: &'static str,
    evidence_scope_id: &'static str,
}

impl SurfaceRequest {
    fn generated_input(&self) -> GeneratedOperationInput {
        let mut path = BTreeMap::new();
        path.insert("task_id".to_owned(), self.task_id.to_string());
        let mut query = BTreeMap::new();
        query.insert("as_of".to_owned(), self.as_of.to_owned());
        query.insert(
            "policy_version_id".to_owned(),
            self.policy_version_id.to_owned(),
        );
        query.insert(
            "window_selector".to_owned(),
            self.window_selector.to_owned(),
        );
        query.insert(
            "calendar_context_id".to_owned(),
            self.calendar_context_id.to_owned(),
        );
        query.insert(
            "evidence_scope_id".to_owned(),
            self.evidence_scope_id.to_owned(),
        );
        if let Some(index) = self.period_index {
            query.insert("period_index".to_owned(), index.to_owned());
        }
        GeneratedOperationInput {
            path,
            query,
            body: Value::Null,
        }
    }

    fn http_path(&self) -> String {
        let mut path = format!(
            "/tasks/{}/target-progress?as_of={}&policy_version_id={}&window_selector={}&calendar_context_id={}&evidence_scope_id={}",
            self.task_id,
            self.as_of,
            self.policy_version_id,
            self.window_selector,
            self.calendar_context_id,
            self.evidence_scope_id
        );
        if let Some(index) = self.period_index {
            path.push_str("&period_index=");
            path.push_str(index);
        }
        path
    }

    fn cli_args(&self) -> Vec<String> {
        let mut args = vec![
            "target-progress".to_owned(),
            self.task_id.to_string(),
            "--as-of".to_owned(),
            self.as_of.to_owned(),
            "--policy-version-id".to_owned(),
            self.policy_version_id.to_owned(),
            "--window-selector".to_owned(),
            self.window_selector.to_owned(),
            "--calendar-context-id".to_owned(),
            self.calendar_context_id.to_owned(),
            "--evidence-scope-id".to_owned(),
            self.evidence_scope_id.to_owned(),
        ];
        if let Some(index) = self.period_index {
            args.push("--period-index".to_owned());
            args.push(index.to_owned());
        }
        args
    }

    fn arguments(&self) -> Value {
        let mut arguments = serde_json::Map::new();
        arguments.insert("task_id".to_owned(), json!(self.task_id.to_string()));
        arguments.insert("as_of".to_owned(), json!(self.as_of));
        arguments.insert(
            "policy_version_id".to_owned(),
            json!(self.policy_version_id),
        );
        arguments.insert("window_selector".to_owned(), json!(self.window_selector));
        arguments.insert(
            "calendar_context_id".to_owned(),
            json!(self.calendar_context_id),
        );
        arguments.insert(
            "evidence_scope_id".to_owned(),
            json!(self.evidence_scope_id),
        );
        if let Some(index) = self.period_index {
            arguments.insert("period_index".to_owned(), json!(index));
        }
        Value::Object(arguments)
    }
}

fn anchored_request(task_id: i64) -> SurfaceRequest {
    SurfaceRequest {
        task_id,
        as_of: ANCHORED_CUTOFF,
        policy_version_id: ANCHORED_VERSION,
        window_selector: "anchored_containing_cutoff",
        period_index: None,
        calendar_context_id: CONTEXT,
        evidence_scope_id: ANCHORED_SCOPE,
    }
}

fn rolling_request(task_id: i64) -> SurfaceRequest {
    SurfaceRequest {
        task_id,
        as_of: ROLLING_CUTOFF,
        policy_version_id: ROLLING_VERSION,
        window_selector: "rolling_lookback",
        period_index: None,
        calendar_context_id: CONTEXT,
        evidence_scope_id: ROLLING_SCOPE,
    }
}

fn mismatched_request(task_id: i64) -> SurfaceRequest {
    SurfaceRequest {
        task_id,
        as_of: ANCHORED_CUTOFF,
        policy_version_id: ANCHORED_VERSION,
        window_selector: "anchored_period",
        period_index: Some("0"),
        calendar_context_id: MISMATCHED_CONTEXT,
        evidence_scope_id: ANCHORED_SCOPE,
    }
}

fn anchored_expected_literal() -> Value {
    json!({
        "policy_version_id": ANCHORED_VERSION,
        "calendar_context_id": CONTEXT,
        "rules_manifest_id": MANIFEST,
        "count_mode": "completion",
        "target": 2,
        "cutoff": "2026-11-03T12:00:00Z",
        "nominal_start": "2026-11-01T00:00:00Z",
        "nominal_end": "2026-11-04T00:00:00Z",
        "effective_start": "2026-10-01T00:00:00Z",
        "effective_end": null,
        "evaluated_start": "2026-11-01T00:00:00Z",
        "evaluated_end": "2026-11-03T12:00:00Z",
        "period_index": 0,
        "capacity": 3,
        "known_count": 3,
        "upper_count": 3,
        "count_exact": true,
        "remaining_lower_bound": 0,
        "remaining_upper_bound": 0,
        "remaining_exact": true,
        "verdict": "satisfied",
        "unknown_duration_count": 0,
        "gaps": [],
        "partiality": null,
    })
}

fn rolling_expected_literal() -> Value {
    json!({
        "policy_version_id": ROLLING_VERSION,
        "calendar_context_id": CONTEXT,
        "rules_manifest_id": MANIFEST,
        "count_mode": "completion",
        "target": 5,
        "cutoff": "2026-11-04T00:00:00Z",
        "nominal_start": "2026-11-01T00:00:00Z",
        "nominal_end": "2026-11-04T00:00:00Z",
        "effective_start": "2026-10-01T00:00:00Z",
        "effective_end": null,
        "evaluated_start": "2026-11-01T00:00:00Z",
        "evaluated_end": "2026-11-04T00:00:00Z",
        "period_index": null,
        "capacity": 3,
        "known_count": 4,
        "upper_count": 4,
        "count_exact": true,
        "remaining_lower_bound": 1,
        "remaining_upper_bound": 1,
        "remaining_exact": true,
        "verdict": "unsatisfied",
        "unknown_duration_count": 0,
        "gaps": [],
        "partiality": null,
    })
}

fn assert_projection(result: &Value, literal: &Value, surface: &str) -> String {
    let mut actual = result.clone();
    let object = actual
        .as_object_mut()
        .unwrap_or_else(|| panic!("{surface} projection is not an object"));
    let snapshot = object
        .remove("snapshot_id")
        .unwrap_or_else(|| panic!("{surface} projection lacks snapshot_id"));
    let snapshot = snapshot
        .as_str()
        .unwrap_or_else(|| panic!("{surface} snapshot_id is not a string"))
        .to_owned();
    assert!(!snapshot.is_empty(), "{surface} snapshot_id is empty");
    assert_eq!(
        &actual, literal,
        "{surface} projection does not match the expected field set"
    );
    snapshot
}

async fn spawn_server(
    database: &Path,
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let state = AppState::open(database).expect("open synthetic state");
    let app = http_router(state.clone()).merge(mcp_http_router(state).expect("build MCP router"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let address = listener.local_addr().expect("read loopback address");
    let (shutdown, shutdown_signal) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_signal.await;
            })
            .await
            .expect("serve loopback listener");
    });
    (address, shutdown, server)
}

async fn http_get_raw(address: SocketAddr, path: &str) -> (u16, Vec<u8>) {
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    let response = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut response)
            .await
            .unwrap();
        response
    })
    .await
    .expect("HTTP request exceeded its per-request timeout");
    assert!(
        response.len() <= MAX_RESPONSE_BYTES,
        "HTTP response exceeded the configured size limit"
    );
    let separator = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP response headers");
    let header_text = String::from_utf8(response[..separator].to_vec()).unwrap();
    let status = header_text
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, response[separator + 4..].to_vec())
}

fn mcp_metadata() -> Value {
    json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    })
}

async fn mcp_call(address: SocketAddr, arguments: Value, id: u64) -> (u16, Value) {
    let mut params = mcp_metadata();
    params["name"] = json!("target_progress");
    params["arguments"] = arguments;
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": params
    })
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: {PROTOCOL_VERSION}\r\nMcp-Method: tools/call\r\nMcp-Name: target_progress\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let response = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut response)
            .await
            .unwrap();
        response
    })
    .await
    .expect("MCP request exceeded its per-request timeout");
    let separator = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("MCP response headers");
    let header_text = String::from_utf8(response[..separator].to_vec()).unwrap();
    let status = header_text
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let value = serde_json::from_slice(&response[separator + 4..]).expect("MCP JSON body");
    (status, value)
}

fn run_cli(database: &Path, dir: &Path, request: &SurfaceRequest) -> Output {
    Command::new(env!("CARGO_BIN_EXE_litany-cli"))
        .args(request.cli_args())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("LITANY_DB", database)
        .current_dir(dir)
        .output()
        .expect("run actual litany-cli process")
}

fn node_version() -> String {
    let output = Command::new("node")
        .arg("--version")
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "node is required for the generated TypeScript client readback (>= 22.6 with TypeScript type stripping): {error}"
            )
        });
    assert!(
        output.status.success(),
        "node --version failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let numeric = version.trim_start_matches('v');
    let mut parts = numeric.split('.');
    let major: u32 = parts
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let minor: u32 = parts
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    assert!(
        major > 22 || (major == 22 && minor >= 6),
        "node {version} lacks TypeScript type stripping (>= 22.6 required); install a newer node and re-run"
    );
    version
}

async fn run_ts_client(
    dir: &Path,
    address: SocketAddr,
    request: &SurfaceRequest,
    client_path: &Path,
) -> Value {
    let harness = dir.join("target_progress_client_probe.mjs");
    fs::write(
        &harness,
        r#"const [clientUrl, baseUrl, paramsJson] = process.argv.slice(2);
const { LitanyClient, ApiError } = await import(clientUrl);
const params = JSON.parse(paramsJson);
const client = new LitanyClient({ baseUrl });
try {
  const result = await client.targetProgress(params);
  console.log(JSON.stringify({ ok: true, status: 200, result }));
} catch (error) {
  if (error instanceof ApiError) {
    console.log(JSON.stringify({ ok: false, status: error.status, body: error.body }));
  } else {
    console.error(error);
    process.exit(2);
  }
}
"#,
    )
    .expect("write TypeScript client harness");
    let client_url = format!(
        "file://{}",
        client_path
            .canonicalize()
            .expect("resolve generated client path")
            .display()
    );
    let output = tokio::process::Command::new("node")
        .arg(&harness)
        .arg(&client_url)
        .arg(format!("http://{address}"))
        .arg(request.arguments().to_string())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .current_dir(dir)
        .output()
        .await
        .expect("run node generated-client harness");
    assert!(
        output.status.success(),
        "node generated-client harness failed: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("node harness emitted JSON")
}

fn generated_client_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../generated/ts-client/index.ts")
        .canonicalize()
        .expect("generated TypeScript client exists")
}

async fn assert_all_surfaces(
    database: &Path,
    dir: &Path,
    request: &SurfaceRequest,
    literal: &Value,
) -> String {
    let (address, shutdown, server) = spawn_server(database).await;
    let version = node_version();
    println!("node --version => {version}");

    let (http_status, http_body) = http_get_raw(address, &request.http_path()).await;
    assert_eq!(http_status, 200, "raw HTTP status");
    let http: Value = serde_json::from_slice(&http_body).expect("raw HTTP JSON body");
    let snapshot = assert_projection(&http, literal, "raw HTTP");
    println!(
        "GET {} => HTTP 200; snapshot {snapshot}",
        request.http_path()
    );

    let cli_out = run_cli(database, dir, request);
    assert!(
        cli_out.status.success(),
        "litany-cli failed: status={} stderr={}",
        cli_out.status,
        String::from_utf8_lossy(&cli_out.stderr)
    );
    let cli: Value = serde_json::from_slice(&cli_out.stdout).expect("CLI JSON output");
    assert_eq!(
        assert_projection(&cli, literal, "litany-cli"),
        snapshot,
        "CLI and raw HTTP snapshots differ"
    );
    println!("litany-cli target-progress => exit 0; identical snapshot");

    let (mcp_status, mcp_response) = mcp_call(address, request.arguments(), 2).await;
    assert_eq!(mcp_status, 200, "MCP loopback status");
    assert_eq!(
        mcp_response["result"]["resultType"], "complete",
        "MCP result envelope"
    );
    let mcp = mcp_response["result"]["structuredContent"].clone();
    assert_eq!(
        assert_projection(&mcp, literal, "MCP tools/call"),
        snapshot,
        "MCP and raw HTTP snapshots differ"
    );
    println!("MCP tools/call target_progress => HTTP 200; identical snapshot");

    let client_path = generated_client_path();
    let ts = run_ts_client(dir, address, request, &client_path).await;
    assert_eq!(ts["ok"], true, "generated client result: {ts}");
    assert_eq!(ts["status"], 200, "generated client status");
    assert_eq!(
        assert_projection(&ts["result"], literal, "generated TypeScript client"),
        snapshot,
        "generated client and raw HTTP snapshots differ"
    );
    println!("generated LitanyClient.targetProgress => HTTP 200; identical snapshot");

    // Reopen the same file database and re-evaluate directly: the projection
    // and snapshot identity must be the same.
    shutdown.send(()).unwrap();
    server.await.expect("loopback server task joins");
    let state = AppState::open(database).expect("reopen synthetic state");
    let reopened = execute_operation(&state, "target_progress", request.generated_input())
        .await
        .expect("re-evaluate reopened synthetic database");
    assert_eq!(
        assert_projection(&reopened, literal, "reopened dispatch"),
        snapshot,
        "reopened dispatch and raw HTTP snapshots differ"
    );
    println!("reopened SQLite re-evaluation => identical snapshot");
    snapshot
}

#[tokio::test]
async fn anchored_containing_cutoff_reads_identically_across_four_surfaces() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let task_id = seed_fixture(&database);
    let request = anchored_request(task_id);
    let literal = anchored_expected_literal();
    assert_all_surfaces(&database, directory.path(), &request, &literal).await;
}

#[tokio::test]
async fn rolling_lookback_reads_identically_across_four_surfaces() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let task_id = seed_fixture(&database);
    let request = rolling_request(task_id);
    let literal = rolling_expected_literal();
    assert_all_surfaces(&database, directory.path(), &request, &literal).await;
}

#[tokio::test]
async fn mismatched_explicit_selection_is_the_same_typed_error_on_every_surface() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let task_id = seed_fixture(&database);
    let request = mismatched_request(task_id);

    let (address, shutdown, server) = spawn_server(&database).await;

    let (http_status, http_body) = http_get_raw(address, &request.http_path()).await;
    assert_eq!(http_status, 400, "raw HTTP status for identity mismatch");
    let http: Value = serde_json::from_slice(&http_body).expect("raw HTTP error body");
    let message = http["error"]
        .as_str()
        .expect("raw HTTP identity error message")
        .to_owned();
    assert!(
        message.starts_with("selection_identity_mismatch: "),
        "unexpected raw HTTP error: {message}"
    );
    println!("GET mismatched anchored_period => HTTP 400; {message}");

    let cli_out = run_cli(&database, directory.path(), &request);
    assert!(
        !cli_out.status.success(),
        "litany-cli unexpectedly accepted a mismatched explicit selection"
    );
    let cli_stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert!(
        cli_stderr.contains(&message),
        "CLI stderr does not carry the typed error: {cli_stderr}"
    );
    println!("litany-cli mismatched anchored_period => non-zero exit; identical typed error");

    let (mcp_status, mcp_response) = mcp_call(address, request.arguments(), 3).await;
    assert_eq!(mcp_status, 200, "MCP loopback status for identity mismatch");
    assert_eq!(
        mcp_response["result"]["isError"], true,
        "MCP identity refusal must be a tool error: {mcp_response}"
    );
    assert_eq!(
        mcp_response["result"]["content"][0]["text"], message,
        "MCP text does not carry the typed error"
    );
    println!(
        "MCP tools/call mismatched anchored_period => HTTP 200 tool error; identical typed error"
    );

    let client_path = generated_client_path();
    let ts = run_ts_client(directory.path(), address, &request, &client_path).await;
    assert_eq!(ts["ok"], false, "generated client identity result: {ts}");
    assert_eq!(ts["status"], 400, "generated client identity status");
    assert_eq!(
        ts["body"]["error"], message,
        "generated client body does not carry the typed error"
    );
    println!("generated LitanyClient.targetProgress => HTTP 400; identical typed error");

    shutdown.send(()).unwrap();
    server.await.expect("loopback server task joins");

    // The refusal happens before counting on the direct dispatch seam too.
    let state = AppState::open(&database).expect("reopen synthetic state");
    let direct = execute_operation(&state, "target_progress", request.generated_input())
        .await
        .expect_err("direct dispatch must refuse the mismatched explicit selection");
    assert_eq!(direct.status, axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        direct.message, message,
        "direct dispatch typed error differs"
    );
}

#[test]
fn generated_artifacts_carry_one_target_progress_projection_without_hand_written_surfaces() {
    let http = include_str!("../../../generated/http.rs");
    assert_eq!(
        http.matches("GeneratedRoute { name: \"target_progress\"")
            .count(),
        1,
        "generated HTTP route table must carry exactly one target_progress route"
    );
    assert_eq!(
        http.matches(".route(\"/tasks/{task_id}/target-progress\"")
            .count(),
        1,
        "generated HTTP router must register exactly one target_progress route"
    );
    assert_eq!(
        http.matches("async fn target_progress(").count(),
        1,
        "generated HTTP must expose exactly one target_progress handler"
    );

    let cli = include_str!("../../../generated/cli.rs");
    assert_eq!(
        cli.matches("TargetProgress(TargetProgressArgs)").count(),
        1,
        "generated CLI must carry exactly one target_progress subcommand"
    );
    assert_eq!(
        cli.matches("pub struct TargetProgressArgs").count(),
        1,
        "generated CLI must carry exactly one target_progress argument struct"
    );

    let definitions = include_str!("../../../api/operations.yaml");
    assert_eq!(
        definitions.matches("- name: target_progress").count(),
        1,
        "the API definition must declare target_progress exactly once"
    );

    let mcp: Value = serde_json::from_str(GENERATED_MCP_JSON).expect("generated MCP JSON");
    let tools = mcp["tools"].as_array().expect("generated MCP tools array");
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool["name"] == "target_progress")
            .count(),
        1,
        "generated MCP surface must expose exactly one target_progress tool"
    );
    let locations = mcp["locations"]["target_progress"]
        .as_object()
        .expect("generated MCP parameter locations");
    assert_eq!(locations.len(), 7, "exactly seven declared parameters");
    assert_eq!(locations["task_id"], "path");
    for key in [
        "as_of",
        "policy_version_id",
        "window_selector",
        "period_index",
        "calendar_context_id",
        "evidence_scope_id",
    ] {
        assert_eq!(locations[key], "query", "parameter {key} location");
    }

    assert_eq!(
        GENERATED_TS_CLIENT.matches("async targetProgress(").count(),
        1,
        "generated client must expose exactly one targetProgress method"
    );
    assert_eq!(
        GENERATED_TS_CLIENT
            .matches("export interface TargetProgressParams")
            .count(),
        1,
        "generated client must carry exactly one TargetProgressParams interface"
    );
    for field in [
        "task_id: string;",
        "as_of: string;",
        "policy_version_id: string;",
        "window_selector: string;",
        "period_index?: string;",
        "calendar_context_id: string;",
        "evidence_scope_id: string;",
    ] {
        assert!(
            GENERATED_TS_CLIENT.contains(field),
            "generated client TargetProgressParams lacks {field}"
        );
    }

    let server = include_str!("../src/lib.rs");
    assert!(
        !server.contains(".route("),
        "the server must not add a hand-written HTTP route"
    );
    assert_eq!(
        server.matches("\"target_progress\" =>").count(),
        1,
        "the server must carry exactly one shared target_progress dispatch arm"
    );
}

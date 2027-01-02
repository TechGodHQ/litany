//! Slice G acceptance: target-definition writes through the generated surfaces.
//!
//! Each fixture is an isolated temp-directory SQLite database. The test creates
//! immutable policy versions and their evidence scopes through the raw generated
//! HTTP route, an actual `litany-cli` process with `LITANY_DB`, MCP `tools/call`
//! over the merged loopback `/mcp` listener, and node against the committed
//! generated TypeScript client. It then reads `target_progress` back for every
//! created version, asserts the contract's anchored and rolling rows, asserts
//! typed refusals, and asserts repeated creates fail on the duplicate identity
//! without overwriting or replacing the stored row.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use chrono::{NaiveDate, NaiveDateTime};
use litany_core::target::Timestamp;
use litany_core::{AdvanceMode, Task};
use litany_server::{
    http_router, mcp_http_router, AppState, GENERATED_MCP_JSON, GENERATED_TS_CLIENT,
};
use litany_store::Store;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

const CONTEXT: &str = "cal-utc-1";
const MANIFEST: &str = "iana-tzif-2026f-main-1";
const ANCHORED_CUTOFF: &str = "2026-11-03T12:00:00";
const ROLLING_CUTOFF: &str = "2026-11-04T00:00:00";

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
        name: "surface-target-write".into(),
        due: None,
        recurrence: None,
        anchor: date(2026, 11, 1),
        collapse: false,
        advance: AdvanceMode::Anchor,
        created_at: time(2026, 11, 1, 0, 0),
        archived: false,
    }
}

/// Seed one synthetic task with the contract's anchored three-date and rolling
/// three-date spans. Policy versions and evidence scopes are deliberately left
/// out: every one of them must be created through a generated write surface.
fn seed_task(database: &Path) -> i64 {
    let mut store = Store::open(database).expect("open synthetic database");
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteSurface {
    Http,
    Cli,
    Mcp,
    Ts,
}

impl WriteSurface {
    const ALL: [WriteSurface; 4] = [Self::Http, Self::Cli, Self::Mcp, Self::Ts];

    fn suffix(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Cli => "cli",
            Self::Mcp => "mcp",
            Self::Ts => "ts",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Http => "raw HTTP",
            Self::Cli => "litany-cli",
            Self::Mcp => "MCP tools/call",
            Self::Ts => "generated TypeScript client",
        }
    }
}

fn anchored_version(surface: WriteSurface) -> String {
    format!("surface-anchored-{}", surface.suffix())
}

fn rolling_version(surface: WriteSurface) -> String {
    format!("surface-rolling-{}", surface.suffix())
}

fn anchored_scope(surface: WriteSurface) -> String {
    format!("surface-anchored-scope-{}", surface.suffix())
}

fn rolling_scope(surface: WriteSurface) -> String {
    format!("surface-rolling-scope-{}", surface.suffix())
}

fn anchored_policy(surface: WriteSurface) -> Value {
    json!({
        "policy_id": format!("surface-anchored-policy-{}", surface.suffix()),
        "policy_version_id": anchored_version(surface),
        "calendar_context_id": CONTEXT,
        "zone_id": "UTC",
        "rules_manifest_id": MANIFEST,
        "window_mode": "anchored",
        "period_kind": "days",
        "period_span_days": 3,
        "period_anchor": "2026-11-01T00:00:00",
        "week_start": null,
        "count_mode": "completion",
        "target_count": 2,
        "duration_threshold_seconds": null,
        "effective_start": "2026-10-01T00:00:00",
        "effective_end": null,
        "created_at": "2026-12-01T00:00:00"
    })
}

fn rolling_policy(surface: WriteSurface) -> Value {
    json!({
        "policy_id": format!("surface-rolling-policy-{}", surface.suffix()),
        "policy_version_id": rolling_version(surface),
        "calendar_context_id": CONTEXT,
        "zone_id": "UTC",
        "rules_manifest_id": MANIFEST,
        "window_mode": "rolling",
        "period_kind": "days",
        "period_span_days": 3,
        "period_anchor": null,
        "week_start": null,
        "count_mode": "completion",
        "target_count": 5,
        "duration_threshold_seconds": null,
        "effective_start": "2026-10-01T00:00:00",
        "effective_end": null,
        "created_at": "2026-12-01T00:00:00"
    })
}

fn anchored_scope_record(surface: WriteSurface) -> Value {
    json!({
        "policy_version_id": anchored_version(surface),
        "scope_id": anchored_scope(surface),
        "calendar_context_id": CONTEXT,
        "covered": [{
            "start": "2026-11-01T00:00:00",
            "end": "2026-11-03T12:00:00"
        }],
        "complete_through": "2026-11-03T12:00:00",
        "gaps": [],
        "created_at": "2026-12-01T00:00:00"
    })
}

fn rolling_scope_record(surface: WriteSurface) -> Value {
    json!({
        "policy_version_id": rolling_version(surface),
        "scope_id": rolling_scope(surface),
        "calendar_context_id": CONTEXT,
        "covered": [],
        "complete_through": "2026-11-04T00:00:00",
        "gaps": [],
        "created_at": "2026-12-01T00:00:00"
    })
}

fn anchored_policy_view(surface: WriteSurface) -> Value {
    json!({
        "policy_id": format!("surface-anchored-policy-{}", surface.suffix()),
        "policy_version_id": anchored_version(surface),
        "calendar_context_id": CONTEXT,
        "zone_id": "UTC",
        "rules_manifest_id": MANIFEST,
        "window_mode": "anchored",
        "period_kind": "days",
        "period_span_days": 3,
        "period_anchor": "2026-11-01T00:00:00Z",
        "week_start": null,
        "count_mode": "completion",
        "target_count": 2,
        "duration_threshold_seconds": null,
        "effective_start": "2026-10-01T00:00:00Z",
        "effective_end": null,
        "created_at": "2026-12-01T00:00:00"
    })
}

fn rolling_policy_view(surface: WriteSurface) -> Value {
    json!({
        "policy_id": format!("surface-rolling-policy-{}", surface.suffix()),
        "policy_version_id": rolling_version(surface),
        "calendar_context_id": CONTEXT,
        "zone_id": "UTC",
        "rules_manifest_id": MANIFEST,
        "window_mode": "rolling",
        "period_kind": "days",
        "period_span_days": 3,
        "period_anchor": null,
        "week_start": null,
        "count_mode": "completion",
        "target_count": 5,
        "duration_threshold_seconds": null,
        "effective_start": "2026-10-01T00:00:00Z",
        "effective_end": null,
        "created_at": "2026-12-01T00:00:00"
    })
}

fn anchored_scope_view(surface: WriteSurface) -> Value {
    json!({
        "scope_id": anchored_scope(surface),
        "policy_version_id": anchored_version(surface),
        "calendar_context_id": CONTEXT,
        "covered": [{
            "start": "2026-11-01T00:00:00Z",
            "end": "2026-11-03T12:00:00Z"
        }],
        "complete_through": "2026-11-03T12:00:00Z",
        "gaps": [],
        "created_at": "2026-12-01T00:00:00"
    })
}

fn rolling_scope_view(surface: WriteSurface) -> Value {
    json!({
        "scope_id": rolling_scope(surface),
        "policy_version_id": rolling_version(surface),
        "calendar_context_id": CONTEXT,
        "covered": [],
        "complete_through": "2026-11-04T00:00:00Z",
        "gaps": [],
        "created_at": "2026-12-01T00:00:00"
    })
}

fn anchored_expected(version: &str) -> Value {
    json!({
        "policy_version_id": version,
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

fn rolling_expected(version: &str) -> Value {
    json!({
        "policy_version_id": version,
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

async fn http_request(address: SocketAddr, request: Vec<u8>) -> (u16, Vec<u8>) {
    let response = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(&request).await.unwrap();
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

async fn http_get_raw(address: SocketAddr, path: &str) -> (u16, Vec<u8>) {
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    http_request(address, request.into_bytes()).await
}

async fn http_post_json(address: SocketAddr, path: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (status, bytes) = http_request(address, request.into_bytes()).await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("HTTP JSON body")
    };
    (status, value)
}

fn mcp_metadata() -> Value {
    json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    })
}

async fn mcp_call(address: SocketAddr, tool: &str, arguments: Value, id: u64) -> (u16, Value) {
    let mut params = mcp_metadata();
    params["name"] = json!(tool);
    params["arguments"] = arguments;
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": params
    })
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: {PROTOCOL_VERSION}\r\nMcp-Method: tools/call\r\nMcp-Name: {tool}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let (status, bytes) =
        http_request(address, [request.into_bytes(), body.into_bytes()].concat()).await;
    let value = serde_json::from_slice(&bytes).expect("MCP JSON body");
    (status, value)
}

fn run_cli(database: &Path, dir: &Path, args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_litany-cli"))
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("LITANY_DB", database)
        .current_dir(dir)
        .output()
        .expect("run actual litany-cli process")
}

fn push_flag(args: &mut Vec<String>, flag: &str, call: &Value, key: &str) {
    if let Some(value) = call.get(key) {
        if !value.is_null() {
            args.push(flag.to_owned());
            args.push(
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned),
            );
        }
    }
}

fn cli_write_args(operation: &str, call: &Value) -> Vec<String> {
    match operation {
        "target_policy_create" => {
            let mut args = vec!["target-policy-create".to_owned()];
            for (flag, key) in [
                ("--policy-id", "policy_id"),
                ("--policy-version-id", "policy_version_id"),
                ("--calendar-context-id", "calendar_context_id"),
                ("--zone-id", "zone_id"),
                ("--rules-manifest-id", "rules_manifest_id"),
                ("--window-mode", "window_mode"),
                ("--period-kind", "period_kind"),
                ("--period-span-days", "period_span_days"),
                ("--period-anchor", "period_anchor"),
                ("--week-start", "week_start"),
                ("--count-mode", "count_mode"),
                ("--target-count", "target_count"),
                ("--duration-threshold-seconds", "duration_threshold_seconds"),
                ("--effective-start", "effective_start"),
                ("--effective-end", "effective_end"),
                ("--created-at", "created_at"),
            ] {
                push_flag(&mut args, flag, call, key);
            }
            args
        }
        "target_evidence_scope_record" => {
            let mut args = vec![
                "target-evidence-scope-record".to_owned(),
                call["policy_version_id"]
                    .as_str()
                    .expect("scope policy version")
                    .to_owned(),
            ];
            for (flag, key) in [
                ("--scope-id", "scope_id"),
                ("--calendar-context-id", "calendar_context_id"),
                ("--covered", "covered"),
                ("--complete-through", "complete_through"),
                ("--gaps", "gaps"),
                ("--created-at", "created_at"),
            ] {
                push_flag(&mut args, flag, call, key);
            }
            args
        }
        other => panic!("unsupported CLI write operation: {other}"),
    }
}

fn scope_body(call: &Value) -> Value {
    let mut body = call
        .as_object()
        .cloned()
        .unwrap_or_else(|| panic!("scope call is not an object"));
    body.remove("policy_version_id");
    Value::Object(body)
}

fn error_message(body: &Value) -> String {
    body["error"]
        .as_str()
        .map_or_else(|| body.to_string(), str::to_owned)
}

fn ts_method(operation: &str) -> &'static str {
    match operation {
        "target_policy_create" => "targetPolicyCreate",
        "target_evidence_scope_record" => "targetEvidenceScopeRecord",
        other => panic!("unsupported TypeScript write operation: {other}"),
    }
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

async fn run_ts_client(dir: &Path, address: SocketAddr, method: &str, params: &Value) -> Value {
    let harness = dir.join("target_policy_client_probe.mjs");
    fs::write(
        &harness,
        r#"const [clientUrl, baseUrl, method, paramsJson] = process.argv.slice(2);
const { LitanyClient, ApiError } = await import(clientUrl);
const params = JSON.parse(paramsJson);
const client = new LitanyClient({ baseUrl });
try {
  const result = await client[method](params);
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
    let client_path = generated_client_path();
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
        .arg(method)
        .arg(params.to_string())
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

async fn call_write(
    surface: WriteSurface,
    address: SocketAddr,
    database: &Path,
    dir: &Path,
    operation: &str,
    call: &Value,
    request_id: u64,
) -> Result<Value, String> {
    match surface {
        WriteSurface::Http => {
            let (path, body) = match operation {
                "target_policy_create" => ("/target-policies".to_owned(), call.clone()),
                "target_evidence_scope_record" => (
                    format!(
                        "/target-policies/{}/evidence-scopes",
                        call["policy_version_id"]
                            .as_str()
                            .expect("scope policy version")
                    ),
                    scope_body(call),
                ),
                other => panic!("unsupported HTTP write operation: {other}"),
            };
            let (status, response) = http_post_json(address, &path, &body).await;
            if status == 200 {
                Ok(response)
            } else {
                Err(error_message(&response))
            }
        }
        WriteSurface::Cli => {
            let output = run_cli(database, dir, &cli_write_args(operation, call));
            if output.status.success() {
                Ok(serde_json::from_slice(&output.stdout).expect("CLI JSON output"))
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            }
        }
        WriteSurface::Mcp => {
            let (status, response) = mcp_call(address, operation, call.clone(), request_id).await;
            assert_eq!(status, 200, "MCP loopback status");
            if response["result"]["isError"] == true {
                Err(response["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or_else(|| panic!("MCP error text missing: {response}"))
                    .to_owned())
            } else {
                assert_eq!(
                    response["result"]["resultType"], "complete",
                    "MCP success envelope"
                );
                Ok(response["result"]["structuredContent"].clone())
            }
        }
        WriteSurface::Ts => {
            let result = run_ts_client(dir, address, ts_method(operation), call).await;
            if result["ok"] == true {
                assert_eq!(result["status"], 200, "generated client status");
                Ok(result["result"].clone())
            } else {
                Err(error_message(&result["body"]))
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ReadRequest {
    task_id: i64,
    as_of: &'static str,
    policy_version_id: &'static str,
    window_selector: &'static str,
    calendar_context_id: &'static str,
    evidence_scope_id: &'static str,
}

impl ReadRequest {
    fn http_path(&self) -> String {
        format!(
            "/tasks/{}/target-progress?as_of={}&policy_version_id={}&window_selector={}&calendar_context_id={}&evidence_scope_id={}",
            self.task_id,
            self.as_of,
            self.policy_version_id,
            self.window_selector,
            self.calendar_context_id,
            self.evidence_scope_id
        )
    }

    fn cli_args(&self) -> Vec<String> {
        vec![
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
        ]
    }

    fn arguments(&self) -> Value {
        json!({
            "task_id": self.task_id.to_string(),
            "as_of": self.as_of,
            "policy_version_id": self.policy_version_id,
            "window_selector": self.window_selector,
            "calendar_context_id": self.calendar_context_id,
            "evidence_scope_id": self.evidence_scope_id,
        })
    }
}

fn anchored_read(task_id: i64, surface: WriteSurface) -> ReadRequest {
    ReadRequest {
        task_id,
        as_of: ANCHORED_CUTOFF,
        policy_version_id: Box::leak(anchored_version(surface).into_boxed_str()),
        window_selector: "anchored_containing_cutoff",
        calendar_context_id: CONTEXT,
        evidence_scope_id: Box::leak(anchored_scope(surface).into_boxed_str()),
    }
}

fn rolling_read(task_id: i64, surface: WriteSurface) -> ReadRequest {
    ReadRequest {
        task_id,
        as_of: ROLLING_CUTOFF,
        policy_version_id: Box::leak(rolling_version(surface).into_boxed_str()),
        window_selector: "rolling_lookback",
        calendar_context_id: CONTEXT,
        evidence_scope_id: Box::leak(rolling_scope(surface).into_boxed_str()),
    }
}

async fn read_target_progress(
    surface: WriteSurface,
    address: SocketAddr,
    database: &Path,
    dir: &Path,
    request: &ReadRequest,
    request_id: u64,
) -> Value {
    match surface {
        WriteSurface::Http => {
            let (status, body) = http_get_raw(address, &request.http_path()).await;
            assert_eq!(status, 200, "raw HTTP trace read status");
            serde_json::from_slice(&body).expect("raw HTTP JSON body")
        }
        WriteSurface::Cli => {
            let output = run_cli(database, dir, &request.cli_args());
            assert!(
                output.status.success(),
                "litany-cli trace read failed: status={} stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            serde_json::from_slice(&output.stdout).expect("CLI JSON output")
        }
        WriteSurface::Mcp => {
            let (status, response) =
                mcp_call(address, "target_progress", request.arguments(), request_id).await;
            assert_eq!(status, 200, "MCP trace read status");
            assert_eq!(
                response["result"]["resultType"], "complete",
                "MCP trace read envelope"
            );
            response["result"]["structuredContent"].clone()
        }
        WriteSurface::Ts => {
            let result = run_ts_client(dir, address, "targetProgress", &request.arguments()).await;
            assert_eq!(result["ok"], true, "generated client trace read: {result}");
            assert_eq!(result["status"], 200, "generated client trace status");
            result["result"].clone()
        }
    }
}

fn assert_created(value: &Value, expected: &Value, surface: &str, operation: &str) {
    assert_eq!(
        value, expected,
        "{surface} {operation} response does not match the stored immutable record"
    );
}

#[tokio::test]
async fn definitions_created_through_every_surface_and_read_back_with_both_rows() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    let task_id = seed_task(&database);
    let (address, shutdown, server) = spawn_server(&database).await;
    let version = node_version();
    println!("node --version => {version}");

    for surface in WriteSurface::ALL {
        let anchored = call_write(
            surface,
            address,
            &database,
            directory.path(),
            "target_policy_create",
            &anchored_policy(surface),
            10,
        )
        .await
        .unwrap_or_else(|error| panic!("{surface:?} anchored policy create failed: {error}"));
        assert_created(
            &anchored,
            &anchored_policy_view(surface),
            surface.label(),
            "target_policy_create (anchored)",
        );
        println!(
            "{}: target_policy_create anchored => stored immutable version",
            surface.label()
        );

        let anchored_scope_created = call_write(
            surface,
            address,
            &database,
            directory.path(),
            "target_evidence_scope_record",
            &anchored_scope_record(surface),
            11,
        )
        .await
        .unwrap_or_else(|error| panic!("{surface:?} anchored scope create failed: {error}"));
        assert_created(
            &anchored_scope_created,
            &anchored_scope_view(surface),
            surface.label(),
            "target_evidence_scope_record (anchored)",
        );
        println!(
            "{}: target_evidence_scope_record anchored => stored immutable scope",
            surface.label()
        );

        let anchored_http = read_target_progress(
            WriteSurface::Http,
            address,
            &database,
            directory.path(),
            &anchored_read(task_id, surface),
            12,
        )
        .await;
        let anchored_snapshot = assert_projection(
            &anchored_http,
            &anchored_expected(&anchored_version(surface)),
            "raw HTTP (anchored)",
        );
        let anchored_own = read_target_progress(
            surface,
            address,
            &database,
            directory.path(),
            &anchored_read(task_id, surface),
            13,
        )
        .await;
        assert_eq!(
            assert_projection(
                &anchored_own,
                &anchored_expected(&anchored_version(surface)),
                surface.label(),
            ),
            anchored_snapshot,
            "{} anchored snapshot differs from raw HTTP",
            surface.label()
        );
        println!(
            "{}: target_progress anchored => 3 known / satisfied / identical snapshot",
            surface.label()
        );

        let rolling = call_write(
            surface,
            address,
            &database,
            directory.path(),
            "target_policy_create",
            &rolling_policy(surface),
            14,
        )
        .await
        .unwrap_or_else(|error| panic!("{surface:?} rolling policy create failed: {error}"));
        assert_created(
            &rolling,
            &rolling_policy_view(surface),
            surface.label(),
            "target_policy_create (rolling)",
        );

        let rolling_scope_created = call_write(
            surface,
            address,
            &database,
            directory.path(),
            "target_evidence_scope_record",
            &rolling_scope_record(surface),
            15,
        )
        .await
        .unwrap_or_else(|error| panic!("{surface:?} rolling scope create failed: {error}"));
        assert_created(
            &rolling_scope_created,
            &rolling_scope_view(surface),
            surface.label(),
            "target_evidence_scope_record (rolling)",
        );

        let rolling_http = read_target_progress(
            WriteSurface::Http,
            address,
            &database,
            directory.path(),
            &rolling_read(task_id, surface),
            16,
        )
        .await;
        let rolling_snapshot = assert_projection(
            &rolling_http,
            &rolling_expected(&rolling_version(surface)),
            "raw HTTP (rolling)",
        );
        let rolling_own = read_target_progress(
            surface,
            address,
            &database,
            directory.path(),
            &rolling_read(task_id, surface),
            17,
        )
        .await;
        assert_eq!(
            assert_projection(
                &rolling_own,
                &rolling_expected(&rolling_version(surface)),
                surface.label(),
            ),
            rolling_snapshot,
            "{} rolling snapshot differs from raw HTTP",
            surface.label()
        );
        println!(
            "{}: target_progress rolling => 4 known / unsatisfied / identical snapshot",
            surface.label()
        );

        // Repeating either create must fail on the duplicate identity instead
        // of overwriting or replacing the stored immutable row.
        let mut duplicate_policy = anchored_policy(surface);
        duplicate_policy["target_count"] = json!(99);
        let duplicate_error = call_write(
            surface,
            address,
            &database,
            directory.path(),
            "target_policy_create",
            &duplicate_policy,
            18,
        )
        .await
        .expect_err("duplicate policy version must be refused");
        assert!(
            duplicate_error.contains(&format!(
                "target policy version already exists: {}",
                anchored_version(surface)
            )),
            "{} duplicate policy error did not name the identity: {duplicate_error}",
            surface.label()
        );

        let mut duplicate_scope = anchored_scope_record(surface);
        duplicate_scope["complete_through"] = json!("2026-11-05T00:00:00");
        let duplicate_scope_error = call_write(
            surface,
            address,
            &database,
            directory.path(),
            "target_evidence_scope_record",
            &duplicate_scope,
            19,
        )
        .await
        .expect_err("duplicate evidence scope must be refused");
        assert!(
            duplicate_scope_error.contains(&format!(
                "evidence scope already exists: {}",
                anchored_scope(surface)
            )),
            "{} duplicate scope error did not name the identity: {duplicate_scope_error}",
            surface.label()
        );

        let unchanged = read_target_progress(
            WriteSurface::Http,
            address,
            &database,
            directory.path(),
            &anchored_read(task_id, surface),
            20,
        )
        .await;
        assert_eq!(
            assert_projection(
                &unchanged,
                &anchored_expected(&anchored_version(surface)),
                "raw HTTP (post-duplicate)",
            ),
            anchored_snapshot,
            "{} duplicate create changed the stored immutable row",
            surface.label()
        );
        println!(
            "{}: duplicate policy/scope creates refused; stored row and snapshot unchanged",
            surface.label()
        );
    }

    shutdown.send(()).unwrap();
    server.await.expect("loopback server task joins");
}

#[tokio::test]
async fn typed_refusals_are_reported_without_writing() {
    let directory = tempfile::tempdir().expect("isolated fixture directory");
    let database = directory.path().join("synthetic.db");
    seed_task(&database);
    let (address, shutdown, server) = spawn_server(&database).await;

    let invalid_cases = [
        (
            "target_count_zero",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-target-count");
                policy["target_count"] = json!(0);
                policy
            },
            "invalid target policy: target must be within 1..=4294967295",
        ),
        (
            "span_zero",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-span");
                policy["period_span_days"] = json!(0);
                policy
            },
            "invalid target policy: day span must be within 1..=4294967295",
        ),
        (
            "unknown_window_mode",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-window");
                policy["window_mode"] = json!("sideways");
                policy
            },
            "unsupported window mode: sideways",
        ),
        (
            "unknown_period_kind",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-period");
                policy["period_kind"] = json!("fortnight");
                policy
            },
            "unsupported period kind: fortnight",
        ),
        (
            "unknown_count_mode",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-count-mode");
                policy["count_mode"] = json!("weighted");
                policy
            },
            "unsupported count mode: weighted",
        ),
        (
            "negative_duration",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-negative-duration");
                policy["duration_threshold_seconds"] = json!(-1);
                policy
            },
            "expected u32",
        ),
        (
            "fractional_duration",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-fractional-duration");
                policy["duration_threshold_seconds"] = json!(1.5);
                policy
            },
            "expected u32",
        ),
        (
            "out_of_range_duration",
            {
                let mut policy = anchored_policy(WriteSurface::Http);
                policy["policy_version_id"] = json!("invalid-large-duration");
                policy["duration_threshold_seconds"] = json!(4_294_967_296u64);
                policy
            },
            "expected u32",
        ),
    ];

    for (name, policy, expected) in invalid_cases {
        let (status, body) = http_post_json(address, "/target-policies", &policy).await;
        assert_eq!(status, 400, "{name} must be refused");
        let message = error_message(&body);
        assert!(
            message.contains(expected),
            "{name} error did not carry `{expected}`: {message}"
        );
        println!("raw HTTP {name} => 400; {message}");
    }

    // The same typed refusal traverses the other three write surfaces.
    let mut invalid = anchored_policy(WriteSurface::Http);
    invalid["policy_version_id"] = json!("invalid-window-all-surfaces");
    invalid["window_mode"] = json!("sideways");
    let expected = "unsupported window mode: sideways";

    let cli_output = run_cli(
        &database,
        directory.path(),
        &cli_write_args("target_policy_create", &invalid),
    );
    assert!(
        !cli_output.status.success(),
        "litany-cli unexpectedly accepted an unknown window mode"
    );
    let cli_stderr = String::from_utf8_lossy(&cli_output.stderr);
    assert!(
        cli_stderr.contains(expected),
        "CLI stderr did not carry the typed error: {cli_stderr}"
    );
    println!("litany-cli unknown window mode => non-zero exit; identical typed error");

    let (mcp_status, mcp_response) =
        mcp_call(address, "target_policy_create", invalid.clone(), 30).await;
    assert_eq!(mcp_status, 200, "MCP refusal status");
    assert_eq!(
        mcp_response["result"]["isError"], true,
        "MCP refusal must be a tool error: {mcp_response}"
    );
    assert_eq!(
        mcp_response["result"]["content"][0]["text"], expected,
        "MCP text did not carry the typed error"
    );
    println!("MCP tools/call unknown window mode => tool error; identical typed error");

    let ts = run_ts_client(
        directory.path(),
        address,
        ts_method("target_policy_create"),
        &invalid,
    )
    .await;
    assert_eq!(ts["ok"], false, "generated client refusal result: {ts}");
    assert_eq!(ts["status"], 400, "generated client refusal status");
    assert_eq!(
        ts["body"]["error"], expected,
        "generated client body did not carry the typed error"
    );
    println!("generated LitanyClient.targetPolicyCreate => HTTP 400; identical typed error");

    // An evidence scope naming an unknown policy version, or a calendar
    // context that disagrees with the version, is a typed refusal too.
    let unknown_scope = json!({
        "policy_version_id": "missing-policy-version",
        "scope_id": "scope-unknown-version",
        "calendar_context_id": CONTEXT,
        "covered": [],
        "complete_through": "2026-11-03T12:00:00",
        "gaps": [],
        "created_at": "2026-12-01T00:00:00"
    });
    let (status, body) = http_post_json(
        address,
        "/target-policies/missing-policy-version/evidence-scopes",
        &scope_body(&unknown_scope),
    )
    .await;
    assert_eq!(status, 400, "unknown policy version scope must be refused");
    assert!(
        error_message(&body).contains(
            "invalid target policy: evidence scope requires an existing target policy version"
        ),
        "unexpected unknown-version error: {}",
        error_message(&body)
    );
    println!("raw HTTP scope unknown policy version => 400; typed refusal");

    let mismatch_policy = {
        let mut policy = anchored_policy(WriteSurface::Http);
        policy["policy_id"] = json!("surface-mismatch-policy");
        policy["policy_version_id"] = json!("surface-mismatch-version");
        policy
    };
    let (status, body) = http_post_json(address, "/target-policies", &mismatch_policy).await;
    assert_eq!(status, 200, "mismatch fixture policy create: {body}");

    let mut mismatch_scope = anchored_scope_record(WriteSurface::Http);
    mismatch_scope["policy_version_id"] = json!("surface-mismatch-version");
    mismatch_scope["scope_id"] = json!("surface-mismatch-scope");
    mismatch_scope["calendar_context_id"] = json!("cal-wrong-surface");
    let (status, body) = http_post_json(
        address,
        "/target-policies/surface-mismatch-version/evidence-scopes",
        &scope_body(&mismatch_scope),
    )
    .await;
    assert_eq!(
        status, 400,
        "mismatched calendar-context scope must be refused"
    );
    assert!(
        error_message(&body).contains(
            "invalid target policy: evidence scope calendar context must match its policy version"
        ),
        "unexpected context-mismatch error: {}",
        error_message(&body)
    );
    println!("raw HTTP scope calendar-context mismatch => 400; typed refusal");

    // Every refused case above must leave the store with only the one valid
    // fixture policy version and no extra evidence scope.
    let store = Store::open(&database).expect("reopen synthetic database");
    let versions = store
        .target_policy_versions(None)
        .expect("list target policy versions");
    assert_eq!(versions.len(), 1, "refusals must not write policy versions");
    assert_eq!(
        versions[0].policy_version_id.as_str(),
        "surface-mismatch-version"
    );
    assert!(
        store
            .evidence_scope("surface-mismatch-scope")
            .expect("read refused scope")
            .is_none(),
        "refused scope must not be stored"
    );
    drop(store);

    shutdown.send(()).unwrap();
    server.await.expect("loopback server task joins");
}

#[test]
fn generated_artifacts_declare_the_two_write_surfaces_without_hand_written_routes() {
    let http = include_str!("../../../generated/http.rs");
    for (operation, path, handler) in [
        (
            "target_policy_create",
            "/target-policies",
            "async fn target_policy_create(",
        ),
        (
            "target_evidence_scope_record",
            "/target-policies/{policy_version_id}/evidence-scopes",
            "async fn target_evidence_scope_record(",
        ),
    ] {
        assert_eq!(
            http.matches(&format!("GeneratedRoute {{ name: \"{operation}\""))
                .count(),
            1,
            "generated HTTP route table must carry exactly one {operation} route"
        );
        assert_eq!(
            http.matches(&format!(".route(\"{path}\"")).count(),
            1,
            "generated HTTP router must register exactly one {path} route"
        );
        assert_eq!(
            http.matches(handler).count(),
            1,
            "generated HTTP must expose exactly one {operation} handler"
        );
    }

    let cli = include_str!("../../../generated/cli.rs");
    for (variant, structure) in [
        (
            "TargetPolicyCreate(TargetPolicyCreateArgs)",
            "pub struct TargetPolicyCreateArgs",
        ),
        (
            "TargetEvidenceScopeRecord(TargetEvidenceScopeRecordArgs)",
            "pub struct TargetEvidenceScopeRecordArgs",
        ),
    ] {
        assert_eq!(
            cli.matches(variant).count(),
            1,
            "generated CLI must carry exactly one {variant} subcommand"
        );
        assert_eq!(
            cli.matches(structure).count(),
            1,
            "generated CLI must carry exactly one {structure}"
        );
    }

    let definitions = include_str!("../../../api/operations.yaml");
    for operation in ["target_policy_create", "target_evidence_scope_record"] {
        assert_eq!(
            definitions.matches(&format!("- name: {operation}")).count(),
            1,
            "the API definition must declare {operation} exactly once"
        );
    }

    let mcp: Value = serde_json::from_str(GENERATED_MCP_JSON).expect("generated MCP JSON");
    let tools = mcp["tools"].as_array().expect("generated MCP tools array");
    for operation in ["target_policy_create", "target_evidence_scope_record"] {
        assert_eq!(
            tools
                .iter()
                .filter(|tool| tool["name"] == operation)
                .count(),
            1,
            "generated MCP surface must expose exactly one {operation} tool"
        );
    }
    let policy_locations = mcp["locations"]["target_policy_create"]
        .as_object()
        .expect("generated policy parameter locations");
    assert_eq!(policy_locations.len(), 16, "policy create parameter count");
    assert!(
        policy_locations.values().all(|location| location == "body"),
        "every policy create parameter is a body parameter"
    );
    let scope_locations = mcp["locations"]["target_evidence_scope_record"]
        .as_object()
        .expect("generated scope parameter locations");
    assert_eq!(scope_locations.len(), 7, "evidence scope parameter count");
    assert_eq!(scope_locations["policy_version_id"], "path");
    for key in [
        "scope_id",
        "calendar_context_id",
        "covered",
        "complete_through",
        "gaps",
        "created_at",
    ] {
        assert_eq!(scope_locations[key], "body", "parameter {key} location");
    }

    assert_eq!(
        GENERATED_TS_CLIENT
            .matches("async targetPolicyCreate(")
            .count(),
        1,
        "generated client must expose exactly one targetPolicyCreate method"
    );
    assert_eq!(
        GENERATED_TS_CLIENT
            .matches("async targetEvidenceScopeRecord(")
            .count(),
        1,
        "generated client must expose exactly one targetEvidenceScopeRecord method"
    );
    assert_eq!(
        GENERATED_TS_CLIENT
            .matches("export interface TargetPolicyCreateParams")
            .count(),
        1,
        "generated client must carry exactly one TargetPolicyCreateParams interface"
    );
    assert_eq!(
        GENERATED_TS_CLIENT
            .matches("export interface TargetEvidenceScopeRecordParams")
            .count(),
        1,
        "generated client must carry exactly one TargetEvidenceScopeRecordParams interface"
    );
    for field in [
        "policy_version_id: string;",
        "target_count: number;",
        "period_span_days?: number;",
        "covered: Array<{ end: string; start: string }>;",
        "gaps: Array<{ end: string; start: string }>;",
    ] {
        assert!(
            GENERATED_TS_CLIENT.contains(field),
            "generated client parameters lack {field}"
        );
    }

    let server = include_str!("../src/lib.rs");
    assert!(
        !server.contains(".route("),
        "the server must not add a hand-written HTTP route"
    );
    for arm in [
        "\"target_policy_create\" =>",
        "\"target_evidence_scope_record\" =>",
    ] {
        assert_eq!(
            server.matches(arm).count(),
            1,
            "the server must carry exactly one {arm} dispatch arm"
        );
    }
}

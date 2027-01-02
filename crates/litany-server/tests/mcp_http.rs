use std::{fmt::Write as _, net::SocketAddr, time::Duration};

use litany_server::{http_router, mcp_http_router, AppState, GENERATED_MCP_JSON};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const PROTOCOL_VERSION: &str = "2026-07-28";

async fn post_json(
    address: SocketAddr,
    method: &str,
    name: Option<&str>,
    params: Value,
    id: u64,
) -> (u16, String, Value) {
    post_json_with_origin(address, method, name, params, id, None).await
}

async fn post_json_with_origin(
    address: SocketAddr,
    method: &str,
    name: Option<&str>,
    params: Value,
    id: u64,
    origin: Option<&str>,
) -> (u16, String, Value) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params
    })
    .to_string();
    let mut request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: {PROTOCOL_VERSION}\r\nMcp-Method: {method}\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(name) = name {
        let _ = write!(request, "Mcp-Name: {name}\r\n");
    }
    if let Some(origin) = origin {
        let _ = write!(request, "Origin: {origin}\r\n");
    }
    request.push_str("\r\n");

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
    let value = serde_json::from_slice(&response[separator + 4..]).unwrap();
    (status, header_text, value)
}

async fn post_raw(
    address: SocketAddr,
    path: &str,
    protocol: Option<&str>,
    payload: &Value,
) -> (u16, String, Vec<u8>) {
    let body = payload.to_string();
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(protocol) = protocol {
        let _ = write!(request, "MCP-Protocol-Version: {protocol}\r\n");
    }
    request.push_str("\r\n");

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
    (
        status,
        header_text.to_ascii_lowercase(),
        response[separator + 4..].to_vec(),
    )
}

async fn get_json(address: SocketAddr, path: &str) -> (u16, Value) {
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
    let value = serde_json::from_slice(&response[separator + 4..]).unwrap();
    (status, value)
}

fn metadata() -> Value {
    json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    })
}

fn call_params(name: &str, arguments: Value) -> Value {
    let mut params = metadata();
    params["name"] = json!(name);
    params["arguments"] = arguments;
    params
}

#[tokio::test]
async fn merged_loopback_listener_serves_mcp_and_keeps_rest() {
    let state = AppState::in_memory();
    let app = http_router(state.clone()).merge(mcp_http_router(state).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, shutdown_signal) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_signal.await;
            })
            .await
            .unwrap();
    });

    let (discover_status, discover_headers, discover) =
        post_json(address, "server/discover", None, metadata(), 1).await;
    assert_eq!(discover_status, 200);
    assert!(discover_headers.contains("content-type: application/json"));
    assert!(!discover_headers
        .to_ascii_lowercase()
        .contains("access-control-allow"));
    assert_eq!(discover["result"]["resultType"], "complete");
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!([PROTOCOL_VERSION])
    );
    assert_eq!(discover["result"]["capabilities"]["tools"], json!({}));
    assert_eq!(
        discover["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "litany"
    );
    assert_eq!(
        discover["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    println!("POST server/discover => HTTP {discover_status}; {discover}");

    let (list_status, _, list) = post_json(address, "tools/list", None, metadata(), 2).await;
    assert_eq!(list_status, 200);
    let generated: Value = serde_json::from_str(GENERATED_MCP_JSON).unwrap();
    assert_eq!(list["result"]["tools"], generated["tools"]);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 13);
    for expected in [
        "task_create",
        "task_update",
        "task_archive",
        "task_get",
        "task_unarchive",
        "task_list",
        "task_complete",
        "tasks_due",
        "task_history",
        "task_streak",
        "target_progress",
        "target_policy_create",
        "target_evidence_scope_record",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }
    println!("POST tools/list => HTTP {list_status}; 13 generated tools");

    let (create_status, _, create) = post_json(
        address,
        "tools/call",
        Some("task_create"),
        call_params(
            "task_create",
            json!({
                "name": "mcp acceptance",
                "anchor": "2026-12-15",
                "created_at": "2026-12-15T00:00:00"
            }),
        ),
        3,
    )
    .await;
    assert_eq!(create_status, 200);
    assert_eq!(create["result"]["resultType"], "complete");
    assert_eq!(
        create["result"]["structuredContent"]["name"],
        "mcp acceptance"
    );
    let task_id = create["result"]["structuredContent"]["id"]
        .as_i64()
        .expect("task id");
    println!("POST tools/call task_create => HTTP {create_status}; task {task_id}");

    let (get_status, _, get) = post_json(
        address,
        "tools/call",
        Some("task_get"),
        call_params("task_get", json!({ "task_id": task_id.to_string() })),
        4,
    )
    .await;
    assert_eq!(get_status, 200);
    assert_eq!(get["result"]["structuredContent"]["id"], task_id);
    assert_eq!(get["result"]["structuredContent"]["name"], "mcp acceptance");
    assert_eq!(get["result"]["structuredContent"]["anchor"], "2026-12-15");

    let (complete_status, _, complete) = post_json(
        address,
        "tools/call",
        Some("task_complete"),
        call_params(
            "task_complete",
            json!({ "task_id": task_id.to_string(), "at": "2026-12-15T01:00:00" }),
        ),
        5,
    )
    .await;
    assert_eq!(complete_status, 200);
    assert_eq!(complete["result"]["structuredContent"]["task_id"], task_id);
    assert_eq!(
        complete["result"]["structuredContent"]["due_date"],
        "2026-12-15"
    );
    assert_eq!(
        complete["result"]["structuredContent"]["completed_at"],
        "2026-12-15T01:00:00"
    );

    let (history_status, _, history) = post_json(
        address,
        "tools/call",
        Some("task_history"),
        call_params("task_history", json!({ "task_id": task_id.to_string() })),
        6,
    )
    .await;
    assert_eq!(history_status, 200);
    let occurrences = history["result"]["structuredContent"]
        .as_array()
        .expect("history array");
    assert_eq!(occurrences.len(), 1);
    assert_eq!(occurrences[0]["task_id"], task_id);
    assert_eq!(occurrences[0]["due_date"], "2026-12-15");
    assert_eq!(occurrences[0]["completed_at"], "2026-12-15T01:00:00");
    println!("POST tools/call task_get/task_complete/task_history => round-trip complete");

    let (rejected_status, rejected_headers, rejected_origin) = post_json_with_origin(
        address,
        "tools/list",
        None,
        metadata(),
        7,
        Some("https://untrusted.example"),
    )
    .await;
    assert_eq!(rejected_status, 403);
    assert_eq!(rejected_origin["error"]["code"], -32600);
    assert_eq!(rejected_origin["error"]["message"], "Origin rejected");
    assert!(!rejected_headers
        .to_ascii_lowercase()
        .contains("access-control-"));
    println!("POST tools/list with presented Origin => HTTP {rejected_status} rejected");

    let (unknown_status, _, unknown) = post_json(
        address,
        "tools/call",
        Some("undeclared_fixture_tool"),
        call_params("undeclared_fixture_tool", json!({})),
        8,
    )
    .await;
    assert_eq!(unknown_status, 400);
    assert_eq!(unknown["error"]["code"], -32602);
    assert_eq!(
        unknown["error"]["message"],
        "tools/call names an undeclared tool"
    );

    let (tasks_status, tasks) = get_json(address, "/tasks").await;
    assert_eq!(tasks_status, 200);
    let tasks = tasks.as_array().expect("task list array");
    assert!(
        tasks.iter().any(|task| task["id"] == task_id),
        "REST /tasks must still serve the shared store"
    );
    println!("GET /tasks => HTTP {tasks_status}; {} task(s)", tasks.len());

    shutdown.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn legacy_initialize_list_and_task_list_succeed_over_loopback() {
    const LEGACY_PROTOCOL_VERSION: &str = "2025-11-25";
    let state = AppState::in_memory();
    let app = http_router(state.clone()).merge(mcp_http_router(state).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, shutdown_signal) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_signal.await;
            })
            .await
            .unwrap();
    });

    let (seed_status, _, seed_body) = post_raw(
        address,
        "/tasks",
        None,
        &json!({
            "name": "legacy acceptance",
            "anchor": "2026-12-15",
            "created_at": "2026-12-15T00:00:00"
        }),
    )
    .await;
    assert_eq!(seed_status, 200);
    let seeded: Value = serde_json::from_slice(&seed_body).unwrap();
    let task_id = seeded["id"].as_i64().expect("seeded task id");

    // 1. Legacy initialize exactly as a connector opens: no
    //    MCP-Protocol-Version header and no 2026-07-28 metadata.
    let (status, headers, body) = post_raw(
        address,
        "/mcp",
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": LEGACY_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "claude", "version": "fixture" }
            }
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert!(!headers.contains("mcp-session-id"));
    let initialized: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        initialized["result"]["protocolVersion"],
        LEGACY_PROTOCOL_VERSION
    );
    assert_eq!(initialized["result"]["serverInfo"]["name"], "litany");
    assert_eq!(initialized["result"]["capabilities"]["tools"], json!({}));

    // 2. notifications/initialized is acknowledged with an empty 202.
    let (status, _, body) = post_raw(
        address,
        "/mcp",
        Some(LEGACY_PROTOCOL_VERSION),
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    assert_eq!(status, 202);
    assert!(body.is_empty());

    // 3. tools/list needs neither 2026 metadata nor Mcp-Method.
    let (status, _, body) = post_raw(
        address,
        "/mcp",
        Some(LEGACY_PROTOCOL_VERSION),
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    assert_eq!(status, 200);
    let listed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 13);
    assert!(listed["result"].get("resultType").is_none());

    // 4. tools/call task_list needs no Mcp-Name; an array result omits
    //    structuredContent because older clients reject a non-object there.
    let (status, _, body) = post_raw(
        address,
        "/mcp",
        Some(LEGACY_PROTOCOL_VERSION),
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "task_list", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(status, 200);
    let called: Value = serde_json::from_slice(&body).unwrap();
    assert!(called["result"].get("structuredContent").is_none());
    let text: Value =
        serde_json::from_str(called["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let tasks = text.as_array().expect("task_list text result is an array");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], task_id);
    assert_eq!(tasks[0]["name"], "legacy acceptance");

    shutdown.send(()).unwrap();
    server.await.unwrap();
}

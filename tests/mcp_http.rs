//! Starts the plugin on Tauri's mock runtime and talks MCP over real HTTP.

use std::{
    future::Future,
    net::TcpListener,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use reqwest::{header, Client, StatusCode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{test::MockRuntime, App};
use tauri_plugin_agent_bridge::{
    json, text, AgentBridgeExt, Builder, NoArgs, Outcome, Page, PageArgs, Tool, ToolError,
};

const TOKEN: &str = "test-token-0123456789";
const PROTOCOL: &str = "2025-06-18";

struct TestApp {
    app: App<MockRuntime>,
    port: u16,
    client: Client,
    _dir: tempfile::TempDir,
}

impl TestApp {
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        self.client
            .post(self.url())
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
    }

    /// Runs the MCP handshake and returns the session id.
    async fn initialize(&self) -> (String, Value) {
        let response = self
            .post(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL,
                    "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "1.0.0"}
                }
            }))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let session = response
            .headers()
            .get("mcp-session-id")
            .expect("session id header")
            .to_str()
            .unwrap()
            .to_string();
        let result = read_response(response).await;

        let initialized = self
            .post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .bearer_auth(TOKEN)
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", PROTOCOL)
            .send()
            .await
            .unwrap();
        assert_eq!(initialized.status(), StatusCode::ACCEPTED);
        (session, result)
    }

    async fn request(&self, session: &str, id: u64, method: &str, params: Value) -> Value {
        let response = self
            .post(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .bearer_auth(TOKEN)
            .header("mcp-session-id", session)
            .header("mcp-protocol-version", PROTOCOL)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        read_response(response).await
    }

    async fn call(&self, session: &str, name: &str, arguments: Value) -> (String, bool) {
        let response = self
            .request(
                session,
                7,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await;
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_string();
        (text, result["isError"].as_bool().unwrap_or(false))
    }
}

/// Responses come as JSON or as an SSE stream; return the JSON-RPC response message.
async fn read_response(response: reqwest::Response) -> Value {
    let body = response.text().await.unwrap();
    if let Ok(value) = serde_json::from_str::<Value>(&body) {
        return value;
    }
    body.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|message| message.get("id").is_some())
        .unwrap_or_else(|| panic!("no JSON-RPC response in body: {body}"))
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn write_settings(path: &Path, enabled: bool, port: u16) {
    let settings = json!({"enabled": enabled, "port": port, "token": TOKEN});
    std::fs::write(path, settings.to_string()).unwrap();
}

fn start(
    enabled: bool,
    configure: impl FnOnce(Builder<MockRuntime>) -> Builder<MockRuntime>,
) -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("agent-bridge.json");
    let port = free_port();
    write_settings(&settings, enabled, port);
    let builder = configure(
        Builder::new("testapp")
            .display_name("Test App")
            .settings_path(&settings),
    );
    let app = tauri::test::mock_builder()
        .plugin(builder.build())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    TestApp {
        app,
        port,
        client: Client::new(),
        _dir: dir,
    }
}

fn run<F: Future>(future: F) -> F::Output {
    tauri::async_runtime::block_on(future)
}

#[derive(Deserialize, JsonSchema)]
struct SearchArgs {
    /// Text to find.
    query: String,
    #[serde(flatten)]
    page: PageArgs,
}

fn search_tool() -> Tool<MockRuntime> {
    Tool::read(
        "search_logs",
        "Search log lines.",
        |_ctx, args: SearchArgs| async move {
            let lines: Vec<String> = (0..25)
                .map(|i| format!("{} line {i}", args.query))
                .collect();
            let offset = args.page.offset()?;
            let limit = args.page.limit_or(10, 50);
            json(&Page::from_vec(lines, offset, limit))
        },
    )
}

#[test]
fn initialize_list_and_call_a_read_tool() {
    let test = start(true, |builder| builder.tool(search_tool()));
    run(async {
        let (session, init) = test.initialize().await;
        let result = &init["result"];
        assert_eq!(result["serverInfo"]["name"], "testapp");
        assert_eq!(result["capabilities"]["tools"]["listChanged"], true);
        assert!(result["instructions"]
            .as_str()
            .unwrap()
            .contains("Test App"));

        let ping = test.request(&session, 2, "ping", json!({})).await;
        assert!(ping["result"].is_object());

        let list = test.request(&session, 3, "tools/list", json!({})).await;
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "search_logs");
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[0]["inputSchema"]["type"], "object");
        assert!(tools[0]["inputSchema"]["properties"]["cursor"].is_object());

        let (text, is_error) = test
            .call(
                &session,
                "search_logs",
                json!({"query": "boom", "limit": 2}),
            )
            .await;
        assert!(!is_error, "{text}");
        let page: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(page["items"], json!(["boom line 0", "boom line 1"]));
        assert_eq!(page["total"], 25);
        assert_eq!(page["next_cursor"], "2");

        let (text, _) = test
            .call(
                &session,
                "search_logs",
                json!({"query": "boom", "cursor": "24"}),
            )
            .await;
        let last: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(last["items"], json!(["boom line 24"]));
        assert_eq!(last["next_cursor"], Value::Null);
    });
    let activity = test.app.agent_bridge().activity();
    assert_eq!(activity.len(), 2);
    assert_eq!(activity[0].tool, "search_logs");
    assert_eq!(activity[0].outcome, Outcome::Ok);
}

#[test]
fn tool_errors_are_results_not_protocol_errors() {
    let test = start(true, |builder| builder.tool(search_tool()));
    run(async {
        let (session, _) = test.initialize().await;

        let (text, is_error) = test.call(&session, "no_such_tool", json!({})).await;
        assert!(is_error);
        assert!(text.contains("Unknown tool 'no_such_tool'"), "{text}");

        let (text, is_error) = test
            .call(&session, "search_logs", json!({"limit": 1}))
            .await;
        assert!(is_error);
        assert!(text.contains("Invalid arguments"), "{text}");
        assert!(text.contains("query"), "{text}");

        let (text, is_error) = test
            .call(
                &session,
                "search_logs",
                json!({"query": "x", "cursor": "abc"}),
            )
            .await;
        assert!(is_error);
        assert!(text.contains("Invalid cursor"), "{text}");
    });
}

#[test]
fn requests_without_the_right_token_are_rejected() {
    let test = start(true, |builder| builder.tool(search_tool()));
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    run(async {
        let missing = test.post(&body).send().await.unwrap();
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(missing.headers()[header::WWW_AUTHENTICATE], "Bearer");

        let wrong = test
            .post(&body)
            .bearer_auth("wrong-token")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        let message = wrong.text().await.unwrap();
        assert!(!message.contains(TOKEN));
    });
}

#[test]
fn browser_requests_with_an_origin_are_rejected() {
    let test = start(true, |builder| builder.tool(search_tool()));
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    run(async {
        for origin in ["http://localhost:1420", "null", "https://example.com"] {
            let response = test
                .post(&body)
                .bearer_auth(TOKEN)
                .header(header::ORIGIN, origin)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
        }

        let foreign_host = test
            .post(&body)
            .bearer_auth(TOKEN)
            .header(header::HOST, "attacker.example")
            .send()
            .await
            .unwrap();
        assert_eq!(foreign_host.status(), StatusCode::FORBIDDEN);
    });
}

#[test]
fn large_responses_are_truncated_with_a_notice() {
    let test = start(true, |builder| {
        builder.max_response_bytes(2048).tool(Tool::read(
            "dump",
            "Returns a lot.",
            |_ctx, _args: NoArgs| async { text("x".repeat(10_000)) },
        ))
    });
    run(async {
        let (session, _) = test.initialize().await;
        let (text, is_error) = test.call(&session, "dump", json!({})).await;
        assert!(!is_error);
        assert!(text.len() <= 2048, "{} bytes", text.len());
        assert!(text.starts_with("xxxx"));
        assert!(text.contains("Output truncated"));
        assert!(text.contains("10000 bytes"));
        assert!(text.contains("limit and cursor"));
    });
}

#[derive(Deserialize, JsonSchema)]
struct TriggerArgs {
    job: String,
    environment: String,
}

fn trigger_tool(runs: Arc<AtomicUsize>) -> Tool<MockRuntime> {
    Tool::write(
        "trigger_job",
        "Start a job now.",
        move |_ctx, args: TriggerArgs| {
            let runs = runs.clone();
            async move {
                runs.fetch_add(1, Ordering::SeqCst);
                text(format!("started {}", args.job))
            }
        },
    )
    .confirm_summary(|args: TriggerArgs| format!("Start {} on {}", args.job, args.environment))
}

#[test]
fn declined_write_tools_do_not_run() {
    let runs = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let test = start(true, |builder| {
        let asked = asked.clone();
        builder
            .tool(trigger_tool(runs.clone()))
            .confirm_with(move |request| {
                asked.lock().unwrap().push(request);
                async { false }
            })
    });
    run(async {
        let (session, _) = test.initialize().await;
        let list = test.request(&session, 2, "tools/list", json!({})).await;
        assert_eq!(
            list["result"]["tools"][0]["annotations"]["readOnlyHint"],
            false
        );
        assert_eq!(
            list["result"]["tools"][0]["annotations"]["destructiveHint"],
            true
        );

        let (text, is_error) = test
            .call(
                &session,
                "trigger_job",
                json!({"job": "nightly", "environment": "staging"}),
            )
            .await;
        assert!(is_error);
        assert!(text.contains("user declined"), "{text}");
    });
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].tool, "trigger_job");
    assert_eq!(asked[0].app_name, "Test App");
    assert_eq!(asked[0].summary, "Start nightly on staging");
    let activity = test.app.agent_bridge().activity();
    assert_eq!(activity[0].outcome, Outcome::Denied);
}

#[test]
fn a_summary_that_fails_refuses_the_call_without_asking() {
    let runs = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(AtomicUsize::new(0));
    let test = start(true, |builder| {
        let asked = asked.clone();
        let runs = runs.clone();
        let tool = Tool::write(
            "trigger_job",
            "Start a job now.",
            move |_ctx, args: TriggerArgs| {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    text(format!("started {}", args.job))
                }
            },
        )
        .confirm_summary_with(|app, args: TriggerArgs| {
            if args.environment == "unknown" {
                return Err(ToolError::new("no environment named 'unknown'"));
            }
            Ok(format!(
                "{}: start {} on {}",
                app.package_info().name,
                args.job,
                args.environment
            ))
        });
        builder.tool(tool).confirm_with(move |_request| {
            asked.fetch_add(1, Ordering::SeqCst);
            async { true }
        })
    });
    run(async {
        let (session, _) = test.initialize().await;
        let (text, is_error) = test
            .call(
                &session,
                "trigger_job",
                json!({"job": "nightly", "environment": "unknown"}),
            )
            .await;
        assert!(is_error);
        assert!(text.contains("no environment named 'unknown'"), "{text}");
        assert!(text.contains("user was not asked"), "{text}");

        let (text, is_error) = test
            .call(&session, "trigger_job", json!({"job": "nightly"}))
            .await;
        assert!(is_error);
        assert!(text.contains("user was not asked"), "{text}");
        assert_eq!(asked.load(Ordering::SeqCst), 0);

        let (text, is_error) = test
            .call(
                &session,
                "trigger_job",
                json!({"job": "nightly", "environment": "staging"}),
            )
            .await;
        assert!(!is_error, "{text}");
    });
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn approved_and_auto_approved_write_tools_run() {
    let runs = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(AtomicUsize::new(0));
    let test = start(true, |builder| {
        let asked = asked.clone();
        builder
            .tool(trigger_tool(runs.clone()))
            .confirm_with(move |_request| {
                asked.fetch_add(1, Ordering::SeqCst);
                async { true }
            })
    });
    run(async {
        let (session, _) = test.initialize().await;
        let args = json!({"job": "nightly", "environment": "staging"});
        let (text, is_error) = test.call(&session, "trigger_job", args.clone()).await;
        assert!(!is_error, "{text}");
        assert_eq!(text, "started nightly");
        assert_eq!(asked.load(Ordering::SeqCst), 1);

        let status = test
            .app
            .agent_bridge()
            .set_auto_approve("trigger_job", true)
            .unwrap();
        assert!(status.tools[0].auto_approve);
        test.call(&session, "trigger_job", args).await;
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    });
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[test]
fn disabled_bridge_has_no_listener() {
    let test = start(false, |builder| builder.tool(search_tool()));
    let bridge = test.app.agent_bridge().clone();
    let status = bridge.status();
    assert!(!status.enabled);
    assert!(!status.running);
    assert_eq!(status.port, test.port);
    run(async {
        let refused = test.client.get(test.url()).send().await;
        assert!(refused.unwrap_err().is_connect());

        let status = bridge.set_enabled(true).await.unwrap();
        assert!(status.running, "{status:?}");
        let command = status.claude_command.unwrap();
        assert_eq!(
            command,
            format!(
                "claude mcp add --transport http testapp http://127.0.0.1:{}/mcp --header \"Authorization: Bearer {TOKEN}\"",
                test.port
            )
        );
        test.initialize().await;

        let status = bridge.set_enabled(false).await.unwrap();
        assert!(!status.running);
        let refused = test.client.get(test.url()).send().await;
        assert!(refused.unwrap_err().is_connect());
    });
}

#[test]
fn busy_port_is_reported_in_the_status() {
    let test = start(false, |builder| builder);
    let blocker = TcpListener::bind(("127.0.0.1", test.port)).unwrap();
    let bridge = test.app.agent_bridge().clone();
    run(async {
        let status = bridge.set_enabled(true).await.unwrap();
        assert!(status.enabled);
        assert!(!status.running);
        let error = status.error.unwrap();
        assert!(error.contains(&test.port.to_string()), "{error}");

        drop(blocker);
        let other = free_port();
        let status = bridge.set_port(other).await.unwrap();
        assert!(status.running, "{status:?}");
        assert_eq!(status.error, None);
        assert_eq!(status.port, other);
    });
}

#[test]
fn regenerated_token_replaces_the_old_one() {
    let test = start(true, |builder| builder.tool(search_tool()));
    let bridge = test.app.agent_bridge().clone();
    let status = bridge.regenerate_token().unwrap();
    let token = status.token.unwrap();
    assert_ne!(token, TOKEN);
    assert_eq!(token.len(), 64);
    assert!(!format!("{:?}", bridge.status()).contains(&token));
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    run(async {
        let old = test.post(&body).bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn settings_persist_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("agent-bridge.json");
    let port = free_port();
    let build = || {
        tauri::test::mock_builder()
            .plugin(
                Builder::new("testapp")
                    .default_port(port)
                    .settings_path(&settings)
                    .build(),
            )
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap()
    };

    let first = build();
    let status = first.agent_bridge().status();
    assert!(!status.enabled);
    assert_eq!(status.token, None);
    assert_eq!(status.claude_command, None);
    let token = run(first.agent_bridge().set_enabled(true))
        .unwrap()
        .token
        .unwrap();
    first
        .agent_bridge()
        .set_auto_approve("trigger_job", true)
        .unwrap();
    run(first.agent_bridge().set_enabled(false)).unwrap();
    drop(first);

    let second = build();
    let status = second.agent_bridge().status();
    assert!(!status.enabled);
    assert_eq!(status.token.as_deref(), Some(token.as_str()));
    assert_eq!(status.port, port);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(saved["autoApprove"], json!(["trigger_job"]));
}

#[test]
fn runtime_registration_notifies_connected_clients() {
    let test = start(true, |builder| builder.tool(search_tool()));
    run(async {
        let (session, _) = test.initialize().await;
        let mut stream = test
            .client
            .get(test.url())
            .header(header::ACCEPT, "text/event-stream")
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", PROTOCOL)
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(stream.status(), StatusCode::OK);

        test.app
            .agent_bridge()
            .register_tool(Tool::read(
                "added_later",
                "Added at runtime.",
                |_ctx, _args: NoArgs| async { text("ok") },
            ))
            .unwrap();

        let notified = tokio::time::timeout(Duration::from_secs(5), async {
            let mut received = String::new();
            while let Some(chunk) = stream.chunk().await.unwrap() {
                received.push_str(&String::from_utf8_lossy(&chunk));
                if received.contains("notifications/tools/list_changed") {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(notified, Ok(true));

        let list = test.request(&session, 3, "tools/list", json!({})).await;
        let names: Vec<_> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, vec!["added_later", "search_logs"]);

        assert!(test.app.agent_bridge().unregister_tool("added_later"));
        let (text, is_error) = test.call(&session, "added_later", json!({})).await;
        assert!(is_error);
        assert!(text.contains("Unknown tool"));
    });
}

#[test]
fn progress_reaches_the_app_and_the_client_that_asked_for_it() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let tool = {
        let seen = seen.clone();
        Tool::read("sync_logs", "Sync logs.", move |ctx, _args: NoArgs| {
            let seen = seen.clone();
            async move {
                // Back to back: the middle report falls inside the throttle
                // interval and is dropped, the completing one always goes out.
                ctx.progress(0.0, Some(2.0), Some("File 0"));
                ctx.progress(1.0, Some(2.0), Some("File 1"));
                let reporter = ctx.progress_reporter();
                std::thread::spawn(move || reporter.report(2.0, Some(2.0), Some("Done")))
                    .join()
                    .unwrap();
                seen.lock()
                    .unwrap()
                    .extend(ctx.app().agent_bridge().running_calls());
                text("synced")
            }
        })
    };
    let test = start(true, |builder| builder.tool(tool));
    run(async {
        let (session, _) = test.initialize().await;
        let response = test
            .post(&json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {"name": "sync_logs", "arguments": {}, "_meta": {"progressToken": "p-1"}}
            }))
            .bearer_auth(TOKEN)
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", PROTOCOL)
            .send()
            .await
            .unwrap();
        let body = response.text().await.unwrap();
        let progress: Vec<Value> = body
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .filter(|message| message["method"] == "notifications/progress")
            .map(|message| message["params"].clone())
            .collect();
        assert_eq!(
            progress,
            vec![
                json!({"progressToken": "p-1", "progress": 0.0, "total": 2.0, "message": "File 0"}),
                json!({"progressToken": "p-1", "progress": 2.0, "total": 2.0, "message": "Done"}),
            ],
            "{body}"
        );
    });

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].tool, "sync_logs");
    assert_eq!(seen[0].client.as_deref(), Some("test-client"));
    assert_eq!(
        seen[0].progress.as_ref().unwrap().message.as_deref(),
        Some("Done")
    );
    assert!(test.app.agent_bridge().running_calls().is_empty());
}

//! Routing of TypeScript tools and the webview confirm UI, tested on the mock
//! runtime with Rust-side channels standing in for the webview.

use std::{
    future::Future,
    sync::{mpsc, Arc, Mutex},
};

use serde_json::{json, Value};
use tauri::{
    ipc::{Channel, InvokeResponseBody},
    test::MockRuntime,
    App,
};

use crate::{
    bridge::{Owner, WebviewMessage, WebviewToolDef},
    Access, AgentBridge, AgentBridgeExt, Builder, ConfirmRequest, NoArgs, Outcome, Tool,
};

type Bridge = AgentBridge<MockRuntime>;
type Reply = Option<std::result::Result<Value, String>>;

fn start() -> (App<MockRuntime>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_builder()
        .plugin(
            Builder::new("testapp")
                .settings_path(dir.path().join("agent-bridge.json"))
                .tool(Tool::read(
                    "rust_tool",
                    "A Rust tool.",
                    |_ctx, _args: NoArgs| async { crate::text("from rust") },
                ))
                .build(),
        )
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    (app, dir)
}

fn run<F: Future>(future: F) -> F::Output {
    tauri::async_runtime::block_on(future)
}

fn owner(label: &str) -> Owner {
    Owner {
        webview: label.into(),
        window: label.into(),
    }
}

fn definition(name: &str, access: Access) -> WebviewToolDef {
    WebviewToolDef {
        name: name.into(),
        description: format!("{name} from the webview"),
        input_schema: Some(json!({"type": "object", "properties": {"id": {"type": "string"}}})),
        access,
        timeout_ms: None,
        has_confirm_summary: false,
    }
}

fn decode<T: serde::de::DeserializeOwned>(body: InvokeResponseBody) -> T {
    match body {
        InvokeResponseBody::Json(json) => serde_json::from_str(&json).unwrap(),
        InvokeResponseBody::Raw(_) => panic!("expected a JSON message"),
    }
}

/// A channel that answers like the guest package would, using `reply`.
fn webview_channel(
    bridge: &Bridge,
    webview: &str,
    reply: impl Fn(&Value) -> Reply + Send + Sync + 'static,
) -> Channel<WebviewMessage> {
    let bridge = bridge.clone();
    let webview = webview.to_string();
    Channel::new(move |body| {
        let message: Value = decode(body);
        if let Some(result) = reply(&message) {
            let call_id = message["callId"].as_str().unwrap();
            bridge.complete_call(&webview, call_id, result).unwrap();
        }
        Ok(())
    })
}

#[test]
fn calls_are_routed_to_the_registering_webview() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let channel = {
        let seen = seen.clone();
        webview_channel(&bridge, "main", move |message| {
            seen.lock().unwrap().push(message.clone());
            Some(match message["args"]["id"].as_str() {
                Some("text") => Ok(json!("plain text")),
                Some("fail") => Err("job 7 does not exist".into()),
                _ => Ok(json!({"jobs": [1, 2], "total": 2})),
            })
        })
    };
    bridge
        .register_webview_tool(
            owner("main"),
            definition("list_jobs", Access::Read),
            channel,
        )
        .unwrap();

    let status = bridge.status();
    let info = status.tools.iter().find(|t| t.name == "list_jobs").unwrap();
    assert_eq!(info.source, crate::ToolSource::Webview);

    run(async {
        let result = bridge.call_tool("list_jobs", json!({"id": "all"})).await;
        assert!(!result.is_error);
        assert_eq!(result.text, r#"{"jobs":[1,2],"total":2}"#);

        let result = bridge.call_tool("list_jobs", json!({"id": "text"})).await;
        assert_eq!(result.text, "plain text");

        let result = bridge.call_tool("list_jobs", json!({"id": "fail"})).await;
        assert!(result.is_error);
        assert_eq!(result.text, "job 7 does not exist");
    });

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0]["kind"], "call");
    assert_eq!(seen[0]["tool"], "list_jobs");
    let activity = bridge.activity();
    assert_eq!(activity.len(), 3);
    assert_eq!(activity[2].outcome, Outcome::Error);
}

#[test]
fn name_conflicts_are_rejected_except_for_the_same_webview() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let silent = || webview_channel(&bridge, "main", |_| None);

    bridge
        .register_webview_tool(
            owner("main"),
            definition("list_jobs", Access::Read),
            silent(),
        )
        .unwrap();
    // Same webview again, as after a hot reload.
    bridge
        .register_webview_tool(
            owner("main"),
            definition("list_jobs", Access::Write),
            silent(),
        )
        .unwrap();
    assert!(bridge
        .register_webview_tool(
            owner("other"),
            definition("list_jobs", Access::Read),
            silent()
        )
        .is_err());
    assert!(bridge
        .register_webview_tool(
            owner("main"),
            definition("rust_tool", Access::Read),
            silent()
        )
        .is_err());
    assert!(bridge
        .register_webview_tool(
            owner("main"),
            definition("bad name", Access::Read),
            silent()
        )
        .is_err());

    assert!(!bridge.unregister_webview_tool("other", "list_jobs"));
    assert!(bridge.unregister_webview_tool("main", "list_jobs"));
    assert!(!bridge.unregister_webview_tool("main", "rust_tool"));
}

#[test]
fn slow_webview_tools_time_out() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let mut slow = definition("slow_tool", Access::Read);
    slow.timeout_ms = Some(50);
    bridge
        .register_webview_tool(
            owner("main"),
            slow,
            webview_channel(&bridge, "main", |_| None),
        )
        .unwrap();
    let result = run(bridge.call_tool("slow_tool", json!({})));
    assert!(result.is_error);
    assert!(result.text.contains("did not answer"), "{}", result.text);
}

#[test]
fn closing_the_window_fails_pending_calls_and_drops_its_tools() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let (sent, received) = mpsc::channel();
    let sent = Mutex::new(sent);
    let channel = webview_channel(&bridge, "main", move |_| {
        sent.lock().unwrap().send(()).unwrap();
        None
    });
    bridge
        .register_webview_tool(
            owner("main"),
            definition("list_jobs", Access::Read),
            channel,
        )
        .unwrap();

    let pending = {
        let bridge = bridge.clone();
        tauri::async_runtime::spawn(async move { bridge.call_tool("list_jobs", json!({})).await })
    };
    received.recv().unwrap();
    bridge.forget(|owner| owner.window == "main");

    let result = run(pending).unwrap();
    assert!(result.is_error);
    assert!(
        result.text.contains("closed or reloaded"),
        "{}",
        result.text
    );

    let names: Vec<_> = bridge.status().tools.into_iter().map(|t| t.name).collect();
    assert_eq!(names, vec!["rust_tool"]);
    let result = run(bridge.call_tool("list_jobs", json!({})));
    assert!(result.is_error);
    assert!(result.text.contains("Unknown tool"));
}

#[test]
fn only_the_owning_webview_can_complete_a_call() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let (ids, received) = mpsc::channel();
    let ids = Mutex::new(ids);
    let channel = webview_channel(&bridge, "main", move |message| {
        ids.lock()
            .unwrap()
            .send(message["callId"].as_str().unwrap().to_string())
            .unwrap();
        None
    });
    bridge
        .register_webview_tool(
            owner("main"),
            definition("list_jobs", Access::Read),
            channel,
        )
        .unwrap();

    let pending = {
        let bridge = bridge.clone();
        tauri::async_runtime::spawn(async move { bridge.call_tool("list_jobs", json!({})).await })
    };
    let call_id = received.recv().unwrap();
    assert!(bridge
        .complete_call("intruder", &call_id, Ok(json!("forged")))
        .is_err());
    bridge
        .complete_call("main", &call_id, Ok(json!("real")))
        .unwrap();
    assert_eq!(run(pending).unwrap().text, "real");
    assert!(bridge
        .complete_call("main", &call_id, Ok(json!("again")))
        .is_err());
}

fn confirm_channel(
    bridge: &Bridge,
    webview: &str,
    approve: bool,
    requests: Arc<Mutex<Vec<ConfirmRequest>>>,
) -> Channel<ConfirmRequest> {
    let bridge = bridge.clone();
    let webview = webview.to_string();
    Channel::new(move |body| {
        let request: Value = decode(body);
        let id = request["id"].as_str().unwrap().to_string();
        requests.lock().unwrap().push(ConfirmRequest {
            id: id.clone(),
            app_name: request["appName"].as_str().unwrap().into(),
            tool: request["tool"].as_str().unwrap().into(),
            summary: request["summary"].as_str().unwrap().into(),
            arguments: request["arguments"].clone(),
        });
        bridge.respond_confirm(&webview, &id, approve).unwrap();
        Ok(())
    })
}

#[test]
fn write_tools_use_the_webview_summary_and_confirm_ui() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let kinds = Arc::new(Mutex::new(Vec::new()));
    let channel = {
        let kinds = kinds.clone();
        webview_channel(&bridge, "main", move |message| {
            kinds
                .lock()
                .unwrap()
                .push(message["kind"].as_str().unwrap().to_string());
            Some(match message["kind"].as_str() {
                Some("summary") => Ok(json!(format!(
                    "Delete job {} on staging",
                    message["args"]["id"]
                ))),
                _ => Ok(json!({"deleted": true})),
            })
        })
    };
    let mut delete = definition("delete_job", Access::Write);
    delete.has_confirm_summary = true;
    bridge
        .register_webview_tool(owner("main"), delete, channel)
        .unwrap();

    let requests = Arc::new(Mutex::new(Vec::new()));
    bridge.set_confirm_ui(
        owner("settings"),
        confirm_channel(&bridge, "settings", true, requests.clone()),
    );
    let result = run(bridge.call_tool("delete_job", json!({"id": "7"})));
    assert!(!result.is_error, "{}", result.text);
    assert_eq!(result.text, r#"{"deleted":true}"#);
    assert_eq!(*kinds.lock().unwrap(), vec!["summary", "call"]);
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].tool, "delete_job");
        assert_eq!(requests[0].summary, r#"Delete job "7" on staging"#);
        assert_eq!(requests[0].arguments, json!({"id": "7"}));
    }

    bridge.set_confirm_ui(
        owner("settings"),
        confirm_channel(&bridge, "settings", false, requests.clone()),
    );
    let result = run(bridge.call_tool("delete_job", json!({"id": "8"})));
    assert!(result.is_error);
    assert!(result.text.contains("declined"), "{}", result.text);
    assert_eq!(bridge.activity().last().unwrap().outcome, Outcome::Denied);
    assert_eq!(kinds.lock().unwrap().len(), 3, "the handler must not run");

    assert!(bridge.respond_confirm("settings", "999", true).is_err());
}

#[test]
fn a_failing_webview_summary_refuses_the_call_without_asking() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let kinds = Arc::new(Mutex::new(Vec::new()));
    let channel = {
        let kinds = kinds.clone();
        webview_channel(&bridge, "main", move |message| {
            kinds
                .lock()
                .unwrap()
                .push(message["kind"].as_str().unwrap().to_string());
            Some(match message["kind"].as_str() {
                Some("summary") => Err("job 7 does not exist".to_string()),
                _ => Ok(json!({"deleted": true})),
            })
        })
    };
    let mut delete = definition("delete_job", Access::Write);
    delete.has_confirm_summary = true;
    bridge
        .register_webview_tool(owner("main"), delete, channel)
        .unwrap();

    let requests = Arc::new(Mutex::new(Vec::new()));
    bridge.set_confirm_ui(
        owner("settings"),
        confirm_channel(&bridge, "settings", true, requests.clone()),
    );
    let result = run(bridge.call_tool("delete_job", json!({"id": "7"})));
    assert!(result.is_error);
    assert!(
        result.text.contains("job 7 does not exist"),
        "{}",
        result.text
    );
    assert!(
        requests.lock().unwrap().is_empty(),
        "the user must not be asked"
    );
    assert_eq!(*kinds.lock().unwrap(), vec!["summary"]);
}

#[test]
fn running_calls_show_phase_and_progress_until_the_call_ends() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let channel = {
        let bridge = bridge.clone();
        let seen = seen.clone();
        webview_channel(&bridge.clone(), "main", move |message| {
            if message["kind"] == "summary" {
                return Some(Ok(json!("Import 2 files")));
            }
            let call_id = message["callId"].as_str().unwrap();
            assert!(
                bridge
                    .report_progress(
                        "other",
                        call_id,
                        crate::Progress {
                            progress: 1.0,
                            total: None,
                            message: None,
                        },
                    )
                    .is_err(),
                "only the owning webview may report progress"
            );
            bridge
                .report_progress(
                    "main",
                    call_id,
                    crate::Progress {
                        progress: 1.0,
                        total: Some(2.0),
                        message: Some("Reading a.log".into()),
                    },
                )
                .unwrap();
            // Not finite: ignored, the last good report stays.
            bridge
                .report_progress(
                    "main",
                    call_id,
                    crate::Progress {
                        progress: f64::NAN,
                        total: None,
                        message: None,
                    },
                )
                .unwrap();
            seen.lock().unwrap().extend(bridge.running_calls());
            Some(Ok(json!("imported")))
        })
    };
    let mut import = definition("import_files", Access::Write);
    import.has_confirm_summary = true;
    bridge
        .register_webview_tool(owner("main"), import, channel)
        .unwrap();

    let phases = Arc::new(Mutex::new(Vec::new()));
    let confirm = {
        let bridge = bridge.clone();
        let phases = phases.clone();
        Channel::new(move |body| {
            let request: Value = decode(body);
            phases
                .lock()
                .unwrap()
                .extend(bridge.running_calls().into_iter().map(|call| call.phase));
            bridge
                .respond_confirm("main", request["id"].as_str().unwrap(), true)
                .unwrap();
            Ok(())
        })
    };
    bridge.set_confirm_ui(owner("main"), confirm);

    let result = run(bridge.call_tool("import_files", json!({"id": "x"})));
    assert!(!result.is_error, "{}", result.text);
    assert_eq!(*phases.lock().unwrap(), vec![crate::Phase::Confirming]);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let call = &seen[0];
    assert_eq!(call.tool, "import_files");
    assert_eq!(call.phase, crate::Phase::Running);
    assert_eq!(call.client, None);
    assert_eq!(
        call.progress,
        Some(crate::Progress {
            progress: 1.0,
            total: Some(2.0),
            message: Some("Reading a.log".into()),
        })
    );
    assert!(bridge.running_calls().is_empty());
    assert_eq!(bridge.activity().last().unwrap().id, call.id);
}

#[test]
fn unknown_tools_never_show_as_running() {
    let (app, _dir) = start();
    let bridge = app.agent_bridge().clone();
    let result = run(bridge.call_tool("missing", json!({})));
    assert!(result.is_error);
    assert!(bridge.running_calls().is_empty());
    assert_eq!(bridge.activity().len(), 1);
}

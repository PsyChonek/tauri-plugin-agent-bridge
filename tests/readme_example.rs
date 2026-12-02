//! Keeps the Rust tools example in docs/guide.md compiling and working. Only the runtime differs:
//! a real app uses `tauri::Builder::default()`, this uses the mock runtime.

use std::sync::Mutex;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::Manager;
use tauri_plugin_agent_bridge::{
    json, text, AgentBridgeExt, Builder, NoArgs, Page, PageArgs, Tool, ToolError,
};

#[derive(Default)]
struct LogStore {
    lines: Mutex<Vec<LogLine>>,
}

#[derive(Clone, Serialize)]
struct LogLine {
    minutes_ago: u32,
    level: String,
    message: String,
}

impl LogStore {
    fn search(&self, query: &str, since_minutes: Option<u32>) -> Vec<LogLine> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.message.contains(query))
            .filter(|line| since_minutes.is_none_or(|limit| line.minutes_ago <= limit))
            .cloned()
            .collect()
    }
}

#[derive(Deserialize, JsonSchema)]
struct SearchArgs {
    /// Text to look for in the message.
    query: String,
    /// Only lines from the last N minutes.
    since_minutes: Option<u32>,
    #[serde(flatten)]
    page: PageArgs,
}

#[derive(Deserialize, JsonSchema)]
struct RetryArgs {
    job_id: String,
    environment: String,
}

#[test]
fn readme_example_runs() {
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_builder()
        .manage(LogStore::default())
        .plugin(
            Builder::new("loglooker")
                .default_port(47821)
                .settings_path(dir.path().join("agent-bridge.json"))
                .confirm_with(|_request| async { true })
                .tool(Tool::read(
                    "search_logs",
                    "Search the loaded logs. Returns matching lines, newest first, 50 per page.",
                    |ctx, args: SearchArgs| async move {
                        let store = ctx.app().state::<LogStore>();
                        let hits = store.search(&args.query, args.since_minutes);
                        let page = Page::from_vec(hits, args.page.offset()?, args.page.limit_or(50, 200));
                        json(&page)
                    },
                ))
                .tool(
                    Tool::write(
                        "retry_job",
                        "Retry a failed job. Asks the user first.",
                        |_ctx, args: RetryArgs| async move {
                            if args.environment == "production" {
                                return Err(ToolError::new(
                                    "Retrying in production is not supported from the agent. Ask the user to do it in the app.",
                                ));
                            }
                            text(format!("Job {} queued for retry.", args.job_id))
                        },
                    )
                    .confirm_summary(|args: RetryArgs| {
                        format!("Retry job {} on {}", args.job_id, args.environment)
                    }),
                )
                .build(),
        )
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();

    app.state::<LogStore>().lines.lock().unwrap().extend([
        LogLine {
            minutes_ago: 2,
            level: "error".into(),
            message: "payment timeout".into(),
        },
        LogLine {
            minutes_ago: 30,
            level: "error".into(),
            message: "payment declined".into(),
        },
    ]);

    // Tools can also be added after startup, from anywhere with an AppHandle.
    app.handle()
        .agent_bridge()
        .register_tool(Tool::read(
            "count_lines",
            "Number of loaded log lines.",
            |ctx, _args: NoArgs| async move {
                let count = ctx.app().state::<LogStore>().lines.lock().unwrap().len();
                json(&json!({ "count": count }))
            },
        ))
        .unwrap();

    let bridge = app.agent_bridge().clone();
    tauri::async_runtime::block_on(async {
        let result = bridge
            .call_tool(
                "search_logs",
                json!({"query": "payment", "since_minutes": 10}),
            )
            .await;
        assert!(!result.is_error, "{}", result.text);
        let page: serde_json::Value = serde_json::from_str(&result.text).unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["level"], "error");

        let result = bridge
            .call_tool(
                "retry_job",
                json!({"job_id": "42", "environment": "staging"}),
            )
            .await;
        assert_eq!(result.text, "Job 42 queued for retry.");

        let result = bridge
            .call_tool(
                "retry_job",
                json!({"job_id": "42", "environment": "production"}),
            )
            .await;
        assert!(result.is_error);

        let result = bridge.call_tool("count_lines", json!({})).await;
        assert_eq!(result.text, r#"{"count":2}"#);
    });
}

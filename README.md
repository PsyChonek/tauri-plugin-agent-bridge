# tauri-plugin-agent-bridge

A Tauri 2 plugin that lets a running desktop app offer its own, curated tools to
AI agents such as Claude Code or any other MCP client.

You open the app, enable the bridge in its settings, and the agent can call the
app's real functionality: "search the logs from the last 10 minutes", "list the
failed jobs", "summarize this plan". The agent talks to the app over MCP
(Streamable HTTP) on `http://127.0.0.1:<port>/mcp`.

This is not a debugging or UI automation tool. Plugins such as `tauri-plugin-mcp`
and `tauri-plugin-mcp-bridge` let an agent take screenshots or run arbitrary IPC
during development. This plugin ships in release builds and exposes only the
tools you write, it is off by default, and every write action is confirmed by the
user.

- Tools are defined in Rust or in TypeScript (in the webview), whichever side
  owns the logic.
- Each tool has a name, a description, a JSON input schema and an access level
  (`read` or `write`).
- Write tools ask the user before they run (native dialog, or your own UI).
- Responses are kept small: compact JSON, paging helpers and a global byte cap.
- An activity log shows what the agent did, and a live list of running calls
  with their progress lets the app show what the agent is doing right now.

## Contents

- [How it works](#how-it-works)
- [Install](#install)
- [Rust tools](#rust-tools)
- [TypeScript tools](#typescript-tools)
- [Progress](#progress)
- [Settings screen](#settings-screen)
- [Activity indicator](#activity-indicator)
- [Connecting an agent](#connecting-an-agent)
- [Designing token-efficient tools](#designing-token-efficient-tools)
- [Write tools and confirmation](#write-tools-and-confirmation)
- [Security model](#security-model)
- [Testing your tools](#testing-your-tools)
- [API reference](#api-reference)
- [Troubleshooting](#troubleshooting)
- [Planned](#planned)

## How it works

```
Claude Code / MCP client
        |  POST http://127.0.0.1:<port>/mcp   (Authorization: Bearer <token>)
        v
+------------------- your Tauri app ---------------------+
|  agent-bridge plugin (MCP server, tools capability)   |
|    |-- Rust tool      -> async handler(ctx, args)     |
|    |-- TypeScript tool -> message to the webview that |
|                           registered it, result back  |
+--------------------------------------------------------+
```

- The server runs inside the app process, on the app's tokio runtime. It is
  built on the official Rust MCP SDK ([`rmcp`](https://crates.io/crates/rmcp))
  with its Streamable HTTP transport.
- Supported MCP methods: `initialize`, `ping`, `tools/list`, `tools/call`. The
  server sends `notifications/tools/list_changed` when tools are added or
  removed at runtime.
- The bridge is off until the user enables it. Settings are stored in
  `agent-bridge.json` in the app's config directory: enabled flag, port, token,
  and the write tools the user allowed without confirmation.
- When enabled, the server starts with the app. It starts and stops right away
  when the user toggles it.

## Install

The plugin is not published to crates.io or npm yet. Clone this repository next
to your app and depend on it by path.

Requirements: Tauri 2.10 or newer, Rust stable, Node 18 or newer for the guest
package.

### 1. Rust dependency

In your app's `src-tauri/Cargo.toml` (adjust the path to where you cloned the repo):

```toml
[dependencies]
tauri-plugin-agent-bridge = { path = "../../tauri-plugin-agent-bridge" }
# Needed to derive input schemas and parse arguments for Rust tools:
schemars = "1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

The plugin needs `schemars` 1.x. If your app already uses `schemars` 0.8 for
something else, add the 1.x one under a different name
(`schemars1 = { package = "schemars", version = "1" }`) and point the derive at
it with `#[schemars(crate = "schemars1")]`.

### 2. Register the plugin

```rust
// src-tauri/src/lib.rs
use tauri_plugin_agent_bridge::Builder as AgentBridge;

pub fn run() {
    tauri::Builder::default()
        .plugin(
            AgentBridge::new("loglooker") // MCP server name, short and lowercase
                .default_port(47821)       // fixed per app, see below
                .build(),
        )
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
```

Pick one fixed port per app and keep it. MCP client configurations are static,
so the port must not change between runs. The user can still change it in your
settings screen if it collides with something.

### 3. Capability

Add the plugin's default permission set to the capability file of the windows
that use the guest API, for example `src-tauri/capabilities/default.json`:

```json
{
  "permissions": [
    "core:default",
    "agent-bridge:default"
  ]
}
```

`agent-bridge:default` allows all plugin commands (status, enable, port, token,
auto-approve, activity, running calls, registering TypeScript tools, progress
and the confirm UI). `onActivity` and `onRunningCalls` use the core event API,
which `core:default` already allows.

### 4. Guest package (TypeScript)

In your app's `package.json` (adjust the path):

```json
{
  "dependencies": {
    "tauri-plugin-agent-bridge-api": "file:../tauri-plugin-agent-bridge/guest-js"
  }
}
```

Then run `npm install`. No build step is needed: the compiled output in
`guest-js/dist-js` is committed to this repository and the package `exports`
point at it. The declaration files import nothing, so type checking works
through the link.

npm installs a `file:` dependency as a symlink. Vite then resolves the
package's own `import '@tauri-apps/api/...'` from the linked folder, where it is
not installed, and the build fails with an unresolved import. Tell Vite to use
your app's copy:

```ts
// vite.config.ts
export default defineConfig({
  resolve: {
    dedupe: ['@tauri-apps/api'],
  },
})
```

(Alternatively install with `npm install --install-links`, which copies the
package instead of linking it. You then need to reinstall after pulling updates.)

If you change files in `guest-js/src`, rebuild with `npm install && npm run build`
inside `guest-js` and commit `dist-js`. CI fails when `dist-js` is out of date.

## Rust tools

A tool handler is an async function that receives a context and typed
arguments. The input schema is derived from the argument type with `schemars`,
including doc comments as descriptions, which the model reads.

```rust
use schemars::JsonSchema;
use serde::Deserialize;
use tauri::Manager;
use tauri_plugin_agent_bridge::{json, text, Builder, Page, PageArgs, Tool, ToolError};

#[derive(Deserialize, JsonSchema)]
struct SearchArgs {
    /// Text to look for in the message.
    query: String,
    /// Only lines from the last N minutes.
    since_minutes: Option<u32>,
    #[serde(flatten)]
    page: PageArgs, // adds `cursor` and `limit`
}

#[derive(Deserialize, JsonSchema)]
struct RetryArgs {
    job_id: String,
    environment: String,
}

let plugin = Builder::new("loglooker")
    .default_port(47821)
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
        .confirm_summary(|args: RetryArgs| format!("Retry job {} on {}", args.job_id, args.environment)),
    )
    .build();
```

This example is kept compiling by `tests/readme_example.rs`.

Details:

- `ctx.app()` is the `AppHandle`, so `ctx.app().state::<T>()` reaches your
  managed state. `ctx.tool_name()` and `ctx.max_response_bytes()` are also there.
- Handlers return `ToolResult` (`Result<ToolOutput, ToolError>`). Use the
  `json(&value)` and `text(string)` helpers to build the output.
- Any `std::error::Error` converts into `ToolError`, so `?` works. Write error
  messages for the model: what went wrong and what to try instead. Errors are
  sent as tool results with `isError: true`, not as protocol errors, so the
  model sees them.
- If the arguments do not match the type, the agent gets an
  `Invalid arguments: ...` tool error with the serde message.
- A handler that panics produces a tool error; the app keeps running.
- For tools without arguments use `NoArgs`: `|ctx, _args: NoArgs| async move { ... }`.
- To work with raw JSON instead of a typed struct, take `serde_json::Value` and
  set the schema yourself:

  ```rust
  Tool::read("raw_tool", "Description.", |_ctx, args: serde_json::Value| async move {
      text(args.to_string())
  })
  .input_schema(serde_json::json!({
      "type": "object",
      "properties": { "id": { "type": "string" } },
      "required": ["id"]
  }))
  ```

- `Tool::new(name, description, Access::Read | Access::Write, handler)` is the
  general form of `Tool::read` and `Tool::write`.

### Adding and removing tools at runtime

Anything with access to the `AppHandle` (or `App`, `Window`, ...) can change the
tool list. Connected clients get `notifications/tools/list_changed`.

```rust
use tauri_plugin_agent_bridge::AgentBridgeExt;

app.agent_bridge().register_tool(Tool::read("count_lines", "Number of loaded lines.",
    |ctx, _args: NoArgs| async move { json(&serde_json::json!({ "count": 42 })) },
))?;
app.agent_bridge().unregister_tool("count_lines");
```

Tool names must be unique across Rust and TypeScript tools, and use 1 to 64
characters of `A-Z a-z 0-9 _ - .`.

## TypeScript tools

Use these when the logic lives in the webview.

```ts
import { registerTool, paginate, pageArgsProperties } from 'tauri-plugin-agent-bridge-api'

const unregister = await registerTool<{ status?: string; cursor?: string; limit?: number }>({
  name: 'list_jobs',
  description: 'List jobs, newest first. Filter by status. 50 per page.',
  access: 'read', // default
  inputSchema: {
    type: 'object',
    properties: {
      status: { type: 'string', enum: ['failed', 'succeeded', 'processing'] },
      ...pageArgsProperties,
    },
  },
  handler: async (args) => {
    const jobs = await jobStore.list(args.status)
    return paginate(jobs.map(toSummary), args, { defaultLimit: 50 })
  },
})

// later, for example when the view unmounts
await unregister()
```

A write tool can provide the confirmation text:

```ts
await registerTool<{ jobId: string; environment: string }>({
  name: 'delete_job',
  description: 'Delete a job. Asks the user first.',
  access: 'write',
  inputSchema: {
    type: 'object',
    properties: { jobId: { type: 'string' }, environment: { type: 'string' } },
    required: ['jobId', 'environment'],
  },
  confirmSummary: (args) => `Delete job ${args.jobId} on ${args.environment}`,
  handler: async (args) => {
    await api.deleteJob(args.jobId, args.environment)
    return `Deleted job ${args.jobId}.`
  },
})
```

How it behaves:

- The handler's return value is the result. A string is sent as is, anything
  else as compact JSON. `undefined` becomes `OK`.
- Throw an `Error` to return a tool error; its message goes to the model.
- The call is routed to the webview that registered the tool. If it does not
  answer within 30 seconds (or `timeoutMs`), the agent gets a timeout error.
- The tool is removed when that webview reloads or its window is closed. A call
  that was in flight fails with a clear error, and later calls get "Unknown tool".
  After a reload, your code registers the tools again.
- Register each tool from one window only (usually the main window). The same
  name from a second window is rejected; the same window registering again (for
  example after hot reload) replaces the old registration.
- The arguments are validated only by your handler. The schema is for the model.

## Progress

A tool that takes more than a moment should say how far it got. The latest
report shows in the app's [activity indicator](#activity-indicator), and when
the MCP client sent a `progressToken` with the call, it also goes to the agent
as `notifications/progress`.

```rust
Tool::read("sync_logs", "Download new log files.", |ctx, _args: NoArgs| async move {
    let files = list_remote_files().await?;
    for (index, file) in files.iter().enumerate() {
        ctx.progress(index as f64, Some(files.len() as f64), Some(&format!("Downloading {file}")));
        download(file).await?;
    }
    text(format!("Downloaded {} files.", files.len()))
})
```

```ts
handler: async (args, context) => {
  for (const [index, job] of jobs.entries()) {
    context.progress(index, jobs.length, `Triggering ${job.id}`)
    await api.trigger(job.id)
  }
}
```

- `progress` should grow with every report. `total` is optional; without it the
  indicator shows the message and an indeterminate bar.
- Reports that are not finite numbers are ignored, messages are cut to 200
  characters.
- Reports closer than 100 ms to the previous one are dropped, except the one
  that reaches `total`, so a tool may report per item without flooding the
  webview or the client.
- For work on another thread or in a `'static` callback (`spawn_blocking`, a
  worker pool), take `ctx.progress_reporter()`: a cloneable handle with the same
  `report(progress, total, message)`.

## Settings screen

The plugin has no UI components, since every app styles its own. A settings
section needs roughly this:

```ts
import {
  getStatus, setEnabled, setPort, regenerateToken, setAutoApprove,
  getActivity, onActivity, type Status,
} from 'tauri-plugin-agent-bridge-api'

let status: Status = await getStatus()

status = await setEnabled(true)   // first enable generates the token
status = await setPort(47822)     // restarts the server if it is running
status = await regenerateToken()  // old token stops working immediately
status = await setAutoApprove('retry_job', true)

status.enabled        // user setting
status.running        // server is listening
status.error          // for example "Port 47821 is not available (...)"
status.mcpUrl         // http://127.0.0.1:47821/mcp
status.token          // show it only on request, offer a copy button
status.claudeCommand  // claude mcp add --transport http loglooker http://127.0.0.1:47821/mcp --header "Authorization: Bearer ..."
status.tools          // [{ name, description, access, autoApprove, source }]

const recent = await getActivity()          // oldest first, up to 200
const stop = await onActivity((entry) => {  // after every call
  // entry: { id, tool, access, args, durationMs, outcome: 'ok' | 'error' | 'denied', error, timestampMs }
})
```

Suggested content: an on/off switch, the status line (running, or the error),
the port, a "copy command" button for `claudeCommand`, a "regenerate token"
button, the tool list with an "allow without asking" switch for write tools,
and the recent activity.

The same operations exist in Rust on `app.agent_bridge()`: `status()`,
`set_enabled(bool).await`, `set_port(u16).await`, `regenerate_token()`,
`set_auto_approve(&str, bool)`, `activity()`, `running_calls()`.

## Activity indicator

An agent works in the background, so the app should show when it is using the
app: which tool runs, for how long, how far it got, and whether a write tool is
waiting for the user. `watchActivity` keeps that state for you:

```ts
import { watchActivity, type AgentActivity } from 'tauri-plugin-agent-bridge-api'

const stop = await watchActivity(({ running, recent }: AgentActivity) => {
  // running: calls in flight, oldest first
  //   { id, tool, access, args, client, phase: 'confirming' | 'running', startedMs,
  //     progress: { progress, total, message } | null }
  // recent: finished calls, newest first (the ActivityEntry shape)
})
```

It calls back right away with the current state and again after every change.
The lower-level pieces are `getRunningCalls()`, `onRunningCalls(callback)` (the
full list on every change, event `agent-bridge://running`) and the activity
functions above. A running call and its activity entry share the same `id`.

A good indicator is small and always visible while something runs (a pill in
the header or status bar), shows the tool, the client, the elapsed time and the
progress, stands out when a write tool waits for confirmation, and briefly shows
the outcome after the call ends.

## Connecting an agent

Claude Code: enable the bridge in the app, copy `claudeCommand` from the status
and run it in a terminal:

```
claude mcp add --transport http loglooker http://127.0.0.1:47821/mcp --header "Authorization: Bearer <token>"
```

Add `--scope user` to make it available in every directory instead of only the
current project.

Other MCP clients: configure a Streamable HTTP server with the URL from
`mcpUrl` and the header `Authorization: Bearer <token>`.

The app must be running for the tools to work. When the app is closed, the
client reports the server as unavailable.

## Designing token-efficient tools

Every token a tool returns costs context. Follow these conventions:

- **Summary first, details on request.** A search returns counts, ids and one
  line per hit. A separate tool such as `get_log_entry(id)` returns the full
  record. Say so in the descriptions, so the model knows how to drill down.
- **Page long lists.** Embed `PageArgs` (Rust) or `pageArgsProperties` (TS) in
  the arguments and return `Page` (`items`, `total`, `next_cursor`).
  `next_cursor` is `null` on the last page; the agent passes it back as `cursor`.
  Use `Page::from_vec(all, offset, limit)` when you have the full list, or
  `Page::from_window(items, offset, total)` when your query already applied
  offset and limit.
- **Filter on the server.** Offer the filters the model needs (time range,
  level, status) instead of returning everything.
- **Return compact JSON.** `json()` does not pretty-print. Leave out fields the
  model does not need.
- **The byte cap is the safety net.** Any response larger than the cap (default
  40 KB, set with `Builder::max_response_bytes`) is cut and ends with a notice
  telling the agent the full size and to narrow the request or page. Truncated
  JSON is no longer valid JSON, so design tools to stay under the cap.

The server also sends this guidance in the MCP `instructions` when the agent
connects. Replace it with `Builder::instructions(...)`.

## Write tools and confirmation

A write tool (`Tool::write` in Rust, `access: 'write'` in TS) asks the user
before every call, unless the user allowed that tool with `setAutoApprove`.

Who answers, in this order:

1. A Rust confirmer set with `Builder::confirm_with(|request| async { ... })`.
2. A webview that called `onConfirmRequest(handler)`. Use this to show the
   question in your own UI:

   ```ts
   import { onConfirmRequest } from 'tauri-plugin-agent-bridge-api'

   await onConfirmRequest(async (request) => {
     // request: { id, appName, tool, summary, arguments }
     return await myDialog.ask(`${request.summary}\n\nAllow?`) // true allows
   })
   ```

   Return `undefined` to answer later with `respondToConfirm(request.id, approved)`.
   When that webview reloads or closes, the native dialog is used again.
3. The native dialog: a small Allow/Deny window with the app name, the tool name
   and the summary.

The summary comes from `confirm_summary` (Rust) or `confirmSummary` (TS). Name
what matters there, especially the target environment. Without one, the dialog
shows the arguments as JSON.

A summary that fails refuses the call: the user is not asked and the agent gets
the error message. This is also how a write tool rejects bad arguments before a
dialog appears. In Rust, `confirm_summary_with` receives the `AppHandle` and
returns a `Result`, so it can look up what the call will really touch and
return `Err(ToolError::new(...))`. In TypeScript, throw from `confirmSummary`.
Arguments that do not deserialize into the summary's type are refused the same
way. Show every value the handler will send, not only the headline ones, and
build the summary and the request from the same parsed data so they cannot
drift apart.

If the user declines, the agent gets "The user declined to run ...". If nobody
answers within 120 seconds (`Builder::confirm_timeout`), the call is declined.
A native dialog that is still open after the timeout no longer has any effect.

## Security model

- The server binds `127.0.0.1` only.
- Every request needs `Authorization: Bearer <token>`. The token is 32 random
  bytes from the OS, generated on first enable, compared in constant time, and
  replaceable with `regenerateToken`.
- Requests with an `Origin` header are rejected (browsers always send one), and
  the `Host` header must be `127.0.0.1`, `localhost` or `[::1]`. Together this
  blocks web pages and DNS rebinding.
- The token is never logged and never sent in events. Only `getStatus()` (and
  `status()` in Rust) return it. The `Debug` output of `Status` redacts it.
- The token is stored in plain text in `agent-bridge.json` in the app config
  directory, readable by the current OS user. Anything running as that user can
  read it, which is the same trust level as the app itself.
- Only the tools you register are reachable. There is no generic IPC, eval or
  screenshot access.
- Write tools are confirmed by the user unless the user decided otherwise.

## Testing your tools

`AgentBridge::call_tool(name, args)` runs a tool exactly like an agent call
(confirmation, byte cap, activity log) without HTTP. Combined with Tauri's mock
runtime (`tauri = { features = ["test"] }` in dev-dependencies):

```rust
let app = tauri::test::mock_builder()
    .manage(LogStore::default())
    .plugin(
        tauri_plugin_agent_bridge::Builder::new("loglooker")
            .settings_path(temp_dir.join("agent-bridge.json")) // keep tests out of the real config dir
            .confirm_with(|_request| async { true })          // no dialog in tests
            .tool(search_tool())
            .build(),
    )
    .build(tauri::test::mock_context(tauri::test::noop_assets()))
    .unwrap();

let result = tauri::async_runtime::block_on(
    app.agent_bridge().call_tool("search_logs", serde_json::json!({ "query": "timeout" })),
);
assert!(!result.is_error, "{}", result.text);
```

On Windows, a test binary that links the plugin needs the Common Controls v6
manifest, otherwise it exits with `STATUS_ENTRYPOINT_NOT_FOUND`. A normal Tauri
app binary already has it. See `build.rs` in this repository for how the
plugin embeds it into its own tests.
`cargo:rustc-link-arg-tests` only reaches integration test targets (`tests/`).
If your unit tests inside the lib start the plugin, the lib test binary needs
the manifest too.

## API reference

### Rust

```rust
// Plugin setup
Builder::<R>::new(name: impl Into<String>) -> Builder<R>
    .default_port(u16)                         // default 47800, set your own
    .display_name(impl Into<String>)           // shown in the dialog, default: product name
    .max_response_bytes(usize)                 // default 40 KB, minimum 1024
    .webview_tool_timeout(Duration)            // default 30 s
    .confirm_timeout(Duration)                 // default 120 s
    .instructions(impl Into<String>)           // MCP instructions sent on connect
    .settings_path(impl Into<PathBuf>)         // default <app config dir>/agent-bridge.json
    .confirm_with(Fn(ConfirmRequest) -> impl Future<Output = bool>)
    .tool(Tool<R>)
    .build() -> TauriPlugin<R>

// Tools
Tool::read(name, description, Fn(ToolContext<R>, A) -> impl Future<Output = ToolResult>) -> Tool<R>
Tool::write(name, description, handler) -> Tool<R>
Tool::new(name, description, Access, handler) -> Tool<R>
    .input_schema(serde_json::Value) -> Tool<R>
    .confirm_summary(Fn(A) -> String) -> Tool<R>
    .confirm_summary_with(Fn(&AppHandle<R>, A) -> Result<String, ToolError>) -> Tool<R>
// A: serde::de::DeserializeOwned + schemars::JsonSchema (or serde_json::Value)

ToolContext<R>: app() -> &AppHandle<R>, tool_name() -> &str, max_response_bytes() -> usize,
    progress(f64, Option<f64>, Option<&str>), progress_reporter() -> ProgressReporter
ProgressReporter: Clone + Send + Sync + 'static, report(f64, Option<f64>, Option<&str>)
type ToolResult = Result<ToolOutput, ToolError>;
ToolError::new(impl Into<String>), ToolError::invalid_arguments(impl Display), From<E: std::error::Error>
enum Access { Read, Write }
struct NoArgs {}

// Output helpers
fn json<T: Serialize + ?Sized>(&T) -> ToolResult
fn text(impl Into<String>) -> ToolResult
ToolOutput::text(..), ToolOutput::json(..) -> Result<ToolOutput, ToolError>
struct Page<T> { items: Vec<T>, total: usize, next_cursor: Option<String> }
    Page::new(items, total, next_cursor), Page::from_vec(all, offset, limit), Page::from_window(items, offset, total)
struct PageArgs { cursor: Option<String>, limit: Option<usize> }
    .offset() -> Result<usize, ToolError>, .limit_or(default, max) -> usize

// Runtime handle: app.agent_bridge() via the AgentBridgeExt trait
AgentBridge<R>:
    register_tool(Tool<R>) -> Result<()>
    unregister_tool(&str) -> bool
    status() -> Status
    async set_enabled(bool) -> Result<Status>
    async set_port(u16) -> Result<Status>
    regenerate_token() -> Result<Status>
    set_auto_approve(&str, bool) -> Result<Status>
    activity() -> Vec<ActivityEntry>
    running_calls() -> Vec<RunningCall>
    async call_tool(&str, serde_json::Value) -> CallResult { text, is_error }

const ACTIVITY_EVENT: &str = "agent-bridge://activity";
const RUNNING_EVENT: &str = "agent-bridge://running"; // payload: Vec<RunningCall>
```

### TypeScript (`tauri-plugin-agent-bridge-api`)

```ts
registerTool<Args>(tool: ToolDefinition<Args>): Promise<() => Promise<void>>
//   ToolDefinition: { name, description, inputSchema?, access?: 'read' | 'write',
//                     handler(args, context), confirmSummary?(args), timeoutMs? }
//   context.progress(progress: number, total?: number, message?: string)
getStatus(): Promise<Status>
setEnabled(enabled: boolean): Promise<Status>
setPort(port: number): Promise<Status>
regenerateToken(): Promise<Status>
setAutoApprove(tool: string, allowed: boolean): Promise<Status>
getActivity(): Promise<ActivityEntry[]>
onActivity(callback: (entry: ActivityEntry) => void): Promise<() => void>
getRunningCalls(): Promise<RunningCall[]>
onRunningCalls(callback: (calls: RunningCall[]) => void): Promise<() => void>
watchActivity(callback: (activity: { running, recent }) => void, options?: { recentLimit? }): Promise<() => void>
onConfirmRequest(handler: (request: ConfirmRequest) => boolean | undefined | Promise<boolean | undefined>): Promise<() => Promise<void>>
respondToConfirm(id: string, approved: boolean): Promise<void>
paginate<T>(all: readonly T[], args?: { cursor?, limit? }, options?: { defaultLimit?, maxLimit? }): Page<T>
pageArgsProperties: JsonSchema properties for cursor and limit
ACTIVITY_EVENT = 'agent-bridge://activity'
RUNNING_EVENT = 'agent-bridge://running'
```

### Plugin commands

All are covered by `agent-bridge:default`: `get_status`, `set_enabled`,
`set_port`, `regenerate_token`, `set_auto_approve`, `get_activity`,
`get_running`, `report_progress`, `register_tool`, `unregister_tool`,
`complete_call`, `register_confirm_ui`, `unregister_confirm_ui`,
`respond_confirm`. Individual `allow-*` and `deny-*`
permissions are listed in `permissions/autogenerated/reference.md`.

## Troubleshooting

- **`status.error` says the port is not available.** Another copy of the app,
  or another program, is using it. Close it or change the port. On Windows,
  ports reserved by Hyper-V or WSL show up as "access denied"; pick another one.
  The app keeps running either way.
- **The agent says the server is unreachable.** The app is not running, the
  bridge is disabled, or the port changed. Check `getStatus()`.
- **401 Unauthorized.** The token was regenerated or copied wrong. Run the new
  `claudeCommand` (remove the old entry first with `claude mcp remove <name>`).
- **A TypeScript tool disappeared.** Its webview reloaded or its window closed.
  Register tools again on startup of that window.
- **"a tool named ... is already registered".** Names are global. Two windows
  running the same code both call `registerTool`; register from one window only.
- **The confirmation dialog appears behind other windows.** It has no parent
  window. Use `onConfirmRequest` to show the question in your own UI instead.
- **Linux:** the native dialog uses the xdg desktop portal backend of `rfd`,
  which shows message dialogs through `zenity`. Install `zenity` or use
  `onConfirmRequest`.
- **Session expired.** An MCP session ends after 12 hours without traffic, and
  all sessions end when the app restarts or the bridge is toggled. Clients then
  get HTTP 404 and, per the MCP spec, start a new session. If a client keeps
  failing, reconnect it (in Claude Code: `/mcp`).

## Planned

- A stdio shim, for MCP clients that only speak stdio.
- Publishing to crates.io and npm.

## Development

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cd guest-js && npm ci && npm run typecheck && npm run build && npm test
```

The integration tests in `tests/` start the plugin on Tauri's mock runtime and
speak MCP JSON-RPC over real HTTP to it.

## License

MIT, see [LICENSE](LICENSE).

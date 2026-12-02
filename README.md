<p align="center">
  <img src="docs/assets/banner.png" alt="tauri-plugin-agent-bridge: let AI agents use your desktop app, safely" width="100%">
</p>

<p align="center">
  <a href="https://github.com/PsyChonek/tauri-plugin-agent-bridge/actions/workflows/ci.yml"><img src="https://github.com/PsyChonek/tauri-plugin-agent-bridge/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://crates.io/crates/tauri-plugin-agent-bridge"><img src="https://img.shields.io/crates/v/tauri-plugin-agent-bridge?logo=rust&color=orange" alt="crates.io"></a>
  <a href="https://www.npmjs.com/package/tauri-plugin-agent-bridge-api"><img src="https://img.shields.io/npm/v/tauri-plugin-agent-bridge-api?logo=npm&color=cb3837" alt="npm"></a>
  <a href="https://docs.rs/tauri-plugin-agent-bridge"><img src="https://img.shields.io/docsrs/tauri-plugin-agent-bridge?logo=docs.rs" alt="docs.rs"></a>
  <img src="https://img.shields.io/badge/Tauri-2-24c8db?logo=tauri" alt="Tauri 2">
  <img src="https://img.shields.io/badge/MCP-Streamable%20HTTP-8b5cf6" alt="MCP Streamable HTTP">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

<p align="center">
  <b>Your desktop app already knows how to search its logs, list its jobs and explain its data.<br>
  This plugin lets Claude Code and other MCP agents ask it to.</b>
</p>

---

Turn on **AI access** in your Tauri app and an agent can call the app's real
features while it runs: _"search the logs from the last 10 minutes"_, _"which
jobs failed tonight?"_, _"why is this query plan slow?"_. The plugin runs a small
MCP server inside your app, exposes only the tools you write, asks the user
before anything changes, and shows what the agent is doing while it does it.

<p align="center">
  <img src="docs/assets/activity-indicator.png" alt="The activity indicator in a Tauri app: a write call waits for confirmation, a read call shows progress, recent calls list their outcome" width="820">
  <br>
  <sub>The activity panel in <a href="https://github.com/PsyChonek/HangRemote">HangRemote</a>: one call waits for the user, one reports progress, recent calls show their outcome.</sub>
</p>

## Highlights

- **Your tools, nothing else.** Write tools in Rust or TypeScript, whichever
  side owns the logic. No generic IPC, eval or screenshots are exposed.
- **Off until the user says so.** The server binds `127.0.0.1` only, needs a
  bearer token, and rejects browser requests and DNS rebinding.
- **Writes are confirmed.** Every write tool asks first, in a native dialog or
  in your own UI, with a summary of exactly what will run.
- **The user sees the agent work.** Live running calls with progress, waiting
  confirmations and outcomes, ready for an indicator like the one above.
- **Built for small contexts.** Compact JSON, cursor paging helpers and a hard
  response byte cap keep tool results cheap in tokens.
- **Ships in release builds.** This is a product feature, not a dev-only
  debugging hook.
- **Typed and tested.** Input schemas are derived from your Rust types, and the
  test suite speaks real MCP over HTTP to the plugin on Tauri's mock runtime.

## Quick start

**1. Install**

```sh
cargo add tauri-plugin-agent-bridge
cargo add schemars@1 serde_json && cargo add serde --features derive
npm install tauri-plugin-agent-bridge-api
```

and add `"agent-bridge:default"` to your capability's `permissions`.

**2. Register the plugin and a tool**

```rust
use schemars::JsonSchema;
use serde::Deserialize;
use tauri::Manager;
use tauri_plugin_agent_bridge::{json, Builder, Page, PageArgs, Tool};

#[derive(Deserialize, JsonSchema)]
struct SearchArgs {
    /// Text to look for in the message.
    query: String,
    #[serde(flatten)]
    page: PageArgs, // adds `cursor` and `limit`
}

tauri::Builder::default()
    .plugin(
        Builder::new("loglooker")      // MCP server name
            .default_port(47821)       // fixed per app
            .tool(Tool::read(
                "search_logs",
                "Search the loaded logs. Newest first, 50 per page.",
                |ctx, args: SearchArgs| async move {
                    ctx.progress(0.0, None, Some("Scanning files"));
                    let hits = ctx.app().state::<LogStore>().search(&args.query);
                    json(&Page::from_vec(hits, args.page.offset()?, args.page.limit_or(50, 200)))
                },
            ))
            .build(),
    )
```

Prefer TypeScript? Register the tool from the webview instead:

```ts
import { registerTool } from 'tauri-plugin-agent-bridge-api'

await registerTool<{ jobId: string }>({
  name: 'trigger_job',
  description: 'Run a job now. Asks the user first.',
  access: 'write',
  inputSchema: { type: 'object', properties: { jobId: { type: 'string' } }, required: ['jobId'] },
  confirmSummary: (args) => `Run job ${args.jobId} now`,
  handler: async (args) => api.trigger(args.jobId),
})
```

**3. Connect an agent**

Enable AI access in your settings screen (`setEnabled(true)`), then run the
ready-made command from `getStatus().claudeCommand`:

```sh
claude mcp add --transport http loglooker http://127.0.0.1:47821/mcp --header "Authorization: Bearer <token>"
```

Any other MCP client works the same way: a Streamable HTTP server at the URL,
with the bearer header.

## Show the user what the agent is doing

An agent works in the background, so the app should make it visible.
`watchActivity` gives you everything an indicator needs:

```ts
import { watchActivity } from 'tauri-plugin-agent-bridge-api'

await watchActivity(({ running, recent }) => {
  // running: [{ tool, client, phase: 'confirming' | 'running', startedMs,
  //             progress: { progress, total, message } }]
  // recent:  finished calls with outcome and duration, newest first
})
```

Tools report progress with `ctx.progress(done, total, message)` in Rust or
`context.progress(...)` in TypeScript. The same reports go to the agent as MCP
progress notifications when its client asks for them.

## How it compares

|                                   | agent-bridge | dev-time MCP debug plugins |
| --------------------------------- | :----------: | :------------------------: |
| Ships in release builds           |     yes      |             no             |
| Exposes only your curated tools   |     yes      |   no (IPC, eval, screenshots) |
| User confirms every write         |     yes      |             no             |
| Off by default, token protected   |     yes      |           varies           |
| Live activity and progress for the UI |  yes      |             no             |

Use a debug plugin to let an agent poke at your app while you develop it. Use
this one to let your users' agents work _with_ your app.

## How it works

```mermaid
flowchart LR
    A[Claude Code<br/>or any MCP client] -- "POST /mcp<br/>Bearer token" --> S
    subgraph App["Your Tauri app"]
        S[agent-bridge<br/>MCP server on 127.0.0.1]
        S --> R[Rust tools<br/>async handlers]
        S --> W[TypeScript tools<br/>in the webview]
        S -. confirm writes .-> U[Native dialog<br/>or your UI]
        S -. running calls, progress .-> I[Activity indicator]
    end
```

The server runs on the app's own tokio runtime, built on the official Rust MCP
SDK ([`rmcp`](https://crates.io/crates/rmcp)) with the Streamable HTTP
transport. It supports `initialize`, `ping`, `tools/list` and `tools/call`, and
tells connected clients when the tool list changes.

## Documentation

The **[integration guide](docs/guide.md)** covers everything in depth:

- [Install](docs/guide.md#install) and [working from a local checkout](docs/guide.md#working-from-a-local-checkout)
- [Rust tools](docs/guide.md#rust-tools) and [TypeScript tools](docs/guide.md#typescript-tools)
- [Progress](docs/guide.md#progress) and the [activity indicator](docs/guide.md#activity-indicator)
- [Settings screen](docs/guide.md#settings-screen) and [connecting an agent](docs/guide.md#connecting-an-agent)
- [Designing token-efficient tools](docs/guide.md#designing-token-efficient-tools)
- [Write tools and confirmation](docs/guide.md#write-tools-and-confirmation)
- [Security model](docs/guide.md#security-model) and [testing your tools](docs/guide.md#testing-your-tools)
- [API reference](docs/guide.md#api-reference) and [troubleshooting](docs/guide.md#troubleshooting)

## Used in

- **[HangRemote](https://github.com/PsyChonek/HangRemote)**: manage Hangfire
  recurring jobs. Agents list, trigger, pause and reschedule jobs, with
  production changes confirmed by typing the environment name.
- **[LogLooker](https://github.com/PsyChonek/LogLooker)**: fetch and
  cross-search log files. Agents sync new logs and search them, with live
  progress per file.
- **[SQL Plan For Dummies](https://github.com/PsyChonek/SqlPlanForDummies)**:
  explain SQL Server execution plans and Extended Events. Agents read the loaded
  plan and XEL data.

Using it in your app? Open a pull request and add it here.

## Roadmap

- A stdio shim for MCP clients that only speak stdio.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cd guest-js && npm ci && npm run typecheck && npm run build && npm test
```

The integration tests in `tests/` start the plugin on Tauri's mock runtime and
speak MCP JSON-RPC over real HTTP to it. Issues and pull requests are welcome.

## License

MIT, see [LICENSE](LICENSE).

# tauri-plugin-agent-bridge-api

TypeScript bindings for [tauri-plugin-agent-bridge](https://github.com/PsyChonek/tauri-plugin-agent-bridge), a Tauri 2 plugin
that lets AI agents such as Claude Code use your app over MCP.

```sh
npm install https://github.com/PsyChonek/tauri-plugin-agent-bridge/releases/download/v0.1.0/tauri-plugin-agent-bridge-api-0.1.0.tgz
```

```ts
import { registerTool, watchActivity } from 'tauri-plugin-agent-bridge-api'

// Expose a function of your app to agents. Write tools ask the user first.
await registerTool<{ jobId: string }>({
  name: 'trigger_job',
  description: 'Run a job now. Asks the user first.',
  access: 'write',
  inputSchema: { type: 'object', properties: { jobId: { type: 'string' } }, required: ['jobId'] },
  confirmSummary: (args) => `Run job ${args.jobId} now`,
  handler: async (args, context) => {
    context.progress(0, 1, 'Starting')
    return api.trigger(args.jobId)
  },
})

// Show the user what the agent is doing.
await watchActivity(({ running, recent }) => render(running, recent))
```

The package also covers the settings screen (`getStatus`, `setEnabled`,
`setPort`, `regenerateToken`, `setAutoApprove`), confirmations in your own UI
(`onConfirmRequest`) and paging helpers (`paginate`, `pageArgsProperties`).

The Rust side of the plugin is the `tauri-plugin-agent-bridge` crate in the
same [repository](https://github.com/PsyChonek/tauri-plugin-agent-bridge), used as a git dependency. Both are distributed from
GitHub releases, not from crates.io or npm. See the [integration guide](https://github.com/PsyChonek/tauri-plugin-agent-bridge/blob/main/docs/guide.md) for the full
documentation.

MIT licensed.

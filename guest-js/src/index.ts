/**
 * Guest bindings for tauri-plugin-agent-bridge.
 *
 * - `registerTool` exposes a TypeScript function to AI agents as an MCP tool.
 * - `getStatus`, `setEnabled`, `setPort`, `regenerateToken`, `setAutoApprove`,
 *   `getActivity` and `onActivity` back a settings screen.
 * - `watchActivity` (or `getRunningCalls` and `onRunningCalls`) backs an
 *   indicator that shows what an agent is doing right now.
 * - `onConfirmRequest` replaces the native confirmation dialog with your own UI.
 *
 * The public types are self-contained on purpose: the declaration files do not
 * import anything, so type checking works even when the package is linked with
 * a `file:` dependency.
 */
import { Channel, invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

const COMMAND = 'plugin:agent-bridge|'

/** Event emitted with an {@link ActivityEntry} after every tool call. */
export const ACTIVITY_EVENT = 'agent-bridge://activity'

/**
 * Event emitted with the full list of {@link RunningCall}s whenever a call
 * starts, reports progress, changes phase or ends.
 */
export const RUNNING_EVENT = 'agent-bridge://running'

export type Access = 'read' | 'write'
export type ToolSource = 'rust' | 'webview'
export type Outcome = 'ok' | 'error' | 'denied'
/** `confirming`: a write tool waits for the user to allow it. */
export type Phase = 'confirming' | 'running'
export type JsonSchema = Record<string, unknown>
export type Unregister = () => Promise<void>
export type Unlisten = () => void

export interface ToolInfo {
  name: string
  description: string
  access: Access
  /** The user allowed this write tool to run without confirmation. */
  autoApprove: boolean
  source: ToolSource
}

export interface Status {
  enabled: boolean
  running: boolean
  port: number
  /** Why the server is not running although it is enabled, for example a busy port. */
  error: string | null
  /** Bearer token for MCP clients. Show it only on request. */
  token: string | null
  mcpUrl: string
  /** Ready-to-paste `claude mcp add` command. `null` until the bridge was enabled once. */
  claudeCommand: string | null
  tools: ToolInfo[]
}

/** Progress a tool reported, the same shape as an MCP progress notification. */
export interface Progress {
  /** Work done so far. */
  progress: number
  /** Total amount of work, when it is known. */
  total: number | null
  message: string | null
}

/** A tool call that has not finished yet. */
export interface RunningCall {
  /** The same id as the {@link ActivityEntry} written when the call ends. */
  id: number
  tool: string
  access: Access
  /** Compact JSON of the arguments, cut to 200 characters. */
  args: string
  /** Name of the MCP client that made the call, for example "claude-code". */
  client: string | null
  phase: Phase
  /** Unix time in milliseconds when the call arrived. */
  startedMs: number
  progress: Progress | null
}

/** Passed to a TypeScript tool handler next to its arguments. */
export interface ToolCallContext {
  /**
   * Show how far a long call got, in the app's activity indicator and to the
   * agent if its client asked for progress. `progress` should grow with every
   * report; pass `total` when it is known.
   */
  progress(progress: number, total?: number, message?: string): void
}

export interface ActivityEntry {
  id: number
  tool: string
  /** `null` when the agent called a tool that does not exist. */
  access: Access | null
  /** Compact JSON of the arguments, cut to 200 characters. */
  args: string
  durationMs: number
  outcome: Outcome
  error: string | null
  /** Unix time in milliseconds when the call finished. */
  timestampMs: number
}

export interface ConfirmRequest {
  id: string
  appName: string
  tool: string
  summary: string
  arguments: unknown
}

export interface ToolDefinition<Args = any> {
  /** 1 to 64 characters of A-Z, a-z, 0-9, `_`, `-` or `.`. */
  name: string
  /** Tell the model what the tool does, when to use it and what it returns. */
  description: string
  /** JSON Schema of the arguments object. Defaults to `{ "type": "object" }`. */
  inputSchema?: JsonSchema
  /** Defaults to `'read'`. Write tools ask the user before they run. */
  access?: Access
  /**
   * Runs the tool. Return a string to send it as is, anything else is sent as
   * compact JSON. Throw an `Error` to send its message back as a tool error.
   * Use `context.progress` to report progress of long calls.
   */
  handler: (args: Args, context: ToolCallContext) => unknown
  /** Text for the confirmation dialog of a write tool, built from the arguments. */
  confirmSummary?: (args: Args) => string | Promise<string>
  /** How long the call may take. Defaults to the plugin setting (30 seconds). */
  timeoutMs?: number
}

interface CallMessage {
  kind: 'call' | 'summary'
  callId: string
  tool: string
  args: unknown
}

type Completion =
  | { callId: string; ok: true; result: unknown }
  | { callId: string; ok: false; error: string }

/**
 * Expose a TypeScript function as a tool. Calls are routed to this webview;
 * the tool disappears when the webview reloads or its window closes.
 *
 * Resolves to a function that removes the tool again.
 */
export async function registerTool<Args = any>(tool: ToolDefinition<Args>): Promise<Unregister> {
  const channel = new Channel<CallMessage>()
  channel.onmessage = (message) => {
    void answerCall(tool, message)
  }
  await invoke(`${COMMAND}register_tool`, {
    tool: {
      name: tool.name,
      description: tool.description,
      inputSchema: tool.inputSchema ?? null,
      access: tool.access ?? 'read',
      timeoutMs: tool.timeoutMs ?? null,
      hasConfirmSummary: tool.confirmSummary !== undefined,
    },
    onCall: channel,
  })
  return async () => {
    await invoke(`${COMMAND}unregister_tool`, { name: tool.name })
  }
}

async function answerCall<Args>(tool: ToolDefinition<Args>, message: CallMessage): Promise<void> {
  let completion: Completion
  try {
    const args = message.args as Args
    let result: unknown
    if (message.kind === 'summary') {
      if (tool.confirmSummary === undefined) {
        throw new Error(`The tool '${tool.name}' cannot build a confirmation summary.`)
      }
      result = await tool.confirmSummary(args)
    } else {
      result = await tool.handler(args, callContext(message.callId))
    }
    completion = { callId: message.callId, ok: true, result: result === undefined ? 'OK' : result }
  } catch (error) {
    completion = { callId: message.callId, ok: false, error: errorMessage(error) }
  }
  try {
    await invoke(`${COMMAND}complete_call`, completion)
  } catch (error) {
    // Usually the call already timed out. If the result could not be sent
    // (for example it is not serializable), tell the agent why.
    if (completion.ok) {
      await invoke(`${COMMAND}complete_call`, {
        callId: message.callId,
        ok: false,
        error: `The tool result could not be sent: ${errorMessage(error)}`,
      }).catch(() => undefined)
    }
  }
}

function callContext(callId: string): ToolCallContext {
  return {
    progress(progress, total, message) {
      // Reports after the call ended are rejected; they have nothing to update.
      invoke(`${COMMAND}report_progress`, {
        callId,
        progress: { progress, total: total ?? null, message: message ?? null },
      }).catch(() => undefined)
    },
  }
}

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message
  if (typeof error === 'string') return error
  try {
    return JSON.stringify(error)
  } catch {
    return String(error)
  }
}

/** Current state, including the token and the ready-made `claude mcp add` command. */
export function getStatus(): Promise<Status> {
  return invoke<Status>(`${COMMAND}get_status`)
}

/** Start or stop the MCP server. The first enable generates the token. */
export function setEnabled(enabled: boolean): Promise<Status> {
  return invoke<Status>(`${COMMAND}set_enabled`, { enabled })
}

/** Change the port. A running server restarts on it. */
export function setPort(port: number): Promise<Status> {
  return invoke<Status>(`${COMMAND}set_port`, { port })
}

/** Replace the token. Clients using the old one are rejected from the next request. */
export function regenerateToken(): Promise<Status> {
  return invoke<Status>(`${COMMAND}regenerate_token`)
}

/** Let a write tool run without confirmation, or ask again. */
export function setAutoApprove(tool: string, allowed: boolean): Promise<Status> {
  return invoke<Status>(`${COMMAND}set_auto_approve`, { tool, allowed })
}

/** Recent tool calls, oldest first (up to 200). */
export function getActivity(): Promise<ActivityEntry[]> {
  return invoke<ActivityEntry[]>(`${COMMAND}get_activity`)
}

/** Called after every tool call. */
export async function onActivity(callback: (entry: ActivityEntry) => void): Promise<Unlisten> {
  return listen<ActivityEntry>(ACTIVITY_EVENT, (event) => callback(event.payload))
}

/** Calls that have not finished yet, oldest first. */
export function getRunningCalls(): Promise<RunningCall[]> {
  return invoke<RunningCall[]>(`${COMMAND}get_running`)
}

/** Called with the full list of running calls whenever it changes. */
export async function onRunningCalls(callback: (calls: RunningCall[]) => void): Promise<Unlisten> {
  return listen<RunningCall[]>(RUNNING_EVENT, (event) => callback(event.payload))
}

/** What an activity indicator needs: the calls in flight and the latest finished ones. */
export interface AgentActivity {
  running: RunningCall[]
  /** Finished calls, newest first. */
  recent: ActivityEntry[]
}

/**
 * Keep an activity indicator up to date. Calls `callback` with the current
 * state right away and after every change. Resolves to a function that stops
 * watching.
 */
export async function watchActivity(
  callback: (activity: AgentActivity) => void,
  options: { recentLimit?: number } = {},
): Promise<Unlisten> {
  const limit = Math.max(1, options.recentLimit ?? 20)
  let running: RunningCall[] = []
  let recent: ActivityEntry[] = []
  let runningEventSeen = false
  const publish = () => callback({ running, recent })
  const addRecent = (entries: ActivityEntry[]) => {
    const byId = new Map(recent.map((entry) => [entry.id, entry]))
    for (const entry of entries) byId.set(entry.id, entry)
    recent = [...byId.values()].sort((a, b) => b.id - a.id).slice(0, limit)
  }

  // Listen first, then load the current state, so nothing falls in between.
  const stopRunning = await onRunningCalls((calls) => {
    runningEventSeen = true
    running = calls
    publish()
  })
  const stopActivity = await onActivity((entry) => {
    addRecent([entry])
    publish()
  })
  const [current, history] = await Promise.all([getRunningCalls(), getActivity()])
  if (!runningEventSeen) running = current
  addRecent(history)
  publish()
  return () => {
    stopRunning()
    stopActivity()
  }
}

/**
 * Show write tool confirmations in this webview instead of the native dialog.
 *
 * Return `true` to allow the call and `false` to decline it. Return
 * `undefined` to answer later with {@link respondToConfirm}. If this webview
 * reloads or closes, the native dialog is used again. Unanswered requests are
 * declined after the plugin's confirm timeout (120 seconds by default).
 */
export async function onConfirmRequest(
  handler: (request: ConfirmRequest) => boolean | undefined | Promise<boolean | undefined>,
): Promise<Unregister> {
  const channel = new Channel<ConfirmRequest>()
  channel.onmessage = (request) => {
    void (async () => {
      let approved: boolean | undefined
      try {
        approved = await handler(request)
      } catch {
        approved = false
      }
      if (approved !== undefined) {
        await respondToConfirm(request.id, approved).catch(() => undefined)
      }
    })()
  }
  await invoke(`${COMMAND}register_confirm_ui`, { onRequest: channel })
  return async () => {
    await invoke(`${COMMAND}unregister_confirm_ui`)
  }
}

/** Answer a {@link ConfirmRequest} received through {@link onConfirmRequest}. */
export function respondToConfirm(id: string, approved: boolean): Promise<void> {
  return invoke<void>(`${COMMAND}respond_confirm`, { id, approved })
}

/** One page of a longer list. `next_cursor` is `null` on the last page. */
export interface Page<T> {
  items: T[]
  total: number
  next_cursor: string | null
}

export interface PageArgs {
  cursor?: string
  limit?: number
}

/** Schema properties for {@link PageArgs}. Spread them into a tool's `inputSchema.properties`. */
export const pageArgsProperties: JsonSchema = {
  cursor: {
    type: 'string',
    description: "Cursor from the previous response's next_cursor. Omit it for the first page.",
  },
  limit: {
    type: 'integer',
    minimum: 1,
    description: 'Maximum number of items to return.',
  },
}

/**
 * Cut one page out of a full list. Throws an `Error` with a message for the
 * model when the cursor is invalid.
 */
export function paginate<T>(
  all: readonly T[],
  args: PageArgs = {},
  options: { defaultLimit?: number; maxLimit?: number } = {},
): Page<T> {
  const defaultLimit = options.defaultLimit ?? 50
  const maxLimit = Math.max(1, options.maxLimit ?? 500)
  const limit = Math.min(Math.max(1, Math.floor(args.limit ?? defaultLimit)), maxLimit)
  let offset = 0
  if (args.cursor !== undefined && args.cursor !== '') {
    offset = Number(args.cursor)
    if (!Number.isInteger(offset) || offset < 0) {
      throw new Error(
        `Invalid cursor ${JSON.stringify(args.cursor)}. Pass next_cursor from the previous response unchanged, or omit it to start over.`,
      )
    }
  }
  const items = all.slice(offset, offset + limit)
  const end = offset + items.length
  return {
    items,
    total: all.length,
    next_cursor: items.length > 0 && end < all.length ? String(end) : null,
  }
}

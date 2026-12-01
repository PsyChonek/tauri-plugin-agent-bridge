/**
 * Guest bindings for tauri-plugin-agent-bridge.
 *
 * - `registerTool` exposes a TypeScript function to AI agents as an MCP tool.
 * - `getStatus`, `setEnabled`, `setPort`, `regenerateToken`, `setAutoApprove`,
 *   `getActivity` and `onActivity` back a settings screen.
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

export type Access = 'read' | 'write'
export type ToolSource = 'rust' | 'webview'
export type Outcome = 'ok' | 'error' | 'denied'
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
   */
  handler: (args: Args) => unknown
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
  const run = message.kind === 'summary' ? tool.confirmSummary : tool.handler
  let completion: Completion
  try {
    if (run === undefined) {
      throw new Error(`The tool '${tool.name}' cannot handle '${message.kind}' requests.`)
    }
    const result = await run(message.args as Args)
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

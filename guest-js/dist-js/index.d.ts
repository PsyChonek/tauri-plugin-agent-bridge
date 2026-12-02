/** Event emitted with an {@link ActivityEntry} after every tool call. */
export declare const ACTIVITY_EVENT = "agent-bridge://activity";
/**
 * Event emitted with the full list of {@link RunningCall}s whenever a call
 * starts, reports progress, changes phase or ends.
 */
export declare const RUNNING_EVENT = "agent-bridge://running";
export type Access = 'read' | 'write';
export type ToolSource = 'rust' | 'webview';
export type Outcome = 'ok' | 'error' | 'denied';
/** `confirming`: a write tool waits for the user to allow it. */
export type Phase = 'confirming' | 'running';
export type JsonSchema = Record<string, unknown>;
export type Unregister = () => Promise<void>;
export type Unlisten = () => void;
export interface ToolInfo {
    name: string;
    description: string;
    access: Access;
    /** The user allowed this write tool to run without confirmation. */
    autoApprove: boolean;
    source: ToolSource;
}
export interface Status {
    enabled: boolean;
    running: boolean;
    port: number;
    /** Why the server is not running although it is enabled, for example a busy port. */
    error: string | null;
    /** Bearer token for MCP clients. Show it only on request. */
    token: string | null;
    mcpUrl: string;
    /** Ready-to-paste `claude mcp add` command. `null` until the bridge was enabled once. */
    claudeCommand: string | null;
    tools: ToolInfo[];
}
/** Progress a tool reported, the same shape as an MCP progress notification. */
export interface Progress {
    /** Work done so far. */
    progress: number;
    /** Total amount of work, when it is known. */
    total: number | null;
    message: string | null;
}
/** A tool call that has not finished yet. */
export interface RunningCall {
    /** The same id as the {@link ActivityEntry} written when the call ends. */
    id: number;
    tool: string;
    access: Access;
    /** Compact JSON of the arguments, cut to 200 characters. */
    args: string;
    /** Name of the MCP client that made the call, for example "claude-code". */
    client: string | null;
    phase: Phase;
    /** Unix time in milliseconds when the call arrived. */
    startedMs: number;
    progress: Progress | null;
}
/** Passed to a TypeScript tool handler next to its arguments. */
export interface ToolCallContext {
    /**
     * Show how far a long call got, in the app's activity indicator and to the
     * agent if its client asked for progress. `progress` should grow with every
     * report; pass `total` when it is known.
     */
    progress(progress: number, total?: number, message?: string): void;
}
export interface ActivityEntry {
    id: number;
    tool: string;
    /** `null` when the agent called a tool that does not exist. */
    access: Access | null;
    /** Compact JSON of the arguments, cut to 200 characters. */
    args: string;
    durationMs: number;
    outcome: Outcome;
    error: string | null;
    /** Unix time in milliseconds when the call finished. */
    timestampMs: number;
}
export interface ConfirmRequest {
    id: string;
    appName: string;
    tool: string;
    summary: string;
    arguments: unknown;
}
export interface ToolDefinition<Args = any> {
    /** 1 to 64 characters of A-Z, a-z, 0-9, `_`, `-` or `.`. */
    name: string;
    /** Tell the model what the tool does, when to use it and what it returns. */
    description: string;
    /** JSON Schema of the arguments object. Defaults to `{ "type": "object" }`. */
    inputSchema?: JsonSchema;
    /** Defaults to `'read'`. Write tools ask the user before they run. */
    access?: Access;
    /**
     * Runs the tool. Return a string to send it as is, anything else is sent as
     * compact JSON. Throw an `Error` to send its message back as a tool error.
     * Use `context.progress` to report progress of long calls.
     */
    handler: (args: Args, context: ToolCallContext) => unknown;
    /** Text for the confirmation dialog of a write tool, built from the arguments. */
    confirmSummary?: (args: Args) => string | Promise<string>;
    /** How long the call may take. Defaults to the plugin setting (30 seconds). */
    timeoutMs?: number;
}
/**
 * Expose a TypeScript function as a tool. Calls are routed to this webview;
 * the tool disappears when the webview reloads or its window closes.
 *
 * Resolves to a function that removes the tool again.
 */
export declare function registerTool<Args = any>(tool: ToolDefinition<Args>): Promise<Unregister>;
/** Current state, including the token and the ready-made `claude mcp add` command. */
export declare function getStatus(): Promise<Status>;
/** Start or stop the MCP server. The first enable generates the token. */
export declare function setEnabled(enabled: boolean): Promise<Status>;
/** Change the port. A running server restarts on it. */
export declare function setPort(port: number): Promise<Status>;
/** Replace the token. Clients using the old one are rejected from the next request. */
export declare function regenerateToken(): Promise<Status>;
/** Let a write tool run without confirmation, or ask again. */
export declare function setAutoApprove(tool: string, allowed: boolean): Promise<Status>;
/** Recent tool calls, oldest first (up to 200). */
export declare function getActivity(): Promise<ActivityEntry[]>;
/** Called after every tool call. */
export declare function onActivity(callback: (entry: ActivityEntry) => void): Promise<Unlisten>;
/** Calls that have not finished yet, oldest first. */
export declare function getRunningCalls(): Promise<RunningCall[]>;
/** Called with the full list of running calls whenever it changes. */
export declare function onRunningCalls(callback: (calls: RunningCall[]) => void): Promise<Unlisten>;
/** What an activity indicator needs: the calls in flight and the latest finished ones. */
export interface AgentActivity {
    running: RunningCall[];
    /** Finished calls, newest first. */
    recent: ActivityEntry[];
}
/**
 * Keep an activity indicator up to date. Calls `callback` with the current
 * state right away and after every change. Resolves to a function that stops
 * watching.
 */
export declare function watchActivity(callback: (activity: AgentActivity) => void, options?: {
    recentLimit?: number;
}): Promise<Unlisten>;
/**
 * Show write tool confirmations in this webview instead of the native dialog.
 *
 * Return `true` to allow the call and `false` to decline it. Return
 * `undefined` to answer later with {@link respondToConfirm}. If this webview
 * reloads or closes, the native dialog is used again. Unanswered requests are
 * declined after the plugin's confirm timeout (120 seconds by default).
 */
export declare function onConfirmRequest(handler: (request: ConfirmRequest) => boolean | undefined | Promise<boolean | undefined>): Promise<Unregister>;
/** Answer a {@link ConfirmRequest} received through {@link onConfirmRequest}. */
export declare function respondToConfirm(id: string, approved: boolean): Promise<void>;
/** One page of a longer list. `next_cursor` is `null` on the last page. */
export interface Page<T> {
    items: T[];
    total: number;
    next_cursor: string | null;
}
export interface PageArgs {
    cursor?: string;
    limit?: number;
}
/** Schema properties for {@link PageArgs}. Spread them into a tool's `inputSchema.properties`. */
export declare const pageArgsProperties: JsonSchema;
/**
 * Cut one page out of a full list. Throws an `Error` with a message for the
 * model when the cursor is invalid.
 */
export declare function paginate<T>(all: readonly T[], args?: PageArgs, options?: {
    defaultLimit?: number;
    maxLimit?: number;
}): Page<T>;

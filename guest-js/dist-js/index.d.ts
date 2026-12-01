/** Event emitted with an {@link ActivityEntry} after every tool call. */
export declare const ACTIVITY_EVENT = "agent-bridge://activity";
export type Access = 'read' | 'write';
export type ToolSource = 'rust' | 'webview';
export type Outcome = 'ok' | 'error' | 'denied';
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
     */
    handler: (args: Args) => unknown;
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

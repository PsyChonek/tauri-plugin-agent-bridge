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
import { Channel, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
const COMMAND = 'plugin:agent-bridge|';
/** Event emitted with an {@link ActivityEntry} after every tool call. */
export const ACTIVITY_EVENT = 'agent-bridge://activity';
/**
 * Event emitted with the full list of {@link RunningCall}s whenever a call
 * starts, reports progress, changes phase or ends.
 */
export const RUNNING_EVENT = 'agent-bridge://running';
/**
 * Expose a TypeScript function as a tool. Calls are routed to this webview;
 * the tool disappears when the webview reloads or its window closes.
 *
 * Resolves to a function that removes the tool again.
 */
export async function registerTool(tool) {
    const channel = new Channel();
    channel.onmessage = (message) => {
        void answerCall(tool, message);
    };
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
    });
    return async () => {
        await invoke(`${COMMAND}unregister_tool`, { name: tool.name });
    };
}
async function answerCall(tool, message) {
    let completion;
    try {
        const args = message.args;
        let result;
        if (message.kind === 'summary') {
            if (tool.confirmSummary === undefined) {
                throw new Error(`The tool '${tool.name}' cannot build a confirmation summary.`);
            }
            result = await tool.confirmSummary(args);
        }
        else {
            result = await tool.handler(args, callContext(message.callId));
        }
        completion = { callId: message.callId, ok: true, result: result === undefined ? 'OK' : result };
    }
    catch (error) {
        completion = { callId: message.callId, ok: false, error: errorMessage(error) };
    }
    try {
        await invoke(`${COMMAND}complete_call`, completion);
    }
    catch (error) {
        // Usually the call already timed out. If the result could not be sent
        // (for example it is not serializable), tell the agent why.
        if (completion.ok) {
            await invoke(`${COMMAND}complete_call`, {
                callId: message.callId,
                ok: false,
                error: `The tool result could not be sent: ${errorMessage(error)}`,
            }).catch(() => undefined);
        }
    }
}
function callContext(callId) {
    return {
        progress(progress, total, message) {
            // Reports after the call ended are rejected; they have nothing to update.
            invoke(`${COMMAND}report_progress`, {
                callId,
                progress: { progress, total: total ?? null, message: message ?? null },
            }).catch(() => undefined);
        },
    };
}
function errorMessage(error) {
    if (error instanceof Error)
        return error.message;
    if (typeof error === 'string')
        return error;
    try {
        return JSON.stringify(error);
    }
    catch {
        return String(error);
    }
}
/** Current state, including the token and the ready-made `claude mcp add` command. */
export function getStatus() {
    return invoke(`${COMMAND}get_status`);
}
/** Start or stop the MCP server. The first enable generates the token. */
export function setEnabled(enabled) {
    return invoke(`${COMMAND}set_enabled`, { enabled });
}
/** Change the port. A running server restarts on it. */
export function setPort(port) {
    return invoke(`${COMMAND}set_port`, { port });
}
/** Replace the token. Clients using the old one are rejected from the next request. */
export function regenerateToken() {
    return invoke(`${COMMAND}regenerate_token`);
}
/** Let a write tool run without confirmation, or ask again. */
export function setAutoApprove(tool, allowed) {
    return invoke(`${COMMAND}set_auto_approve`, { tool, allowed });
}
/** Recent tool calls, oldest first (up to 200). */
export function getActivity() {
    return invoke(`${COMMAND}get_activity`);
}
/** Called after every tool call. */
export async function onActivity(callback) {
    return listen(ACTIVITY_EVENT, (event) => callback(event.payload));
}
/** Calls that have not finished yet, oldest first. */
export function getRunningCalls() {
    return invoke(`${COMMAND}get_running`);
}
/** Called with the full list of running calls whenever it changes. */
export async function onRunningCalls(callback) {
    return listen(RUNNING_EVENT, (event) => callback(event.payload));
}
/**
 * Keep an activity indicator up to date. Calls `callback` with the current
 * state right away and after every change. Resolves to a function that stops
 * watching.
 */
export async function watchActivity(callback, options = {}) {
    const limit = Math.max(1, options.recentLimit ?? 20);
    let running = [];
    let recent = [];
    let runningEventSeen = false;
    const publish = () => callback({ running, recent });
    const addRecent = (entries) => {
        const byId = new Map(recent.map((entry) => [entry.id, entry]));
        for (const entry of entries)
            byId.set(entry.id, entry);
        recent = [...byId.values()].sort((a, b) => b.id - a.id).slice(0, limit);
    };
    // Listen first, then load the current state, so nothing falls in between.
    const stopRunning = await onRunningCalls((calls) => {
        runningEventSeen = true;
        running = calls;
        publish();
    });
    const stopActivity = await onActivity((entry) => {
        addRecent([entry]);
        publish();
    });
    const [current, history] = await Promise.all([getRunningCalls(), getActivity()]);
    if (!runningEventSeen)
        running = current;
    addRecent(history);
    publish();
    return () => {
        stopRunning();
        stopActivity();
    };
}
/**
 * Show write tool confirmations in this webview instead of the native dialog.
 *
 * Return `true` to allow the call and `false` to decline it. Return
 * `undefined` to answer later with {@link respondToConfirm}. If this webview
 * reloads or closes, the native dialog is used again. Unanswered requests are
 * declined after the plugin's confirm timeout (120 seconds by default).
 */
export async function onConfirmRequest(handler) {
    const channel = new Channel();
    channel.onmessage = (request) => {
        void (async () => {
            let approved;
            try {
                approved = await handler(request);
            }
            catch {
                approved = false;
            }
            if (approved !== undefined) {
                await respondToConfirm(request.id, approved).catch(() => undefined);
            }
        })();
    };
    await invoke(`${COMMAND}register_confirm_ui`, { onRequest: channel });
    return async () => {
        await invoke(`${COMMAND}unregister_confirm_ui`);
    };
}
/** Answer a {@link ConfirmRequest} received through {@link onConfirmRequest}. */
export function respondToConfirm(id, approved) {
    return invoke(`${COMMAND}respond_confirm`, { id, approved });
}
/** Schema properties for {@link PageArgs}. Spread them into a tool's `inputSchema.properties`. */
export const pageArgsProperties = {
    cursor: {
        type: 'string',
        description: "Cursor from the previous response's next_cursor. Omit it for the first page.",
    },
    limit: {
        type: 'integer',
        minimum: 1,
        description: 'Maximum number of items to return.',
    },
};
/**
 * Cut one page out of a full list. Throws an `Error` with a message for the
 * model when the cursor is invalid.
 */
export function paginate(all, args = {}, options = {}) {
    const defaultLimit = options.defaultLimit ?? 50;
    const maxLimit = Math.max(1, options.maxLimit ?? 500);
    const limit = Math.min(Math.max(1, Math.floor(args.limit ?? defaultLimit)), maxLimit);
    let offset = 0;
    if (args.cursor !== undefined && args.cursor !== '') {
        offset = Number(args.cursor);
        if (!Number.isInteger(offset) || offset < 0) {
            throw new Error(`Invalid cursor ${JSON.stringify(args.cursor)}. Pass next_cursor from the previous response unchanged, or omit it to start over.`);
        }
    }
    const items = all.slice(offset, offset + limit);
    const end = offset + items.length;
    return {
        items,
        total: all.length,
        next_cursor: items.length > 0 && end < all.length ? String(end) : null,
    };
}

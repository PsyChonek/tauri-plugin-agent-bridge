use serde_json::Value;
use tauri::{ipc::Channel, AppHandle, Runtime, Webview};

use crate::{
    activity::ActivityEntry,
    bridge::{Owner, Status, WebviewMessage, WebviewToolDef},
    confirm::ConfirmRequest,
    running::{Progress, RunningCall},
    AgentBridgeExt, Result,
};

fn owner<R: Runtime>(webview: &Webview<R>) -> Owner {
    Owner {
        webview: webview.label().to_string(),
        window: webview.window().label().to_string(),
    }
}

#[tauri::command]
pub(crate) fn get_status<R: Runtime>(app: AppHandle<R>) -> Status {
    app.agent_bridge().status()
}

#[tauri::command]
pub(crate) async fn set_enabled<R: Runtime>(app: AppHandle<R>, enabled: bool) -> Result<Status> {
    app.agent_bridge().set_enabled(enabled).await
}

#[tauri::command]
pub(crate) async fn set_port<R: Runtime>(app: AppHandle<R>, port: u16) -> Result<Status> {
    app.agent_bridge().set_port(port).await
}

#[tauri::command]
pub(crate) fn regenerate_token<R: Runtime>(app: AppHandle<R>) -> Result<Status> {
    app.agent_bridge().regenerate_token()
}

#[tauri::command]
pub(crate) fn set_auto_approve<R: Runtime>(
    app: AppHandle<R>,
    tool: String,
    allowed: bool,
) -> Result<Status> {
    app.agent_bridge().set_auto_approve(&tool, allowed)
}

#[tauri::command]
pub(crate) fn get_activity<R: Runtime>(app: AppHandle<R>) -> Vec<ActivityEntry> {
    app.agent_bridge().activity()
}

#[tauri::command]
pub(crate) fn get_running<R: Runtime>(app: AppHandle<R>) -> Vec<RunningCall> {
    app.agent_bridge().running_calls()
}

#[tauri::command]
pub(crate) fn report_progress<R: Runtime>(
    webview: Webview<R>,
    call_id: String,
    progress: Progress,
) -> Result<()> {
    webview
        .agent_bridge()
        .report_progress(webview.label(), &call_id, progress)
}

#[tauri::command]
pub(crate) fn register_tool<R: Runtime>(
    webview: Webview<R>,
    tool: WebviewToolDef,
    on_call: Channel<WebviewMessage>,
) -> Result<()> {
    webview
        .agent_bridge()
        .register_webview_tool(owner(&webview), tool, on_call)
}

#[tauri::command]
pub(crate) fn unregister_tool<R: Runtime>(webview: Webview<R>, name: String) -> bool {
    webview
        .agent_bridge()
        .unregister_webview_tool(webview.label(), &name)
}

#[tauri::command]
pub(crate) fn complete_call<R: Runtime>(
    webview: Webview<R>,
    call_id: String,
    ok: bool,
    result: Option<Value>,
    error: Option<String>,
) -> Result<()> {
    let result = if ok {
        Ok(result.unwrap_or(Value::Null))
    } else {
        Err(error.unwrap_or_else(|| "The tool failed without a message.".into()))
    };
    webview
        .agent_bridge()
        .complete_call(webview.label(), &call_id, result)
}

#[tauri::command]
pub(crate) fn register_confirm_ui<R: Runtime>(
    webview: Webview<R>,
    on_request: Channel<ConfirmRequest>,
) {
    webview
        .agent_bridge()
        .set_confirm_ui(owner(&webview), on_request);
}

#[tauri::command]
pub(crate) fn unregister_confirm_ui<R: Runtime>(webview: Webview<R>) {
    webview.agent_bridge().clear_confirm_ui(webview.label());
}

#[tauri::command]
pub(crate) fn respond_confirm<R: Runtime>(
    webview: Webview<R>,
    id: String,
    approved: bool,
) -> Result<()> {
    webview
        .agent_bridge()
        .respond_confirm(webview.label(), &id, approved)
}

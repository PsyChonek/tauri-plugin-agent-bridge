use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};

use futures::FutureExt;
use rmcp::{service::Peer, RoleServer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{ipc::Channel, AppHandle, Emitter, Runtime};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::{
    activity::{args_preview, now_ms, ActivityEntry, ActivityLog, NewEntry, Outcome},
    confirm::{self, ConfirmRequest, Confirmer},
    output::apply_byte_cap,
    running::{Phase, Progress, RunningCall, RunningCalls},
    server,
    settings::{generate_token, Settings},
    tool::{
        normalize_schema, validate_name, Access, Handler, ProgressFn, SummaryFn, Tool, ToolContext,
    },
    Error, Result,
};

/// Event emitted with an [`ActivityEntry`] after every tool call.
pub const ACTIVITY_EVENT: &str = "agent-bridge://activity";

/// Event emitted with the full list of [`RunningCall`]s whenever a call starts,
/// reports progress, changes phase or ends.
pub const RUNNING_EVENT: &str = "agent-bridge://running";

const PROGRESS_MESSAGE_CHARS: usize = 200;
/// Reports closer together than this are dropped, except the one that completes.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

const ACTIVITY_CAPACITY: usize = 200;
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const SUMMARY_PREVIEW_CHARS: usize = 500;

pub(crate) struct Config {
    pub name: String,
    pub display_name: String,
    pub version: String,
    pub default_port: u16,
    pub max_response_bytes: usize,
    pub webview_timeout: Duration,
    pub confirm_timeout: Duration,
    pub instructions: Option<String>,
}

/// Snapshot of the bridge for a settings screen.
///
/// Contains the token. Its `Debug` output redacts it; do not log it otherwise.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub enabled: bool,
    pub running: bool,
    pub port: u16,
    /// Why the server is not running although it is enabled, for example a busy port.
    pub error: Option<String>,
    pub token: Option<String>,
    pub mcp_url: String,
    /// Ready-to-paste `claude mcp add` command. `None` until the bridge was enabled once.
    pub claude_command: Option<String>,
    pub tools: Vec<ToolInfo>,
}

impl fmt::Debug for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Status")
            .field("enabled", &self.enabled)
            .field("running", &self.running)
            .field("port", &self.port)
            .field("error", &self.error)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("mcp_url", &self.mcp_url)
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolSource {
    Rust,
    Webview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub access: Access,
    /// The user allowed this write tool to run without confirmation.
    pub auto_approve: bool,
    pub source: ToolSource,
}

/// Result of [`AgentBridge::call_tool`]: the text the agent receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallResult {
    pub text: String,
    pub is_error: bool,
}

/// Which webview a tool, call or confirm UI belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Owner {
    pub webview: String,
    pub window: String,
}

/// Message sent to the webview that registered a TypeScript tool.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebviewMessage {
    pub kind: MessageKind,
    pub call_id: String,
    pub tool: String,
    pub args: Value,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MessageKind {
    Call,
    Summary,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebviewToolDef {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub input_schema: Option<Value>,
    pub access: Access,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub has_confirm_summary: bool,
}

pub(crate) struct WebviewTool {
    owner: Owner,
    channel: Channel<WebviewMessage>,
    timeout: Duration,
    has_summary: bool,
}

pub(crate) enum Source<R: Runtime> {
    Rust {
        handler: Handler<R>,
        summary: Option<SummaryFn<R>>,
    },
    Webview(WebviewTool),
}

pub(crate) struct RegisteredTool<R: Runtime> {
    pub name: String,
    pub description: String,
    pub access: Access,
    pub input_schema: Arc<Map<String, Value>>,
    pub source: Source<R>,
}

struct PendingCall {
    owner: Owner,
    sender: oneshot::Sender<std::result::Result<Value, String>>,
    /// Set for tool calls, `None` for confirmation summaries.
    progress: Option<ProgressFn>,
}

/// Where a call came from: the MCP client's name and, when the client asked
/// for progress notifications, where to send them.
#[derive(Default)]
pub(crate) struct CallOrigin {
    pub client: Option<String>,
    pub forward_progress: Option<ProgressFn>,
}

/// Removes a call from the running list when it ends, also when the request
/// future is dropped early.
struct RunningGuard<R: Runtime> {
    bridge: AgentBridge<R>,
    id: u64,
}

impl<R: Runtime> Drop for RunningGuard<R> {
    fn drop(&mut self) {
        let calls = self.bridge.inner.running.finish(self.id);
        self.bridge.emit_running(&calls);
    }
}

#[derive(Clone)]
struct ConfirmUi {
    owner: Owner,
    channel: Channel<ConfirmRequest>,
}

struct PendingConfirm {
    owner: Owner,
    sender: oneshot::Sender<bool>,
}

struct RunningServer {
    port: u16,
    cancel: CancellationToken,
    task: tauri::async_runtime::JoinHandle<()>,
}

impl RunningServer {
    async fn shutdown(self) {
        self.cancel.cancel();
        let mut task = self.task;
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    }
}

#[derive(Default)]
struct ServerState {
    running: Option<RunningServer>,
    error: Option<String>,
}

struct Inner<R: Runtime> {
    app: AppHandle<R>,
    config: Config,
    settings_path: PathBuf,
    settings: Mutex<Settings>,
    tools: RwLock<BTreeMap<String, Arc<RegisteredTool<R>>>>,
    server: Mutex<ServerState>,
    lifecycle: tokio::sync::Mutex<()>,
    activity: ActivityLog,
    running: RunningCalls,
    call_ids: AtomicU64,
    calls: Mutex<HashMap<String, PendingCall>>,
    confirm_ui: Mutex<Option<ConfirmUi>>,
    confirms: Mutex<HashMap<String, PendingConfirm>>,
    confirmer: Option<Confirmer>,
    peers: Mutex<Vec<Peer<RoleServer>>>,
    next_id: AtomicU64,
}

/// Runtime handle to the plugin. Get it with
/// [`AgentBridgeExt::agent_bridge`](crate::AgentBridgeExt::agent_bridge).
pub struct AgentBridge<R: Runtime> {
    inner: Arc<Inner<R>>,
}

impl<R: Runtime> Clone for AgentBridge<R> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<R: Runtime> AgentBridge<R> {
    pub(crate) fn new(
        app: AppHandle<R>,
        config: Config,
        settings_path: PathBuf,
        confirmer: Option<Confirmer>,
    ) -> Self {
        let mut settings = Settings::load(&settings_path).unwrap_or_else(|error| {
            log::warn!(
                "agent bridge ignores unreadable settings at {}: {error}",
                settings_path.display()
            );
            Settings::default()
        });
        if settings.enabled && settings.token.is_none() {
            settings.token = Some(generate_token());
            if let Err(error) = settings.save(&settings_path) {
                log::warn!("agent bridge could not save settings: {error}");
            }
        }
        Self {
            inner: Arc::new(Inner {
                app,
                config,
                settings_path,
                settings: Mutex::new(settings),
                tools: RwLock::new(BTreeMap::new()),
                server: Mutex::new(ServerState::default()),
                lifecycle: tokio::sync::Mutex::new(()),
                activity: ActivityLog::new(ACTIVITY_CAPACITY),
                running: RunningCalls::default(),
                call_ids: AtomicU64::new(1),
                calls: Mutex::new(HashMap::new()),
                confirm_ui: Mutex::new(None),
                confirms: Mutex::new(HashMap::new()),
                confirmer,
                peers: Mutex::new(Vec::new()),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    // ---- Tools ----------------------------------------------------------

    /// Add a Rust tool at runtime. Connected agents are told that the tool list changed.
    pub fn register_tool(&self, tool: Tool<R>) -> Result<()> {
        validate_name(&tool.name)?;
        {
            let mut tools = self.inner.tools.write().unwrap();
            if tools.contains_key(&tool.name) {
                return Err(Error::invalid(format!(
                    "a tool named {:?} is already registered",
                    tool.name
                )));
            }
            tools.insert(
                tool.name.clone(),
                Arc::new(RegisteredTool {
                    name: tool.name,
                    description: tool.description,
                    access: tool.access,
                    input_schema: Arc::new(tool.input_schema),
                    source: Source::Rust {
                        handler: tool.handler,
                        summary: tool.summary,
                    },
                }),
            );
        }
        self.notify_tools_changed();
        Ok(())
    }

    /// Remove a tool by name. Returns `false` if no such tool was registered.
    pub fn unregister_tool(&self, name: &str) -> bool {
        let removed = self.inner.tools.write().unwrap().remove(name).is_some();
        if removed {
            self.notify_tools_changed();
        }
        removed
    }

    pub(crate) fn register_webview_tool(
        &self,
        owner: Owner,
        definition: WebviewToolDef,
        channel: Channel<WebviewMessage>,
    ) -> Result<()> {
        validate_name(&definition.name)?;
        {
            let mut tools = self.inner.tools.write().unwrap();
            if let Some(existing) = tools.get(&definition.name) {
                // The same webview may register again, for example after hot reload.
                let same_owner =
                    matches!(&existing.source, Source::Webview(tool) if tool.owner == owner);
                if !same_owner {
                    return Err(Error::invalid(format!(
                        "a tool named {:?} is already registered",
                        definition.name
                    )));
                }
            }
            let timeout = definition
                .timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(self.inner.config.webview_timeout);
            tools.insert(
                definition.name.clone(),
                Arc::new(RegisteredTool {
                    name: definition.name,
                    description: definition.description,
                    access: definition.access,
                    input_schema: Arc::new(normalize_schema(
                        definition.input_schema.unwrap_or(Value::Null),
                    )),
                    source: Source::Webview(WebviewTool {
                        owner,
                        channel,
                        timeout,
                        has_summary: definition.has_confirm_summary,
                    }),
                }),
            );
        }
        self.notify_tools_changed();
        Ok(())
    }

    pub(crate) fn unregister_webview_tool(&self, webview: &str, name: &str) -> bool {
        let removed = {
            let mut tools = self.inner.tools.write().unwrap();
            let owned = matches!(
                tools.get(name).map(|tool| &tool.source),
                Some(Source::Webview(tool)) if tool.owner.webview == webview
            );
            owned && tools.remove(name).is_some()
        };
        if removed {
            self.notify_tools_changed();
        }
        removed
    }

    pub(crate) fn tools(&self) -> Vec<Arc<RegisteredTool<R>>> {
        self.inner.tools.read().unwrap().values().cloned().collect()
    }

    /// Drop everything a webview registered. Called when it navigates or its window closes.
    pub(crate) fn forget(&self, matches: impl Fn(&Owner) -> bool) {
        let removed = {
            let mut tools = self.inner.tools.write().unwrap();
            let before = tools.len();
            tools.retain(|_, tool| match &tool.source {
                Source::Webview(webview) => !matches(&webview.owner),
                Source::Rust { .. } => true,
            });
            before != tools.len()
        };
        // Dropping the senders wakes the waiting calls with a "window closed" error.
        self.inner
            .calls
            .lock()
            .unwrap()
            .retain(|_, call| !matches(&call.owner));
        self.inner
            .confirms
            .lock()
            .unwrap()
            .retain(|_, confirm| !matches(&confirm.owner));
        let mut ui = self.inner.confirm_ui.lock().unwrap();
        if ui.as_ref().is_some_and(|ui| matches(&ui.owner)) {
            *ui = None;
        }
        drop(ui);
        if removed {
            self.notify_tools_changed();
        }
    }

    // ---- Settings and status --------------------------------------------

    pub fn status(&self) -> Status {
        let settings = self.settings();
        let port = settings.port.unwrap_or(self.inner.config.default_port);
        let (running, error) = {
            let state = self.inner.server.lock().unwrap();
            (
                state.running.is_some() && state.error.is_none(),
                state.error.clone(),
            )
        };
        let mcp_url = format!("http://127.0.0.1:{port}/mcp");
        let claude_command = settings.token.as_ref().map(|token| {
            format!(
                "claude mcp add --transport http {} {mcp_url} --header \"Authorization: Bearer {token}\"",
                self.inner.config.name
            )
        });
        let tools = self
            .tools()
            .iter()
            .map(|tool| ToolInfo {
                name: tool.name.clone(),
                description: tool.description.clone(),
                access: tool.access,
                auto_approve: settings.auto_approve.contains(&tool.name),
                source: match tool.source {
                    Source::Rust { .. } => ToolSource::Rust,
                    Source::Webview(_) => ToolSource::Webview,
                },
            })
            .collect();
        Status {
            enabled: settings.enabled,
            running,
            port,
            error,
            token: settings.token,
            mcp_url,
            claude_command,
            tools,
        }
    }

    /// Turn the MCP server on or off and remember the choice. Generates the token
    /// the first time it is enabled.
    pub async fn set_enabled(&self, enabled: bool) -> Result<Status> {
        self.update_settings(|settings| {
            settings.enabled = enabled;
            if enabled && settings.token.is_none() {
                settings.token = Some(generate_token());
            }
        })?;
        self.reconcile().await;
        Ok(self.status())
    }

    /// Change the port. A running server restarts on the new port.
    pub async fn set_port(&self, port: u16) -> Result<Status> {
        if port == 0 {
            return Err(Error::invalid("port must be between 1 and 65535"));
        }
        self.update_settings(|settings| settings.port = Some(port))?;
        self.reconcile().await;
        Ok(self.status())
    }

    /// Replace the token. Clients using the old token are rejected from the next request.
    pub fn regenerate_token(&self) -> Result<Status> {
        self.update_settings(|settings| settings.token = Some(generate_token()))?;
        Ok(self.status())
    }

    /// Let a write tool run without asking, or ask again.
    pub fn set_auto_approve(&self, tool: &str, allowed: bool) -> Result<Status> {
        validate_name(tool)?;
        self.update_settings(|settings| {
            if allowed {
                settings.auto_approve.insert(tool.to_string());
            } else {
                settings.auto_approve.remove(tool);
            }
        })?;
        Ok(self.status())
    }

    /// Recent tool calls, oldest first.
    pub fn activity(&self) -> Vec<ActivityEntry> {
        self.inner.activity.entries()
    }

    /// Calls that have not finished yet, oldest first.
    pub fn running_calls(&self) -> Vec<RunningCall> {
        self.inner.running.snapshot()
    }

    pub(crate) fn settings(&self) -> Settings {
        self.inner.settings.lock().unwrap().clone()
    }

    pub(crate) fn token(&self) -> Option<String> {
        self.inner.settings.lock().unwrap().token.clone()
    }

    pub(crate) fn config(&self) -> &Config {
        &self.inner.config
    }

    fn update_settings(&self, change: impl FnOnce(&mut Settings)) -> Result<()> {
        let mut current = self.inner.settings.lock().unwrap();
        let mut next = current.clone();
        change(&mut next);
        next.save(&self.inner.settings_path)?;
        *current = next;
        Ok(())
    }

    // ---- Server lifecycle -----------------------------------------------

    /// Bring the server in line with the settings: stop it, start it, or move it to a new port.
    async fn reconcile(&self) {
        let _guard = self.inner.lifecycle.lock().await;
        let settings = self.settings();
        let port = settings.port.unwrap_or(self.inner.config.default_port);
        let stale = {
            let mut state = self.inner.server.lock().unwrap();
            match &state.running {
                Some(running)
                    if settings.enabled && running.port == port && state.error.is_none() =>
                {
                    return;
                }
                _ => state.running.take(),
            }
        };
        if let Some(running) = stale {
            running.shutdown().await;
        }
        self.start_if_enabled();
    }

    pub(crate) fn start_if_enabled(&self) {
        let settings = self.settings();
        let port = settings.port.unwrap_or(self.inner.config.default_port);
        let mut state = self.inner.server.lock().unwrap();
        state.error = None;
        if !settings.enabled {
            return;
        }
        match server::bind(port) {
            Ok(listener) => {
                let cancel = CancellationToken::new();
                let task = server::spawn(self.clone(), listener, cancel.clone());
                state.running = Some(RunningServer { port, cancel, task });
                log::info!("agent bridge listening on http://127.0.0.1:{port}/mcp");
            }
            Err(error) => {
                let message = describe_bind_error(port, &error);
                log::warn!("agent bridge: {message}");
                state.error = Some(message);
            }
        }
    }

    pub(crate) fn server_failed(&self, message: String) {
        log::error!("agent bridge server stopped: {message}");
        self.inner.server.lock().unwrap().error = Some(message);
    }

    /// Stop accepting connections without waiting. Used when the app exits.
    pub(crate) fn stop_now(&self) {
        if let Some(running) = self.inner.server.lock().unwrap().running.take() {
            running.cancel.cancel();
        }
    }

    pub(crate) fn add_peer(&self, peer: Peer<RoleServer>) {
        let mut peers = self.inner.peers.lock().unwrap();
        peers.retain(|peer| !peer.is_transport_closed());
        peers.push(peer);
    }

    fn notify_tools_changed(&self) {
        let peers = {
            let mut peers = self.inner.peers.lock().unwrap();
            peers.retain(|peer| !peer.is_transport_closed());
            peers.clone()
        };
        if peers.is_empty() {
            return;
        }
        tauri::async_runtime::spawn(async move {
            for peer in peers {
                let _ = peer.notify_tool_list_changed().await;
            }
        });
    }

    // ---- Calling tools --------------------------------------------------

    /// Run a tool the same way an agent would: confirmation for write tools,
    /// byte cap, activity log and running list. Useful to test tools without
    /// an MCP client.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> CallResult {
        self.call_tool_from(name, arguments, CallOrigin::default())
            .await
    }

    pub(crate) async fn call_tool_from(
        &self,
        name: &str,
        arguments: Value,
        origin: CallOrigin,
    ) -> CallResult {
        let started = Instant::now();
        let id = self.inner.call_ids.fetch_add(1, Ordering::Relaxed);
        let tool = self.inner.tools.read().unwrap().get(name).cloned();
        let args = args_preview(&arguments);
        let (outcome, result) = match &tool {
            Some(tool) => {
                let confirm = tool.access == Access::Write
                    && !self.settings().auto_approve.contains(&tool.name);
                let calls = self.inner.running.start(RunningCall {
                    id,
                    tool: tool.name.clone(),
                    access: tool.access,
                    args: args.clone(),
                    client: origin.client,
                    phase: if confirm {
                        Phase::Confirming
                    } else {
                        Phase::Running
                    },
                    started_ms: now_ms(),
                    progress: None,
                });
                self.emit_running(&calls);
                let _running = RunningGuard {
                    bridge: self.clone(),
                    id,
                };
                let progress = self.progress_reporter(id, origin.forward_progress);
                self.run(id, tool, arguments, confirm, progress).await
            }
            None => (
                Outcome::Error,
                Err(format!(
                    "Unknown tool '{name}'. It may have been provided by an app window that was closed or reloaded. List the tools again to see what is available."
                )),
            ),
        };
        let entry = self.inner.activity.push(NewEntry {
            id,
            tool: name.to_string(),
            access: tool.as_ref().map(|tool| tool.access),
            args,
            duration: started.elapsed(),
            outcome,
            error: result.as_ref().err().cloned(),
        });
        let _ = self.inner.app.emit(ACTIVITY_EVENT, &entry);

        let cap = self.inner.config.max_response_bytes;
        match result {
            Ok(text) => CallResult {
                text: apply_byte_cap(text, cap),
                is_error: false,
            },
            Err(text) => CallResult {
                text: apply_byte_cap(text, cap),
                is_error: true,
            },
        }
    }

    async fn run(
        &self,
        id: u64,
        tool: &RegisteredTool<R>,
        arguments: Value,
        confirm: bool,
        progress: ProgressFn,
    ) -> (Outcome, std::result::Result<String, String>) {
        let arguments = match arguments {
            Value::Null => Value::Object(Map::new()),
            other => other,
        };
        if confirm {
            if let Err(message) = self.confirm(tool, &arguments).await {
                return (Outcome::Denied, Err(message));
            }
            if let Some(calls) = self
                .inner
                .running
                .update(id, |call| call.phase = Phase::Running)
            {
                self.emit_running(&calls);
            }
        }
        let result = match &tool.source {
            Source::Rust { handler, .. } => {
                let context = ToolContext::new(
                    self.inner.app.clone(),
                    tool.name.clone(),
                    self.inner.config.max_response_bytes,
                    progress,
                );
                match std::panic::AssertUnwindSafe(handler(context, arguments))
                    .catch_unwind()
                    .await
                {
                    Ok(Ok(output)) => Ok(output.into_string()),
                    Ok(Err(error)) => Err(error.message().to_string()),
                    Err(_) => Err(format!(
                        "The tool '{}' failed with an internal error.",
                        tool.name
                    )),
                }
            }
            Source::Webview(webview) => self
                .webview_request(
                    &tool.name,
                    webview,
                    MessageKind::Call,
                    arguments,
                    webview.timeout,
                    Some(progress),
                )
                .await
                .map(value_to_text),
        };
        let outcome = if result.is_ok() {
            Outcome::Ok
        } else {
            Outcome::Error
        };
        (outcome, result)
    }

    /// Stores each report on the running call, tells the app, and forwards it
    /// to the MCP client when the client asked for progress.
    fn progress_reporter(&self, id: u64, forward: Option<ProgressFn>) -> ProgressFn {
        let bridge = self.clone();
        let last_sent: Mutex<Option<Instant>> = Mutex::new(None);
        Arc::new(move |progress: Progress| {
            let Some(progress) = clean_progress(progress) else {
                return;
            };
            let complete = progress
                .total
                .is_some_and(|total| progress.progress >= total);
            {
                let mut last = last_sent.lock().unwrap();
                if !complete && last.is_some_and(|at| at.elapsed() < PROGRESS_INTERVAL) {
                    return;
                }
                *last = Some(Instant::now());
            }
            if let Some(forward) = &forward {
                forward(progress.clone());
            }
            if let Some(calls) = bridge
                .inner
                .running
                .update(id, |call| call.progress = Some(progress))
            {
                bridge.emit_running(&calls);
            }
        })
    }

    fn emit_running(&self, calls: &[RunningCall]) {
        let _ = self.inner.app.emit(RUNNING_EVENT, calls);
    }

    async fn confirm(
        &self,
        tool: &RegisteredTool<R>,
        arguments: &Value,
    ) -> std::result::Result<(), String> {
        let request = ConfirmRequest {
            id: self.next_id(),
            app_name: self.inner.config.display_name.clone(),
            tool: tool.name.clone(),
            summary: self.summary(tool, arguments).await?,
            arguments: arguments.clone(),
        };
        let id = request.id.clone();
        let wait = self.inner.config.confirm_timeout;
        match tokio::time::timeout(wait, self.ask(request)).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "The user declined to run '{}'. Do not retry unless the user asks you to.",
                tool.name
            )),
            Err(_) => {
                self.inner.confirms.lock().unwrap().remove(&id);
                Err(format!(
                    "The user did not confirm '{}' within {} seconds, so it did not run. Ask the user before trying again.",
                    tool.name,
                    wait.as_secs()
                ))
            }
        }
    }

    async fn ask(&self, request: ConfirmRequest) -> bool {
        if let Some(confirmer) = &self.inner.confirmer {
            return confirmer(request).await;
        }
        if let Some(answer) = self.ask_confirm_ui(&request) {
            return answer.await.unwrap_or(false);
        }
        confirm::native_dialog(&self.inner.app, request).await
    }

    /// The dialog text. A tool that supplies its own summary and fails to build
    /// it is refused: asking with a generic preview would hide what the call does.
    async fn summary(
        &self,
        tool: &RegisteredTool<R>,
        arguments: &Value,
    ) -> std::result::Result<String, String> {
        let refused = |reason: String| {
            format!(
                "'{}' was not run and the user was not asked: {reason}",
                tool.name
            )
        };
        match &tool.source {
            Source::Rust {
                summary: Some(summary),
                ..
            } => summary(&self.inner.app, arguments)
                .map_err(|error| refused(error.message().to_string())),
            Source::Webview(webview) if webview.has_summary => self
                .webview_request(
                    &tool.name,
                    webview,
                    MessageKind::Summary,
                    arguments.clone(),
                    SUMMARY_TIMEOUT,
                    None,
                )
                .await
                .map(value_to_text)
                .map_err(refused),
            _ => Ok(default_summary(arguments)),
        }
    }

    // ---- Webview round trips --------------------------------------------

    async fn webview_request(
        &self,
        name: &str,
        tool: &WebviewTool,
        kind: MessageKind,
        args: Value,
        wait: Duration,
        progress: Option<ProgressFn>,
    ) -> std::result::Result<Value, String> {
        let call_id = self.next_id();
        let (sender, receiver) = oneshot::channel();
        self.inner.calls.lock().unwrap().insert(
            call_id.clone(),
            PendingCall {
                owner: tool.owner.clone(),
                sender,
                progress,
            },
        );
        let message = WebviewMessage {
            kind,
            call_id: call_id.clone(),
            tool: name.to_string(),
            args,
        };
        if let Err(error) = tool.channel.send(message) {
            self.inner.calls.lock().unwrap().remove(&call_id);
            return Err(format!(
                "Could not reach the app window that provides '{name}': {error}"
            ));
        }
        match tokio::time::timeout(wait, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(format!(
                "The app window that provides '{name}' was closed or reloaded before it answered."
            )),
            Err(_) => {
                self.inner.calls.lock().unwrap().remove(&call_id);
                Err(format!(
                    "'{name}' did not answer within {} seconds. The app may be busy; try again or narrow the request.",
                    wait.as_secs()
                ))
            }
        }
    }

    pub(crate) fn complete_call(
        &self,
        webview: &str,
        call_id: &str,
        result: std::result::Result<Value, String>,
    ) -> Result<()> {
        let mut calls = self.inner.calls.lock().unwrap();
        match calls.get(call_id) {
            Some(call) if call.owner.webview == webview => {
                let call = calls.remove(call_id).expect("checked above");
                let _ = call.sender.send(result);
                Ok(())
            }
            _ => Err(Error::invalid(format!(
                "unknown or expired call id {call_id:?}"
            ))),
        }
    }

    pub(crate) fn report_progress(
        &self,
        webview: &str,
        call_id: &str,
        progress: Progress,
    ) -> Result<()> {
        let reporter = {
            let calls = self.inner.calls.lock().unwrap();
            match calls.get(call_id) {
                Some(call) if call.owner.webview == webview => call.progress.clone(),
                _ => {
                    return Err(Error::invalid(format!(
                        "unknown or expired call id {call_id:?}"
                    )))
                }
            }
        };
        if let Some(reporter) = reporter {
            reporter(progress);
        }
        Ok(())
    }

    pub(crate) fn set_confirm_ui(&self, owner: Owner, channel: Channel<ConfirmRequest>) {
        *self.inner.confirm_ui.lock().unwrap() = Some(ConfirmUi { owner, channel });
    }

    pub(crate) fn clear_confirm_ui(&self, webview: &str) {
        let mut ui = self.inner.confirm_ui.lock().unwrap();
        if ui.as_ref().is_some_and(|ui| ui.owner.webview == webview) {
            *ui = None;
        }
    }

    fn ask_confirm_ui(&self, request: &ConfirmRequest) -> Option<oneshot::Receiver<bool>> {
        let ui = self.inner.confirm_ui.lock().unwrap().clone()?;
        let (sender, receiver) = oneshot::channel();
        self.inner.confirms.lock().unwrap().insert(
            request.id.clone(),
            PendingConfirm {
                owner: ui.owner.clone(),
                sender,
            },
        );
        if ui.channel.send(request.clone()).is_err() {
            self.inner.confirms.lock().unwrap().remove(&request.id);
            self.clear_confirm_ui(&ui.owner.webview);
            return None;
        }
        Some(receiver)
    }

    pub(crate) fn respond_confirm(&self, webview: &str, id: &str, approved: bool) -> Result<()> {
        let mut confirms = self.inner.confirms.lock().unwrap();
        match confirms.get(id) {
            Some(confirm) if confirm.owner.webview == webview => {
                let confirm = confirms.remove(id).expect("checked above");
                let _ = confirm.sender.send(approved);
                Ok(())
            }
            _ => Err(Error::invalid(format!(
                "unknown or expired confirmation id {id:?}"
            ))),
        }
    }

    fn next_id(&self) -> String {
        self.inner
            .next_id
            .fetch_add(1, Ordering::Relaxed)
            .to_string()
    }
}

/// Strings go to the agent as they are, anything else as compact JSON.
fn value_to_text(value: Value) -> String {
    match value {
        Value::String(text) => text,
        other => other.to_string(),
    }
}

/// Drops reports that cannot be shown (not finite) and shortens long messages.
fn clean_progress(progress: Progress) -> Option<Progress> {
    if !progress.progress.is_finite() {
        return None;
    }
    let message = progress
        .message
        .map(|message| {
            let mut short: String = message.chars().take(PROGRESS_MESSAGE_CHARS).collect();
            if short.len() < message.len() {
                short.push_str("...");
            }
            short
        })
        .filter(|message| !message.is_empty());
    Some(Progress {
        progress: progress.progress,
        total: progress
            .total
            .filter(|total| total.is_finite() && *total > 0.0),
        message,
    })
}

fn default_summary(arguments: &Value) -> String {
    let empty = arguments.as_object().is_some_and(Map::is_empty);
    if empty {
        return "No arguments.".into();
    }
    let compact = arguments.to_string();
    let mut preview: String = compact.chars().take(SUMMARY_PREVIEW_CHARS).collect();
    if preview.len() < compact.len() {
        preview.push_str("...");
    }
    format!("Arguments: {preview}")
}

fn describe_bind_error(port: u16, error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied => format!(
            "Port {port} is not available ({error}). Another copy of the app or another program may be using it; close it or choose a different port."
        ),
        _ => format!("Could not listen on 127.0.0.1:{port}: {error}"),
    }
}

//! Expose curated tools of a running Tauri 2 app to AI agents over MCP.
//!
//! The plugin hosts an MCP server (Streamable HTTP, tools only) at
//! `http://127.0.0.1:<port>/mcp`. It is off until the user enables it, every
//! request needs a bearer token, and write tools ask the user before they run.
//!
//! ```ignore
//! tauri::Builder::default()
//!     .plugin(
//!         tauri_plugin_agent_bridge::Builder::new("loglooker")
//!             .default_port(47821)
//!             .tool(Tool::read("search_logs", "Search the loaded logs.", |ctx, args: SearchArgs| async move {
//!                 json(&ctx.app().state::<LogIndex>().search(&args))
//!             }))
//!             .build(),
//!     )
//! ```
//!
//! See the README for the full integration guide.

use std::{future::Future, path::PathBuf, time::Duration};

use tauri::{
    plugin::{Builder as PluginBuilder, TauriPlugin},
    Manager, RunEvent, Runtime, WindowEvent,
};

mod activity;
mod bridge;
mod commands;
mod confirm;
mod error;
mod output;
mod running;
mod server;
mod settings;
mod tool;
#[cfg(test)]
mod webview_tests;

pub use activity::{ActivityEntry, Outcome};
pub use bridge::{
    AgentBridge, CallResult, Status, ToolInfo, ToolSource, ACTIVITY_EVENT, RUNNING_EVENT,
};
pub use confirm::ConfirmRequest;
pub use error::{Error, Result};
pub use output::{json, text, Page, PageArgs, ToolOutput};
pub use running::{Phase, Progress, RunningCall};
pub use tool::{Access, NoArgs, ProgressReporter, Tool, ToolContext, ToolError, ToolResult};

/// Port used when the app does not call [`Builder::default_port`]. Every app
/// should pick its own fixed port so client configurations stay valid.
pub const DEFAULT_PORT: u16 = 47800;
/// Default cap on the size of one tool response.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 40 * 1024;

const PLUGIN_NAME: &str = "agent-bridge";
const MIN_RESPONSE_BYTES: usize = 1024;

/// Access to the plugin from anything that implements [`Manager`]
/// (`AppHandle`, `App`, `WebviewWindow`, ...).
pub trait AgentBridgeExt<R: Runtime> {
    /// Panics if the plugin is not registered.
    fn agent_bridge(&self) -> &AgentBridge<R>;
}

impl<R: Runtime, M: Manager<R>> AgentBridgeExt<R> for M {
    fn agent_bridge(&self) -> &AgentBridge<R> {
        self.state::<AgentBridge<R>>().inner()
    }
}

/// Configures the plugin. `name` identifies the MCP server, for example in
/// `claude mcp add <name> ...`; use a short lowercase name such as `loglooker`.
pub struct Builder<R: Runtime> {
    name: String,
    display_name: Option<String>,
    default_port: u16,
    max_response_bytes: usize,
    webview_timeout: Duration,
    confirm_timeout: Duration,
    instructions: Option<String>,
    settings_path: Option<PathBuf>,
    confirmer: Option<confirm::Confirmer>,
    tools: Vec<Tool<R>>,
}

impl<R: Runtime> Builder<R> {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            display_name: None,
            default_port: DEFAULT_PORT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            webview_timeout: Duration::from_secs(30),
            confirm_timeout: Duration::from_secs(120),
            instructions: None,
            settings_path: None,
            confirmer: None,
            tools: Vec::new(),
        }
    }

    /// Fixed port for this app. The user can change it in settings.
    pub fn default_port(mut self, port: u16) -> Self {
        self.default_port = port;
        self
    }

    /// App name shown in confirmation dialogs. Defaults to the app's product name.
    pub fn display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = Some(name.into());
        self
    }

    /// Cap on the bytes of text in one tool response (minimum 1024, default 40 KB).
    pub fn max_response_bytes(mut self, bytes: usize) -> Self {
        self.max_response_bytes = bytes.max(MIN_RESPONSE_BYTES);
        self
    }

    /// How long a TypeScript tool may take before the call fails (default 30 s).
    /// A tool can override it with `timeoutMs`.
    pub fn webview_tool_timeout(mut self, timeout: Duration) -> Self {
        self.webview_timeout = timeout;
        self
    }

    /// How long a write tool waits for the user's decision (default 120 s).
    pub fn confirm_timeout(mut self, timeout: Duration) -> Self {
        self.confirm_timeout = timeout;
        self
    }

    /// Replace the default instructions sent to the agent when it connects.
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Where settings are stored. Defaults to `agent-bridge.json` in the app config dir.
    pub fn settings_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.settings_path = Some(path.into());
        self
    }

    /// Decide write tool confirmations in Rust instead of the native dialog
    /// or a webview confirm UI. Resolve to `true` to allow the call.
    pub fn confirm_with<F, Fut>(mut self, confirm: F) -> Self
    where
        F: Fn(ConfirmRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        self.confirmer = Some(confirm::boxed_confirmer(confirm));
        self
    }

    /// Register a Rust tool. More can be added later with
    /// `app.agent_bridge().register_tool(...)`.
    pub fn tool(mut self, tool: Tool<R>) -> Self {
        self.tools.push(tool);
        self
    }

    pub fn build(self) -> TauriPlugin<R> {
        let Self {
            name,
            display_name,
            default_port,
            max_response_bytes,
            webview_timeout,
            confirm_timeout,
            instructions,
            settings_path,
            confirmer,
            tools,
        } = self;

        PluginBuilder::new(PLUGIN_NAME)
            .invoke_handler(tauri::generate_handler![
                commands::get_status,
                commands::set_enabled,
                commands::set_port,
                commands::regenerate_token,
                commands::set_auto_approve,
                commands::get_activity,
                commands::get_running,
                commands::report_progress,
                commands::register_tool,
                commands::unregister_tool,
                commands::complete_call,
                commands::register_confirm_ui,
                commands::unregister_confirm_ui,
                commands::respond_confirm,
            ])
            .setup(move |app, _api| {
                let settings_path = match settings_path {
                    Some(path) => path,
                    None => app.path().app_config_dir()?.join(settings::SETTINGS_FILE),
                };
                let package = app.package_info();
                let config = bridge::Config {
                    display_name: display_name.unwrap_or_else(|| package.name.clone()),
                    version: package.version.to_string(),
                    name,
                    default_port,
                    max_response_bytes,
                    webview_timeout,
                    confirm_timeout,
                    instructions,
                };
                let bridge = AgentBridge::new(app.clone(), config, settings_path, confirmer);
                for tool in tools {
                    bridge.register_tool(tool)?;
                }
                app.manage(bridge.clone());
                bridge.start_if_enabled();
                Ok(())
            })
            .on_page_load(|webview, payload| {
                if payload.event() == tauri::webview::PageLoadEvent::Started {
                    if let Some(bridge) = webview.try_state::<AgentBridge<R>>() {
                        let label = webview.label();
                        bridge.forget(|owner| owner.webview == label);
                    }
                }
            })
            .on_event(|app, event| match event {
                RunEvent::WindowEvent {
                    label,
                    event: WindowEvent::Destroyed,
                    ..
                } => {
                    if let Some(bridge) = app.try_state::<AgentBridge<R>>() {
                        bridge.forget(|owner| &owner.window == label);
                    }
                }
                RunEvent::Exit => {
                    if let Some(bridge) = app.try_state::<AgentBridge<R>>() {
                        bridge.stop_now();
                    }
                }
                _ => {}
            })
            .build()
    }
}

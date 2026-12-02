use std::{
    net::{Ipv4Addr, TcpListener},
    sync::Arc,
    time::Duration,
};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ProgressToken,
        ServerCapabilities, ServerConfig, Tool as McpTool, ToolAnnotations,
    },
    service::{NotificationContext, Peer, RequestContext},
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ErrorData, RoleServer, ServerHandler,
};
use serde_json::Value;
use subtle::ConstantTimeEq;
use tauri::Runtime;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    bridge::{AgentBridge, CallOrigin},
    running::Progress,
    tool::{Access, ProgressFn},
};

const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);
const PROGRESS_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

/// Binds synchronously so a busy port is reported right away.
pub(crate) fn bind(port: u16) -> std::io::Result<TcpListener> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

pub(crate) fn spawn<R: Runtime>(
    bridge: AgentBridge<R>,
    listener: TcpListener,
    cancel: CancellationToken,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(error) => {
                bridge.server_failed(error.to_string());
                return;
            }
        };
        let app = router(bridge.clone(), cancel.child_token());
        let served = axum::serve(listener, app)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await;
        if let Err(error) = served {
            bridge.server_failed(error.to_string());
        }
    })
}

fn router<R: Runtime>(bridge: AgentBridge<R>, cancel: CancellationToken) -> Router {
    let handler = McpHandler {
        bridge: bridge.clone(),
    };
    // The guard below is the real gate; the rmcp checks are a second line.
    let config = StreamableHttpServerConfig::default()
        .with_cancellation_token(cancel)
        .enforce_origin_validation();
    // rmcp's 5 minute default would drop the session whenever the user takes a
    // short break. Only local clients connect, so a workday is a safe limit.
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = Some(SESSION_IDLE_TIMEOUT);
    let service =
        StreamableHttpService::new(move || Ok(handler.clone()), Arc::new(sessions), config);
    Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn_with_state(bridge, guard::<R>))
}

/// Rejects anything that is not a local, non-browser request with the right token.
async fn guard<R: Runtime>(
    State(bridge): State<AgentBridge<R>>,
    request: Request,
    next: Next,
) -> Response {
    match check_request(request.headers(), bridge.token().as_deref()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => rejection.into_response(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rejection {
    ForeignHost,
    BrowserOrigin,
    Unauthorized,
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::ForeignHost => (
                StatusCode::FORBIDDEN,
                "Forbidden: the Host header must name a loopback address.",
            ),
            Self::BrowserOrigin => (
                StatusCode::FORBIDDEN,
                "Forbidden: browser requests (with an Origin header) are not accepted.",
            ),
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "Unauthorized: send 'Authorization: Bearer <token>' with the token shown in the app's agent settings.",
            ),
        };
        let mut response = (status, Body::from(message)).into_response();
        if self == Self::Unauthorized {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

fn check_request(headers: &HeaderMap, token: Option<&str>) -> Result<(), Rejection> {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    if !host.is_some_and(is_loopback_host) {
        return Err(Rejection::ForeignHost);
    }
    if headers.contains_key(header::ORIGIN) {
        return Err(Rejection::BrowserOrigin);
    }
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_token);
    let authorized = match (presented, token) {
        (Some(presented), Some(token)) => bool::from(presented.as_bytes().ct_eq(token.as_bytes())),
        _ => false,
    };
    if authorized {
        Ok(())
    } else {
        Err(Rejection::Unauthorized)
    }
}

fn bearer_token(value: &str) -> Option<&str> {
    let (scheme, token) = value.trim().split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((name, _)) => name,
            None => return false,
        }
    } else {
        host.split(':').next().unwrap_or_default()
    };
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "::1"
}

/// Sends a tool's progress reports to the client as MCP progress notifications,
/// in order, from one task. The task ends once the call dropped the reporter and
/// every report went out; await it before sending the result, or the response
/// stream closes first and the last reports are lost.
fn forward_progress(
    peer: Peer<RoleServer>,
    token: ProgressToken,
) -> (ProgressFn, tauri::async_runtime::JoinHandle<()>) {
    let (sender, mut receiver) = mpsc::unbounded_channel::<Progress>();
    let task = tauri::async_runtime::spawn(async move {
        while let Some(progress) = receiver.recv().await {
            let mut param = ProgressNotificationParam::new(token.clone(), progress.progress);
            if let Some(total) = progress.total {
                param = param.with_total(total);
            }
            if let Some(message) = progress.message {
                param = param.with_message(message);
            }
            if peer.notify_progress(param).await.is_err() {
                break;
            }
        }
    });
    let report: ProgressFn = Arc::new(move |progress| {
        let _ = sender.send(progress);
    });
    (report, task)
}

/// One instance per MCP session; all of them share the bridge.
struct McpHandler<R: Runtime> {
    bridge: AgentBridge<R>,
}

impl<R: Runtime> Clone for McpHandler<R> {
    fn clone(&self) -> Self {
        Self {
            bridge: self.bridge.clone(),
        }
    }
}

impl<R: Runtime> ServerHandler for McpHandler<R> {
    fn get_info(&self) -> ServerConfig {
        let config = self.bridge.config();
        let instructions = config.instructions.clone().unwrap_or_else(|| {
            format!(
                "Tools of the {} desktop app, running on this computer. Results are compact JSON. \
                 Responses over {} bytes are truncated, so prefer filters and paging (limit, cursor) \
                 and ask for details only when needed. Write tools ask the user to confirm in the app.",
                config.display_name, config.max_response_bytes
            )
        });
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
        .with_server_info(Implementation::new(&config.name, &config.version))
        .with_instructions(instructions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = self
            .bridge
            .tools()
            .iter()
            .map(|tool| {
                let read_only = tool.access == Access::Read;
                McpTool::new(
                    tool.name.clone(),
                    tool.description.clone(),
                    tool.input_schema.clone(),
                )
                .with_annotations(
                    ToolAnnotations::new()
                        .read_only(read_only)
                        .destructive(!read_only),
                )
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.map(Value::Object).unwrap_or(Value::Null);
        let (forward, forwarding) = match context.meta.get_progress_token() {
            Some(token) => {
                let (report, task) = forward_progress(context.peer.clone(), token);
                (Some(report), Some(task))
            }
            None => (None, None),
        };
        let origin = CallOrigin {
            client: context
                .client_info()
                .map(|info| info.title.unwrap_or(info.name)),
            forward_progress: forward,
        };
        let result = self
            .bridge
            .call_tool_from(&request.name, arguments, origin)
            .await;
        if let Some(task) = forwarding {
            // Bounded, in case a tool kept a reporter alive past its call.
            let _ = tokio::time::timeout(PROGRESS_DRAIN_TIMEOUT, task).await;
        }
        let content = vec![ContentBlock::text(result.text)];
        let result = if result.is_error {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        };
        Ok(result.into())
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        self.bridge.add_peer(context.peer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(name.clone(), HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn loopback_hosts_are_recognized() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:47821",
            "localhost:1",
            "LOCALHOST",
            "[::1]:80",
            "[::1]",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "example.com",
            "127.0.0.2",
            "localhost.evil",
            "[::2]:80",
            "[::1",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    fn bearer_scheme_is_case_insensitive() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("bearer  abc "), Some("abc"));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("abc"), None);
    }

    #[test]
    fn requests_need_host_no_origin_and_the_token() {
        let ok = headers(&[
            (header::HOST, "127.0.0.1:1"),
            (header::AUTHORIZATION, "Bearer secret"),
        ]);
        assert_eq!(check_request(&ok, Some("secret")), Ok(()));
        assert_eq!(
            check_request(&ok, Some("other")),
            Err(Rejection::Unauthorized)
        );
        assert_eq!(check_request(&ok, None), Err(Rejection::Unauthorized));

        let no_host = headers(&[(header::AUTHORIZATION, "Bearer secret")]);
        assert_eq!(
            check_request(&no_host, Some("secret")),
            Err(Rejection::ForeignHost)
        );

        let foreign_host = headers(&[
            (header::HOST, "attacker.example:1"),
            (header::AUTHORIZATION, "Bearer secret"),
        ]);
        assert_eq!(
            check_request(&foreign_host, Some("secret")),
            Err(Rejection::ForeignHost)
        );

        let browser = headers(&[
            (header::HOST, "localhost:1"),
            (header::ORIGIN, "http://localhost:1"),
            (header::AUTHORIZATION, "Bearer secret"),
        ]);
        assert_eq!(
            check_request(&browser, Some("secret")),
            Err(Rejection::BrowserOrigin)
        );
    }

    #[test]
    fn unauthorized_responses_ask_for_a_bearer_token() {
        let response = Rejection::Unauthorized.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
        assert_eq!(
            Rejection::BrowserOrigin.into_response().status(),
            StatusCode::FORBIDDEN
        );
    }
}

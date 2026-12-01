use std::{future::Future, sync::Arc};

use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Runtime};

/// A write tool call waiting for the user's decision.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmRequest {
    /// Pass this back when answering from a custom UI.
    pub id: String,
    pub app_name: String,
    pub tool: String,
    /// Human-readable description of what the call will do.
    pub summary: String,
    pub arguments: Value,
}

pub(crate) type Confirmer = Arc<dyn Fn(ConfirmRequest) -> BoxFuture<'static, bool> + Send + Sync>;

pub(crate) fn boxed_confirmer<F, Fut>(confirm: F) -> Confirmer
where
    F: Fn(ConfirmRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = bool> + Send + 'static,
{
    Arc::new(move |request| Box::pin(confirm(request)))
}

pub(crate) fn dialog_text(request: &ConfirmRequest) -> (String, String) {
    let title = format!("{}: allow agent action?", request.app_name);
    let description = format!(
        "An AI agent wants to run \"{}\".\n\n{}\n\nAllow this action?",
        request.tool, request.summary
    );
    (title, description)
}

/// Native Allow/Deny dialog. Resolves to `false` when the dialog cannot be shown.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) async fn native_dialog<R: Runtime>(app: &AppHandle<R>, request: ConfirmRequest) -> bool {
    use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};

    const ALLOW: &str = "Allow";
    let (title, description) = dialog_text(&request);
    let (sender, receiver) = tokio::sync::oneshot::channel();

    // Same pattern as tauri-plugin-dialog: create the dialog on the main thread,
    // wait for the answer on a helper thread.
    let shown = app.run_on_main_thread(move || {
        let dialog = AsyncMessageDialog::new()
            .set_title(title)
            .set_description(description)
            .set_level(MessageLevel::Warning)
            .set_buttons(MessageButtons::OkCancelCustom(ALLOW.into(), "Deny".into()))
            .show();
        std::thread::spawn(move || {
            let answer = futures::executor::block_on(dialog);
            let allowed = match answer {
                MessageDialogResult::Ok | MessageDialogResult::Yes => true,
                MessageDialogResult::Custom(label) => label == ALLOW,
                _ => false,
            };
            let _ = sender.send(allowed);
        });
    });
    if let Err(error) = shown {
        log::warn!("agent bridge could not show the confirmation dialog: {error}");
        return false;
    }
    receiver.await.unwrap_or(false)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) async fn native_dialog<R: Runtime>(
    _app: &AppHandle<R>,
    _request: ConfirmRequest,
) -> bool {
    log::warn!(
        "agent bridge has no native confirmation dialog on this platform; register a confirm UI"
    );
    false
}

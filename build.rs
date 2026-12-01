const COMMANDS: &[&str] = &[
    "get_status",
    "set_enabled",
    "set_port",
    "regenerate_token",
    "set_auto_approve",
    "get_activity",
    "register_tool",
    "unregister_tool",
    "complete_call",
    "register_confirm_ui",
    "unregister_confirm_ui",
    "respond_confirm",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).build();
}

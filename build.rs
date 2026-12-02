const COMMANDS: &[&str] = &[
    "get_status",
    "set_enabled",
    "set_port",
    "regenerate_token",
    "set_auto_approve",
    "get_activity",
    "get_running",
    "report_progress",
    "register_tool",
    "unregister_tool",
    "complete_call",
    "register_confirm_ui",
    "unregister_confirm_ui",
    "respond_confirm",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).build();
    embed_test_manifest();
}

/// Test binaries need the Common Controls v6 manifest that a real Tauri app
/// embeds, otherwise they fail to start with STATUS_ENTRYPOINT_NOT_FOUND
/// (the native dialog imports TaskDialogIndirect). Link args only apply to
/// this package's own test targets, never to apps that depend on it.
fn embed_test_manifest() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }
    let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("tests")
        .join("windows-app-manifest.xml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
}

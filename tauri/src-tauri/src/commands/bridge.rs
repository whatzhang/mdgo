//! Frontend WebSocket bridge commands.

use crate::core::bridge;

/// Return the local WebSocket port used by the frontend bridge.
#[tauri::command]
pub fn get_bridge_port() -> Result<u16, String> {
    bridge::get_port().ok_or_else(|| "WebSocket bridge is not started".to_string())
}

/// Return the per-process token; the frontend must append it to the WS URL.
#[tauri::command]
pub fn get_bridge_token() -> Result<String, String> {
    bridge::get_token().ok_or_else(|| "WebSocket token is not ready".to_string())
}

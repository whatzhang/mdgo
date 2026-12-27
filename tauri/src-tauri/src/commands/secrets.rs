//! 模型凭据 IPC：仅暴露按接入层 ID 存取的系统凭据库操作，不提供任意服务名。

use crate::core::secrets;

/// 读取某接入层 API Key（供后端请求转发/设置表单回显使用，不落普通配置）。
#[tauri::command]
pub fn llm_secret_get_profile(profile_id: String) -> Result<Option<String>, String> {
    secrets::get_llm_profile_secret(&profile_id)
}

/// 保存或清空某接入层的 API Key。
#[tauri::command]
pub fn llm_secret_set_profile(profile_id: String, api_key: String) -> Result<(), String> {
    secrets::set_llm_profile_secret(&profile_id, &api_key)
}

/// 删除接入层时一并删除系统凭据库条目。
#[tauri::command]
pub fn llm_secret_delete_profile(profile_id: String) -> Result<(), String> {
    secrets::delete_llm_profile_secret(&profile_id)
}

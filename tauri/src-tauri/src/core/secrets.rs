//! 模型接入层的系统凭据库封装。
//!
//! 普通配置（`app-settings.json` / `llm_config.json` / 工作区配置）只保存模型
//! 元数据，不再持久化 API Key。这里复用项目已有的 `keyring` 依赖，与邮件、
//! GitHub、云同步保持同一安全存储；不自行实现加密。

const LLM_SERVICE: &str = "mdgo-llm";
const ACTIVE_LLM_ID: &str = "__active__";
const MAX_PROFILE_ID_CHARS: usize = 160;
const MAX_SECRET_BYTES: usize = 16 * 1024;

fn validate_profile_id(profile_id: &str) -> Result<(), String> {
    if profile_id.is_empty()
        || profile_id.chars().count() > MAX_PROFILE_ID_CHARS
        || !profile_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("模型接入层 ID 非法".to_string());
    }
    Ok(())
}

/// 面向用户接入层 ID 的校验：在通用语法校验之外，禁止占用内部保留的 active 条目。
/// 内部 active 存取必须走 `entry(ACTIVE_LLM_ID)`，不能被前端 profile 命令读写。
fn validate_user_profile_id(profile_id: &str) -> Result<(), String> {
    validate_profile_id(profile_id)?;
    if profile_id == ACTIVE_LLM_ID {
        return Err("模型接入层 ID 非法".to_string());
    }
    Ok(())
}

fn entry(profile_id: &str) -> Result<keyring::Entry, String> {
    validate_profile_id(profile_id)?;
    keyring::Entry::new(LLM_SERVICE, &format!("profile:{profile_id}"))
        .map_err(|e| format!("打开系统凭据库失败: {e}"))
}

/// 写入（空串等于删除）某接入层的 API Key。
pub fn set_llm_profile_secret(profile_id: &str, secret: &str) -> Result<(), String> {
    validate_user_profile_id(profile_id)?;
    set_secret(profile_id, secret)
}

fn set_secret(profile_id: &str, secret: &str) -> Result<(), String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return delete_secret(profile_id);
    }
    if trimmed.len() > MAX_SECRET_BYTES {
        return Err("API Key 过长，拒绝写入系统凭据库".to_string());
    }
    entry(profile_id)?
        .set_password(trimmed)
        .map_err(|e| format!("写入系统凭据库失败: {e}"))
}

/// 读取接入层密钥；未配置返回 None。调用方不得把结果写日志或持久化。
pub fn get_llm_profile_secret(profile_id: &str) -> Result<Option<String>, String> {
    validate_user_profile_id(profile_id)?;
    get_secret(profile_id)
}

fn get_secret(profile_id: &str) -> Result<Option<String>, String> {
    match entry(profile_id)?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("读取系统凭据库失败: {e}")),
    }
}

/// 删除接入层密钥；条目不存在视为成功（幂等）。
pub fn delete_llm_profile_secret(profile_id: &str) -> Result<(), String> {
    validate_user_profile_id(profile_id)?;
    delete_secret(profile_id)
}

fn delete_secret(profile_id: &str) -> Result<(), String> {
    match entry(profile_id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("删除系统凭据库条目失败: {e}")),
    }
}

/// 当前后端生效连接使用的 key。启动恢复与不经过设置页的旧命令兼容使用。
pub fn get_active_llm_secret() -> Result<Option<String>, String> {
    get_secret(ACTIVE_LLM_ID)
}

/// 写入当前连接 key；空串等于删除。
pub fn set_active_llm_secret(secret: &str) -> Result<(), String> {
    set_secret(ACTIVE_LLM_ID, secret)
}

/// 删除当前连接 key。
pub fn delete_active_llm_secret() -> Result<(), String> {
    delete_secret(ACTIVE_LLM_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_id_rejects_path_like_or_empty_values() {
        for bad in ["", "../x", "a/b", "a\\b", "a:b", "含中文", "a b"] {
            assert!(validate_profile_id(bad).is_err(), "应拒绝 {bad:?}");
        }
        for ok in ["profile-1712345678901-a1b2c3", "p1", "P._-9"] {
            assert!(validate_profile_id(ok).is_ok(), "应接受 {ok}");
        }
    }

    #[test]
    fn active_entry_is_internal_and_hidden_from_user_profiles() {
        // 内部 active 条目必须能通过语法校验并构造 entry，否则保存/启动恢复会失败。
        assert!(validate_profile_id(ACTIVE_LLM_ID).is_ok());
        assert!(entry(ACTIVE_LLM_ID).is_ok());
        // 但前端 profile 命令不能占用保留 ID。
        assert!(validate_user_profile_id(ACTIVE_LLM_ID).is_err());
        assert!(validate_user_profile_id("p1").is_ok());
    }

    #[test]
    fn oversized_secret_is_rejected_before_keyring_access() {
        let too_long = "x".repeat(MAX_SECRET_BYTES + 1);
        assert!(
            set_llm_profile_secret("p1", &too_long)
                .unwrap_err()
                .contains("过长")
        );
    }
}

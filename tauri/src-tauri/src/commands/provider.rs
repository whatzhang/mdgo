//! Provider registry / OAuth commands (P1-7).

use crate::core::provider::ProviderProfile;

/// Return built-in provider capability matrix.
#[tauri::command]
pub fn provider_registry() -> Vec<ProviderProfile> {
    crate::core::provider::builtin_providers()
}

/// Return default provider profile for a protocol.
#[tauri::command]
pub fn provider_for_protocol(protocol: String) -> ProviderProfile {
    crate::core::provider::profile_for_protocol(&protocol)
}

/// Generic OAuth 2.0 Authorization Code + PKCE.
#[tauri::command]
pub async fn provider_oauth_authorize(
    config: crate::core::provider::OAuthProviderConfig,
) -> Result<crate::core::provider::OAuthTokens, String> {
    crate::core::provider::oauth_authorize(config).await
}

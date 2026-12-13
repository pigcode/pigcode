//! Shared rules for recognizing credential fields before displaying or persisting them.

/// Tests the field name, never the content. Arbitrarily named values can still be
/// explicitly marked as secrets by the user.
#[must_use]
pub fn is_sensitive_key_name(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    if matches!(
        normalized.as_str(),
        "token"
            | "accesstoken"
            | "refreshtoken"
            | "apikey"
            | "password"
            | "passwd"
            | "secret"
            | "clientsecret"
            | "authorization"
            | "cookie"
            | "ticket"
            | "privatekey"
            | "credential"
            | "credentials"
    ) {
        return true;
    }

    const SUFFIXES: &[&str] = &[
        "token",
        "apikey",
        "password",
        "passwd",
        "secret",
        "privatekey",
        "authorization",
        "cookie",
        "credential",
    ];
    SUFFIXES.iter().any(|suffix| normalized.ends_with(suffix))
}

/// Agent environment variables also include provider-specific key pairs.
#[must_use]
pub fn is_agent_secret_env_key(key: &str) -> bool {
    is_sensitive_key_name(key)
        || matches!(
            key.trim().to_ascii_uppercase().as_str(),
            "AWS_SECRET_ACCESS_KEY" | "AWS_ACCESS_KEY_ID" | "AZURE_STORAGE_KEY"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protects_common_agent_credentials_without_hiding_token_limits_or_paths() {
        for key in [
            "anthropic_auth_TOKEN",
            "private-key",
            "MyAppAPIKey",
            "github_token",
            "AWS_SECRET_ACCESS_KEY",
            "OPENCODE_SERVER_PASSWORD",
        ] {
            assert!(is_agent_secret_env_key(key), "{key}");
        }
        for key in [
            "MAX_TOKENS",
            "ACCESS_TOKEN_FILE",
            "CLICOLOR",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "TOKEN_LIMIT",
            "OPENAI_BASE_URL",
        ] {
            assert!(!is_agent_secret_env_key(key), "{key}");
        }
    }
}

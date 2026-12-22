use thiserror::Error;

/// Actionable local-LLM inference errors surfaced without Warp cloud credit/login CTAs.
#[derive(Debug, Error)]
pub enum LocalLlmError {
    #[error(
        "No personal model is configured. Add a DeepSeek API key, third-party relay, or local LLM gateway in Settings -> AI (or /api-keys in TUI)."
    )]
    NoModelConfigured,

    #[error("Invalid model endpoint URL: {0}")]
    InvalidUrl(String),

    #[error("Authentication failed (HTTP {status}) at {url}: {message}")]
    AuthenticationFailed {
        status: u16,
        url: String,
        message: String,
    },

    #[error("Model or endpoint not found (HTTP 404) at {url}: {message}")]
    EndpointNotFound { url: String, message: String },

    #[error("Provider rate limit or quota reached (HTTP 429) at {url}: {message}")]
    RateLimited { url: String, message: String },

    #[error("Provider returned HTTP {status} from {url}: {message}")]
    HttpStatus {
        status: u16,
        url: String,
        message: String,
    },

    #[error("Could not connect to {url}: {detail}")]
    ConnectionFailed { url: String, detail: String },

    #[error("LLM stream interrupted: {0}")]
    StreamError(String),

    #[error("Unexpected LLM response format: {0}")]
    InvalidResponse(String),
}

impl LocalLlmError {
    pub fn from_http_status(status: u16, url: String, body: String) -> Self {
        let message = extract_provider_error_message(&body);
        match status {
            401 | 403 => Self::AuthenticationFailed {
                status,
                url,
                message,
            },
            404 => Self::EndpointNotFound { url, message },
            429 => Self::RateLimited { url, message },
            _ => Self::HttpStatus {
                status,
                url,
                message,
            },
        }
    }
}

fn extract_provider_error_message(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "empty error response body".to_owned();
    }
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(msg) = json
            .get("error")
            .and_then(|err| err.get("message").and_then(serde_json::Value::as_str))
            .or_else(|| json.get("error").and_then(serde_json::Value::as_str))
            .or_else(|| json.get("message").and_then(serde_json::Value::as_str))
            .or_else(|| json.get("detail").and_then(serde_json::Value::as_str))
    {
        return msg.to_owned();
    }
    const MAX_LEN: usize = 320;
    if trimmed.chars().count() > MAX_LEN {
        let prefix: String = trimmed.chars().take(MAX_LEN).collect();
        format!("{prefix}...")
    } else {
        trimmed.to_owned()
    }
}

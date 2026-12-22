use ai::api_keys::{ApiKeys, CustomEndpoint, CustomEndpointSchema};
use url::Url;
use warp_multi_agent_api as api;

use crate::error::LocalLlmError;

const DEFAULT_DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";
const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com";
const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_GOOGLE_OPENAI_BASE_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/openai";

/// Resolved direct-LLM inference target for a single turn or single-shot completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLlmTarget {
    /// Warp-side model identifier (preset slug or custom endpoint model config_key).
    pub model_id: String,
    /// Upstream model slug sent in the provider request payload.
    pub model_name: String,
    /// Human-readable display label shown in Warp conversation metadata.
    pub display_name: String,
    /// Base URL configured by the user or built-in provider default.
    pub base_url: String,
    /// Optional API key (None or blank omits auth headers for keyless local gateways).
    pub api_key: Option<String>,
    /// Wire protocol spoken by the upstream endpoint.
    pub schema: CustomEndpointSchema,
    /// Effective input context window budget in tokens.
    pub context_window_limit: u32,
    /// Whether same-turn assistant tool-call messages must preserve reasoning_content.
    pub preserve_same_turn_reasoning: bool,
}

impl ResolvedLlmTarget {
    /// Returns the normalized HTTP endpoint URL for this target's protocol schema.
    pub fn endpoint_url(&self) -> Result<String, LocalLlmError> {
        normalize_endpoint_url(&self.base_url, self.schema)
    }
}

/// Normalizes diverse user-supplied base URLs (bare host, /v1, custom prefix, or full
/// endpoint path) into the concrete POST URL for schema without duplicating segments.
pub fn normalize_endpoint_url(
    base_url: &str,
    schema: CustomEndpointSchema,
) -> Result<String, LocalLlmError> {
    let trimmed = base_url.trim();
    let mut parsed = Url::parse(trimmed)
        .map_err(|err| LocalLlmError::InvalidUrl(format!("{trimmed}: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(LocalLlmError::InvalidUrl(format!(
            "{trimmed}: URL must use http:// or https:// with a valid host"
        )));
    }
    let suffix = match schema {
        CustomEndpointSchema::OpenaiChatCompletions => "/chat/completions",
        CustomEndpointSchema::OpenaiResponses => "/responses",
        CustomEndpointSchema::AnthropicMessages => "/messages",
    };
    let current_path = parsed.path().trim_end_matches('/');
    let resolved_path = if current_path.ends_with(suffix) {
        current_path.to_owned()
    } else if current_path.is_empty() {
        format!("/v1{suffix}")
    } else {
        format!("{current_path}{suffix}")
    };
    parsed.set_path(&resolved_path);
    parsed.set_fragment(None);
    Ok(parsed.into())
}

/// Resolves a Warp model ID (preset, custom endpoint config_key, or local custom model router)
/// against locally stored provider keys and custom endpoint definitions.
pub fn resolve_target(
    requested_model_id: &str,
    keys: &ApiKeys,
    endpoints: &[CustomEndpoint],
    context_override: Option<u32>,
    routers: Option<&api::request::settings::CustomModelRouters>,
    latest_prompt: &str,
) -> Result<ResolvedLlmTarget, LocalLlmError> {
    let effective_id = evaluate_local_router(requested_model_id, routers, latest_prompt)
        .unwrap_or_else(|| requested_model_id.trim().to_owned());

    if let Some(target) = resolve_explicit_target(&effective_id, keys, endpoints, context_override)
    {
        return Ok(target);
    }

    if let Some(target) = resolve_first_available_target(keys, endpoints, context_override) {
        return Ok(target);
    }

    Err(LocalLlmError::NoModelConfigured)
}

fn evaluate_local_router(
    model_id: &str,
    routers: Option<&api::request::settings::CustomModelRouters>,
    latest_prompt: &str,
) -> Option<String> {
    let router = routers?
        .routers
        .iter()
        .find(|router| router.config_key == model_id)?;
    let kind = router.router.as_ref()?;
    let chosen = match kind {
        api::request::settings::custom_model_routers::custom_model_router::Router::Prompt(
            prompt_router,
        ) => {
            let prompt_lower = latest_prompt.to_ascii_lowercase();
            prompt_router
                .rules
                .iter()
                .find(|rule| prompt_matches_rule(&prompt_lower, &rule.rule))
                .map(|rule| rule.model.as_str())
                .unwrap_or(prompt_router.default.as_str())
        }
        api::request::settings::custom_model_routers::custom_model_router::Router::Complexity(
            complexity_router,
        ) => match classify_prompt_complexity(latest_prompt) {
            PromptComplexity::Easy if !complexity_router.easy.is_empty() => {
                complexity_router.easy.as_str()
            }
            PromptComplexity::Medium if !complexity_router.medium.is_empty() => {
                complexity_router.medium.as_str()
            }
            PromptComplexity::Hard if !complexity_router.hard.is_empty() => {
                complexity_router.hard.as_str()
            }
            _ => complexity_router.default.as_str(),
        },
    };
    (!chosen.trim().is_empty()).then(|| chosen.trim().to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptComplexity {
    Easy,
    Medium,
    Hard,
}

fn classify_prompt_complexity(prompt: &str) -> PromptComplexity {
    let len = prompt.chars().count();
    let lower = prompt.to_ascii_lowercase();
    let hard_signals = [
        "architect",
        "refactor",
        "migrate",
        "concurrency",
        "deadlock",
        "race condition",
        "debug",
        "optimize",
        "design",
    ];
    if len > 450 || hard_signals.iter().any(|signal| lower.contains(signal)) {
        PromptComplexity::Hard
    } else if len > 120 || prompt.contains('\n') {
        PromptComplexity::Medium
    } else {
        PromptComplexity::Easy
    }
}

fn prompt_matches_rule(prompt_lower: &str, rule_description: &str) -> bool {
    let keywords: Vec<String> = rule_description
        .to_ascii_lowercase()
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '-')
        .filter(|token| token.chars().count() >= 3)
        .filter(|token| {
            !matches!(
                *token,
                "the" | "and" | "for" | "with" | "from" | "that" | "this" | "use" | "when" | "any"
            )
        })
        .map(str::to_owned)
        .collect();
    !keywords.is_empty() && keywords.iter().any(|kw| prompt_lower.contains(kw))
}

fn resolve_explicit_target(
    model_id: &str,
    keys: &ApiKeys,
    endpoints: &[CustomEndpoint],
    context_override: Option<u32>,
) -> Option<ResolvedLlmTarget> {
    for endpoint in endpoints {
        if endpoint.url.trim().is_empty() {
            continue;
        }
        if let Some(model) = endpoint
            .models
            .iter()
            .find(|m| !m.name.trim().is_empty() && (m.config_key == model_id || m.name == model_id))
        {
            let api_key = (!endpoint.api_key.trim().is_empty()).then(|| endpoint.api_key.clone());
            let context_window_limit = context_override
                .filter(|&limit| limit > 0)
                .or(model.context_window)
                .unwrap_or_else(|| default_context_window(&model.name, endpoint.schema));
            return Some(ResolvedLlmTarget {
                model_id: model.config_key.clone(),
                model_name: model.name.clone(),
                display_name: model.display_label().to_owned(),
                base_url: endpoint.url.clone(),
                api_key,
                schema: endpoint.schema,
                context_window_limit,
                preserve_same_turn_reasoning: model_needs_same_turn_reasoning(&model.name),
            });
        }
    }

    let non_empty = |opt: &Option<String>| {
        opt.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let lower = model_id.to_ascii_lowercase();
    if lower.starts_with("deepseek") {
        let api_key = non_empty(&keys.deepseek)?;
        return Some(ResolvedLlmTarget {
            model_id: model_id.to_owned(),
            model_name: model_id.to_owned(),
            display_name: deepseek_display_name(model_id),
            base_url: DEFAULT_DEEPSEEK_BASE_URL.to_owned(),
            api_key: Some(api_key),
            schema: CustomEndpointSchema::OpenaiChatCompletions,
            context_window_limit: context_override.filter(|&l| l > 0).unwrap_or(65_536),
            preserve_same_turn_reasoning: model_needs_same_turn_reasoning(model_id),
        });
    }
    if lower.starts_with("claude") {
        let api_key = non_empty(&keys.anthropic)?;
        return Some(ResolvedLlmTarget {
            model_id: model_id.to_owned(),
            model_name: model_id.to_owned(),
            display_name: model_id.to_owned(),
            base_url: DEFAULT_ANTHROPIC_BASE_URL.to_owned(),
            api_key: Some(api_key),
            schema: CustomEndpointSchema::AnthropicMessages,
            context_window_limit: context_override.filter(|&l| l > 0).unwrap_or(200_000),
            preserve_same_turn_reasoning: false,
        });
    }
    if lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("chatgpt-")
    {
        let api_key = non_empty(&keys.openai)?;
        return Some(ResolvedLlmTarget {
            model_id: model_id.to_owned(),
            model_name: model_id.to_owned(),
            display_name: model_id.to_owned(),
            base_url: DEFAULT_OPENAI_BASE_URL.to_owned(),
            api_key: Some(api_key),
            schema: CustomEndpointSchema::OpenaiChatCompletions,
            context_window_limit: context_override.filter(|&l| l > 0).unwrap_or(128_000),
            preserve_same_turn_reasoning: false,
        });
    }
    if lower.starts_with("gemini") {
        let api_key = non_empty(&keys.google)?;
        return Some(ResolvedLlmTarget {
            model_id: model_id.to_owned(),
            model_name: model_id.to_owned(),
            display_name: model_id.to_owned(),
            base_url: DEFAULT_GOOGLE_OPENAI_BASE_URL.to_owned(),
            api_key: Some(api_key),
            schema: CustomEndpointSchema::OpenaiChatCompletions,
            context_window_limit: context_override.filter(|&l| l > 0).unwrap_or(128_000),
            preserve_same_turn_reasoning: false,
        });
    }
    None
}

fn resolve_first_available_target(
    keys: &ApiKeys,
    endpoints: &[CustomEndpoint],
    context_override: Option<u32>,
) -> Option<ResolvedLlmTarget> {
    if keys
        .deepseek
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return resolve_explicit_target("deepseek-chat", keys, endpoints, context_override);
    }
    for endpoint in endpoints {
        if endpoint.url.trim().is_empty() {
            continue;
        }
        if let Some(model) = endpoint.models.iter().find(|m| !m.name.trim().is_empty()) {
            return resolve_explicit_target(&model.config_key, keys, endpoints, context_override);
        }
    }
    if keys
        .anthropic
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return resolve_explicit_target("claude-sonnet-4-5", keys, endpoints, context_override);
    }
    if keys.openai.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        return resolve_explicit_target("gpt-5", keys, endpoints, context_override);
    }
    if keys.google.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        return resolve_explicit_target("gemini-2.5-pro", keys, endpoints, context_override);
    }
    None
}

fn deepseek_display_name(model_id: &str) -> String {
    match model_id {
        "deepseek-chat" => "DeepSeek Chat".to_owned(),
        "deepseek-reasoner" => "DeepSeek Reasoner".to_owned(),
        other => other.to_owned(),
    }
}

fn default_context_window(model_name: &str, schema: CustomEndpointSchema) -> u32 {
    let lower = model_name.to_ascii_lowercase();
    if lower.contains("deepseek") {
        65_536
    } else if matches!(schema, CustomEndpointSchema::AnthropicMessages) || lower.contains("claude")
    {
        200_000
    } else {
        128_000
    }
}

/// DeepSeek Reasoner / R1 models require assistant tool-call messages within the active user turn
/// to echo back reasoning_content.
pub fn model_needs_same_turn_reasoning(model_name: &str) -> bool {
    let lower = model_name.to_ascii_lowercase();
    lower.contains("deepseek-reasoner") || lower.contains("deepseek-r1")
}

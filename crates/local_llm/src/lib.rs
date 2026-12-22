pub mod context;
pub mod error;
pub mod prompt;
pub mod providers;
pub mod target;
pub mod tools;
pub mod translate_in;
pub mod translate_out;

use std::time::Duration;

use ai::api_keys::CustomEndpointSchema;
use futures::StreamExt;
use futures::stream::BoxStream;
use warp_multi_agent_api as api;

use crate::error::LocalLlmError;
use crate::providers::ProviderChunk;
use crate::target::ResolvedLlmTarget;
use crate::translate_in::{LlmMessage, UserPart, prepare_turn};
use crate::translate_out::{ResponseEventTranslator, TokenUsageSummary};

/// Output stream matching Warp's multi-agent response event contract.
pub type LocalOutputStream = BoxStream<'static, Result<api::ResponseEvent, LocalLlmError>>;

/// Builds an independent HTTP client decoupled from Warp cloud headers/IAP hooks and allowing
/// plain `http://` connections for local LLM gateways.
pub fn build_http_client() -> Result<reqwest::Client, LocalLlmError> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| LocalLlmError::InvalidResponse(format!("HTTP client init failed: {err}")))
}

/// Runs a streaming Agent Mode turn directly against `target`, emitting Warp `ResponseEvent`s.
pub async fn generate_multi_agent_output(
    request: &api::Request,
    target: ResolvedLlmTarget,
) -> Result<LocalOutputStream, LocalLlmError> {
    let client = build_http_client()?;
    let prepared = prepare_turn(
        request,
        target.context_window_limit,
        target.preserve_same_turn_reasoning,
    );
    let existing_conv_id = request
        .metadata
        .as_ref()
        .map(|m| m.conversation_id.as_str());
    let mut translator = ResponseEventTranslator::new(
        existing_conv_id,
        prepared.active_task_id,
        target.model_id.clone(),
        target.display_name.clone(),
    );

    let tool_specs = prepared.registry.specs().to_vec();
    let provider_stream = match target.schema {
        CustomEndpointSchema::OpenaiChatCompletions => {
            providers::openai_chat::stream_chat_completions(
                client,
                target,
                prepared.system_prompt,
                prepared.messages,
                tool_specs,
            )
            .await?
        }
        CustomEndpointSchema::AnthropicMessages => {
            providers::anthropic::stream_messages(
                client,
                target,
                prepared.system_prompt,
                prepared.messages,
                tool_specs,
            )
            .await?
        }
        CustomEndpointSchema::OpenaiResponses => {
            providers::openai_responses::stream_responses(
                client,
                target,
                prepared.system_prompt,
                prepared.messages,
                tool_specs,
            )
            .await?
        }
    };

    let is_new_task = prepared.is_new_task;
    let echoed_inputs = prepared.echoed_inputs;
    let registry = prepared.registry;

    let output = async_stream::try_stream! {
        yield translator.init_event();
        yield translator.preamble_event(is_new_task, echoed_inputs);

        let mut usage = TokenUsageSummary::default();
        futures::pin_mut!(provider_stream);
        while let Some(chunk_res) = provider_stream.next().await {
            match chunk_res? {
                ProviderChunk::ReasoningDelta(delta) => {
                    if let Some(ev) = translator.on_reasoning_delta(&delta) {
                        yield ev;
                    }
                }
                ProviderChunk::TextDelta(delta) => {
                    if let Some(ev) = translator.on_text_delta(&delta) {
                        yield ev;
                    }
                }
                ProviderChunk::ToolCalls(calls) => {
                    if let Some(ev) = translator.on_tool_calls(calls, &registry) {
                        yield ev;
                    }
                }
                ProviderChunk::Usage(u) => {
                    usage = u;
                }
            }
        }

        yield translator.finished_event(usage);
    };

    Ok(output.boxed())
}

/// Runs a lightweight single-shot text completion (no tools) against `target` for secondary local
/// AI features (AI Assistant, Commit/PR text, Block titles, etc.).
pub async fn complete_single_shot(
    target: ResolvedLlmTarget,
    system_prompt: String,
    user_prompt: String,
) -> Result<String, LocalLlmError> {
    let client = build_http_client()?;
    let messages = vec![LlmMessage::User {
        parts: vec![UserPart::Text(user_prompt)],
    }];
    let mut stream = match target.schema {
        CustomEndpointSchema::OpenaiChatCompletions => {
            providers::openai_chat::stream_chat_completions(
                client,
                target,
                system_prompt,
                messages,
                Vec::new(),
            )
            .await?
        }
        CustomEndpointSchema::AnthropicMessages => {
            providers::anthropic::stream_messages(
                client,
                target,
                system_prompt,
                messages,
                Vec::new(),
            )
            .await?
        }
        CustomEndpointSchema::OpenaiResponses => {
            providers::openai_responses::stream_responses(
                client,
                target,
                system_prompt,
                messages,
                Vec::new(),
            )
            .await?
        }
    };

    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        if let ProviderChunk::TextDelta(delta) = chunk? {
            text.push_str(&delta);
        }
    }
    Ok(text.trim().to_owned())
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

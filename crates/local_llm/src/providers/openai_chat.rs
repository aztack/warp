use std::collections::BTreeMap;

use async_compat::Compat;
use futures::StreamExt;
use serde_json::{Map, Value, json};

use crate::error::LocalLlmError;
use crate::providers::sse::parse_sse_frames;
use crate::providers::{ProviderChunk, ProviderStream};
use crate::target::ResolvedLlmTarget;
use crate::tools::ToolSpec;
use crate::translate_in::{LlmMessage, UserPart};
use crate::translate_out::{CompletedToolCall, TokenUsageSummary};

#[derive(Default)]
struct ToolCallAccumulator {
    id: String,
    name: String,
    arguments: String,
}

pub fn build_payload(
    target: &ResolvedLlmTarget,
    system_prompt: &str,
    messages: &[LlmMessage],
    tools: &[ToolSpec],
    include_stream_options: bool,
) -> Value {
    let mut wire_messages = Vec::with_capacity(messages.len() + 1);
    if !system_prompt.trim().is_empty() {
        wire_messages.push(json!({
            "role": "system",
            "content": system_prompt,
        }));
    }

    for msg in messages {
        match msg {
            LlmMessage::User { parts } => {
                let has_image = parts
                    .iter()
                    .any(|p| matches!(p, UserPart::ImageBase64 { .. }));
                if !has_image {
                    let text = parts
                        .iter()
                        .filter_map(|p| match p {
                            UserPart::Text(t) => Some(t.as_str()),
                            UserPart::ImageBase64 { .. } => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    wire_messages.push(json!({
                        "role": "user",
                        "content": text,
                    }));
                } else {
                    let content: Vec<Value> = parts
                        .iter()
                        .map(|part| match part {
                            UserPart::Text(t) => json!({ "type": "text", "text": t }),
                            UserPart::ImageBase64 { media_type, data } => json!({
                                "type": "image_url",
                                "image_url": { "url": format!("data:{media_type};base64,{data}") }
                            }),
                        })
                        .collect();
                    wire_messages.push(json!({
                        "role": "user",
                        "content": content,
                    }));
                }
            }
            LlmMessage::Assistant {
                reasoning,
                text,
                tool_calls,
            } => {
                let mut obj = Map::new();
                obj.insert("role".to_owned(), Value::String("assistant".to_owned()));
                if text.is_empty() && !tool_calls.is_empty() {
                    obj.insert("content".to_owned(), Value::Null);
                } else {
                    obj.insert("content".to_owned(), Value::String(text.clone()));
                }
                if let Some(reasoning_text) = reasoning
                    && !reasoning_text.is_empty()
                {
                    obj.insert(
                        "reasoning_content".to_owned(),
                        Value::String(reasoning_text.clone()),
                    );
                }
                if !tool_calls.is_empty() {
                    let calls: Vec<Value> = tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": tc.arguments_json,
                                }
                            })
                        })
                        .collect();
                    obj.insert("tool_calls".to_owned(), Value::Array(calls));
                }
                wire_messages.push(Value::Object(obj));
            }
            LlmMessage::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                wire_messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": content,
                }));
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".to_owned(), Value::String(target.model_name.clone()));
    body.insert("messages".to_owned(), Value::Array(wire_messages));
    body.insert("stream".to_owned(), Value::Bool(true));
    if include_stream_options {
        body.insert(
            "stream_options".to_owned(),
            json!({ "include_usage": true }),
        );
    }
    if !tools.is_empty() {
        let wire_tools: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema,
                    }
                })
            })
            .collect();
        body.insert("tools".to_owned(), Value::Array(wire_tools));
    }

    Value::Object(body)
}

pub async fn stream_chat_completions(
    client: reqwest::Client,
    target: ResolvedLlmTarget,
    system_prompt: String,
    messages: Vec<LlmMessage>,
    tools: Vec<ToolSpec>,
) -> Result<ProviderStream, LocalLlmError> {
    let url = target.endpoint_url()?;
    let mut response = send_request(
        &client,
        &url,
        target.api_key.as_deref(),
        &build_payload(&target, &system_prompt, &messages, &tools, true),
    )
    .await?;

    // Some third-party relays and local gateways return 400 when `stream_options` is present.
    // Retry once without `stream_options` so those endpoints work seamlessly.
    if response.status() == reqwest::StatusCode::BAD_REQUEST {
        let status = response.status().as_u16();
        let body_text = Compat::new(response.text()).await.unwrap_or_default();
        if body_text.to_ascii_lowercase().contains("stream_options") {
            response = send_request(
                &client,
                &url,
                target.api_key.as_deref(),
                &build_payload(&target, &system_prompt, &messages, &tools, false),
            )
            .await?;
        } else {
            return Err(LocalLlmError::from_http_status(status, url, body_text));
        }
    }

    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body_text = Compat::new(response.text()).await.unwrap_or_default();
        return Err(LocalLlmError::from_http_status(status, url, body_text));
    }

    let frames = parse_sse_frames(response.bytes_stream());
    let output = async_stream::try_stream! {
        futures::pin_mut!(frames);
        let mut tool_accumulators: BTreeMap<usize, ToolCallAccumulator> = BTreeMap::new();
        let mut usage = TokenUsageSummary::default();
        let mut has_usage = false;

        while let Some(frame_res) = Compat::new(frames.next()).await {
            let frame = frame_res?;
            let data = frame.data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let payload: Value = match serde_json::from_str(data) {
                Ok(val) => val,
                Err(err) => {
                    log::debug!("Ignoring non-JSON SSE data chunk from OpenAI endpoint: {err}");
                    continue;
                }
            };

            if let Some(error_obj) = payload.get("error") {
                let msg = error_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| error_obj.to_string());
                Err(LocalLlmError::StreamError(msg))?;
            }

            if let Some(usage_obj) = payload.get("usage").and_then(Value::as_object) {
                has_usage = true;
                usage.input_tokens = usage_obj
                    .get("prompt_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(usage.input_tokens as u64) as u32;
                usage.output_tokens = usage_obj
                    .get("completion_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(usage.output_tokens as u64) as u32;
                let cached = usage_obj
                    .get("prompt_cache_hit_tokens")
                    .and_then(Value::as_u64)
                    .or_else(|| {
                        usage_obj
                            .get("prompt_tokens_details")
                            .and_then(|d| d.get("cached_tokens"))
                            .and_then(Value::as_u64)
                    })
                    .unwrap_or(0);
                if cached > 0 {
                    usage.cache_read_tokens = cached as u32;
                }
            }

            let Some(choice) = payload
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
            else {
                continue;
            };

            if let Some(delta) = choice.get("delta") {
                if let Some(reasoning) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                    && !reasoning.is_empty()
                {
                    yield ProviderChunk::ReasoningDelta(reasoning.to_owned());
                }
                if let Some(content) = delta.get("content").and_then(Value::as_str)
                    && !content.is_empty()
                {
                    yield ProviderChunk::TextDelta(content.to_owned());
                }
                if let Some(tc_deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in tc_deltas {
                        let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let entry = tool_accumulators.entry(idx).or_default();
                        if let Some(id) = tc.get("id").and_then(Value::as_str)
                            && !id.is_empty()
                        {
                            entry.id = id.to_owned();
                        }
                        if let Some(func) = tc.get("function") {
                            if let Some(name) = func.get("name").and_then(Value::as_str)
                                && !name.is_empty()
                            {
                                entry.name.push_str(name);
                            }
                            if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                                entry.arguments.push_str(args);
                            }
                        }
                    }
                }
            }
        }

        if !tool_accumulators.is_empty() {
            let calls = tool_accumulators
                .into_values()
                .filter(|acc| !acc.name.trim().is_empty())
                .map(|acc| CompletedToolCall {
                    id: if acc.id.is_empty() {
                        uuid::Uuid::new_v4().to_string()
                    } else {
                        acc.id
                    },
                    name: acc.name,
                    arguments_json: acc.arguments,
                })
                .collect::<Vec<_>>();
            if !calls.is_empty() {
                yield ProviderChunk::ToolCalls(calls);
            }
        }

        if has_usage {
            yield ProviderChunk::Usage(usage);
        }
    };

    Ok(output.boxed())
}

async fn send_request(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    body: &Value,
) -> Result<reqwest::Response, LocalLlmError> {
    let mut builder = client.post(url).json(body);
    if let Some(key) = api_key
        && !key.trim().is_empty()
    {
        builder = builder.bearer_auth(key.trim());
    }
    Compat::new(builder.send())
        .await
        .map_err(|err| LocalLlmError::ConnectionFailed {
            url: url.to_owned(),
            detail: err.to_string(),
        })
}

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

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 8_192;

#[derive(Default)]
struct AnthropicToolBlock {
    id: String,
    name: String,
    input_json: String,
}

pub fn build_payload(
    target: &ResolvedLlmTarget,
    system_prompt: &str,
    messages: &[LlmMessage],
    tools: &[ToolSpec],
) -> Value {
    let mut wire_messages: Vec<Value> = Vec::new();
    let mut idx = 0;
    while idx < messages.len() {
        match &messages[idx] {
            LlmMessage::User { parts } => {
                let blocks: Vec<Value> = parts
                    .iter()
                    .map(|part| match part {
                        UserPart::Text(text) => json!({ "type": "text", "text": text }),
                        UserPart::ImageBase64 { media_type, data } => json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": media_type,
                                "data": data,
                            }
                        }),
                    })
                    .collect();
                append_anthropic_role_blocks(&mut wire_messages, "user", blocks);
                idx += 1;
            }
            LlmMessage::Assistant {
                text, tool_calls, ..
            } => {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for tc in tool_calls {
                    let input: Value =
                        serde_json::from_str(&tc.arguments_json).unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": input,
                    }));
                }
                if !blocks.is_empty() {
                    append_anthropic_role_blocks(&mut wire_messages, "assistant", blocks);
                }
                idx += 1;
            }
            LlmMessage::ToolResult { .. } => {
                // Anthropic requires consecutive tool_result blocks grouped in a single user turn.
                let mut blocks = Vec::new();
                while let Some(LlmMessage::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                }) = messages.get(idx)
                {
                    let mut block = json!({
                        "type": "tool_result",
                        "tool_use_id": tool_call_id,
                        "content": content,
                    });
                    if *is_error {
                        block["is_error"] = Value::Bool(true);
                    }
                    blocks.push(block);
                    idx += 1;
                }
                append_anthropic_role_blocks(&mut wire_messages, "user", blocks);
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".to_owned(), Value::String(target.model_name.clone()));
    body.insert(
        "max_tokens".to_owned(),
        Value::Number(DEFAULT_MAX_TOKENS.into()),
    );
    body.insert("stream".to_owned(), Value::Bool(true));
    if !system_prompt.trim().is_empty() {
        body.insert("system".to_owned(), Value::String(system_prompt.to_owned()));
    }
    body.insert("messages".to_owned(), Value::Array(wire_messages));
    if !tools.is_empty() {
        let wire_tools: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        body.insert("tools".to_owned(), Value::Array(wire_tools));
    }
    Value::Object(body)
}

fn append_anthropic_role_blocks(
    wire_messages: &mut Vec<Value>,
    role: &str,
    mut new_blocks: Vec<Value>,
) {
    if let Some(last) = wire_messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        existing.append(&mut new_blocks);
        return;
    }
    wire_messages.push(json!({
        "role": role,
        "content": new_blocks,
    }));
}

pub async fn stream_messages(
    client: reqwest::Client,
    target: ResolvedLlmTarget,
    system_prompt: String,
    messages: Vec<LlmMessage>,
    tools: Vec<ToolSpec>,
) -> Result<ProviderStream, LocalLlmError> {
    let url = target.endpoint_url()?;
    let payload = build_payload(&target, &system_prompt, &messages, &tools);

    let mut builder = client
        .post(&url)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .json(&payload);
    if let Some(key) = target.api_key.as_deref()
        && !key.trim().is_empty()
    {
        builder = builder.header("x-api-key", key.trim());
    }

    let response =
        Compat::new(builder.send())
            .await
            .map_err(|err| LocalLlmError::ConnectionFailed {
                url: url.clone(),
                detail: err.to_string(),
            })?;

    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body_text = Compat::new(response.text()).await.unwrap_or_default();
        return Err(LocalLlmError::from_http_status(status, url, body_text));
    }

    let frames = parse_sse_frames(response.bytes_stream());
    let output = async_stream::try_stream! {
        futures::pin_mut!(frames);
        let mut tool_blocks: BTreeMap<usize, AnthropicToolBlock> = BTreeMap::new();
        let mut usage = TokenUsageSummary::default();
        let mut has_usage = false;

        while let Some(frame_res) = Compat::new(frames.next()).await {
            let frame = frame_res?;
            let data = frame.data.trim();
            if data.is_empty() {
                continue;
            }
            let payload: Value = match serde_json::from_str(data) {
                Ok(val) => val,
                Err(err) => {
                    log::debug!("Ignoring non-JSON Anthropic SSE frame: {err}");
                    continue;
                }
            };

            let event_type = payload
                .get("type")
                .and_then(Value::as_str)
                .or(frame.event.as_deref())
                .unwrap_or("");

            match event_type {
                "message_start" => {
                    if let Some(u) = payload.get("message").and_then(|m| m.get("usage")) {
                        has_usage = true;
                        usage.input_tokens = u
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        usage.cache_read_tokens = u
                            .get("cache_read_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        usage.cache_write_tokens = u
                            .get("cache_creation_input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                    }
                }
                "content_block_start" => {
                    let index = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(block) = payload.get("content_block")
                        && block.get("type").and_then(Value::as_str) == Some("tool_use")
                    {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        tool_blocks.insert(
                            index,
                            AnthropicToolBlock {
                                id,
                                name,
                                input_json: String::new(),
                            },
                        );
                    }
                }
                "content_block_delta" => {
                    let index = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(delta) = payload.get("delta") {
                        match delta.get("type").and_then(Value::as_str) {
                            Some("thinking_delta") => {
                                if let Some(thinking) =
                                    delta.get("thinking").and_then(Value::as_str)
                                    && !thinking.is_empty()
                                {
                                    yield ProviderChunk::ReasoningDelta(thinking.to_owned());
                                }
                            }
                            Some("text_delta") => {
                                if let Some(text) = delta.get("text").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    yield ProviderChunk::TextDelta(text.to_owned());
                                }
                            }
                            Some("input_json_delta") => {
                                if let Some(partial) =
                                    delta.get("partial_json").and_then(Value::as_str)
                                    && let Some(block) = tool_blocks.get_mut(&index)
                                {
                                    block.input_json.push_str(partial);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "message_delta" => {
                    if let Some(u) = payload.get("usage") {
                        has_usage = true;
                        usage.output_tokens = u
                            .get("output_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(usage.output_tokens as u64) as u32;
                    }
                }
                "error" => {
                    let msg = payload
                        .get("error")
                        .and_then(|e| e.get("message").and_then(Value::as_str))
                        .map(str::to_owned)
                        .unwrap_or_else(|| payload.to_string());
                    Err(LocalLlmError::StreamError(msg))?;
                }
                _ => {}
            }
        }

        if !tool_blocks.is_empty() {
            let calls = tool_blocks
                .into_values()
                .filter(|b| !b.name.trim().is_empty())
                .map(|b| CompletedToolCall {
                    id: if b.id.is_empty() {
                        uuid::Uuid::new_v4().to_string()
                    } else {
                        b.id
                    },
                    name: b.name,
                    arguments_json: if b.input_json.trim().is_empty() {
                        "{}".to_owned()
                    } else {
                        b.input_json
                    },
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

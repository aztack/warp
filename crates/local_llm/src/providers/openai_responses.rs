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
struct ResponsesToolItem {
    call_id: String,
    name: String,
    arguments: String,
}

pub fn build_payload(
    target: &ResolvedLlmTarget,
    system_prompt: &str,
    messages: &[LlmMessage],
    tools: &[ToolSpec],
) -> Value {
    let mut input_items: Vec<Value> = Vec::new();
    for msg in messages {
        match msg {
            LlmMessage::User { parts } => {
                let content: Vec<Value> = parts
                    .iter()
                    .map(|part| match part {
                        UserPart::Text(text) => json!({ "type": "input_text", "text": text }),
                        UserPart::ImageBase64 { media_type, data } => json!({
                            "type": "input_image",
                            "image_url": format!("data:{media_type};base64,{data}"),
                        }),
                    })
                    .collect();
                input_items.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": content,
                }));
            }
            LlmMessage::Assistant {
                text, tool_calls, ..
            } => {
                if !text.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": text }],
                    }));
                }
                for tc in tool_calls {
                    input_items.push(json!({
                        "type": "function_call",
                        "call_id": tc.id,
                        "name": tc.name,
                        "arguments": tc.arguments_json,
                    }));
                }
            }
            LlmMessage::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                input_items.push(json!({
                    "type": "function_call_output",
                    "call_id": tool_call_id,
                    "output": content,
                }));
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".to_owned(), Value::String(target.model_name.clone()));
    body.insert("stream".to_owned(), Value::Bool(true));
    if !system_prompt.trim().is_empty() {
        body.insert(
            "instructions".to_owned(),
            Value::String(system_prompt.to_owned()),
        );
    }
    body.insert("input".to_owned(), Value::Array(input_items));
    if !tools.is_empty() {
        let wire_tools: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                })
            })
            .collect();
        body.insert("tools".to_owned(), Value::Array(wire_tools));
    }
    Value::Object(body)
}

pub async fn stream_responses(
    client: reqwest::Client,
    target: ResolvedLlmTarget,
    system_prompt: String,
    messages: Vec<LlmMessage>,
    tools: Vec<ToolSpec>,
) -> Result<ProviderStream, LocalLlmError> {
    let url = target.endpoint_url()?;
    let payload = build_payload(&target, &system_prompt, &messages, &tools);

    let mut builder = client.post(&url).json(&payload);
    if let Some(key) = target.api_key.as_deref()
        && !key.trim().is_empty()
    {
        builder = builder.bearer_auth(key.trim());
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
        let mut tool_items: BTreeMap<usize, ResponsesToolItem> = BTreeMap::new();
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
                Err(_) => continue,
            };
            let event_type = payload
                .get("type")
                .and_then(Value::as_str)
                .or(frame.event.as_deref())
                .unwrap_or("");

            match event_type {
                "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                    if let Some(delta) = payload.get("delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        yield ProviderChunk::ReasoningDelta(delta.to_owned());
                    }
                }
                "response.output_text.delta" => {
                    if let Some(delta) = payload.get("delta").and_then(Value::as_str)
                        && !delta.is_empty()
                    {
                        yield ProviderChunk::TextDelta(delta.to_owned());
                    }
                }
                "response.output_item.added" => {
                    let idx = payload
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if let Some(item) = payload.get("item")
                        && item.get("type").and_then(Value::as_str) == Some("function_call")
                    {
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let arguments = item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        tool_items.insert(
                            idx,
                            ResponsesToolItem {
                                call_id,
                                name,
                                arguments,
                            },
                        );
                    }
                }
                "response.function_call_arguments.delta" => {
                    let idx = payload
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if let Some(delta) = payload.get("delta").and_then(Value::as_str) {
                        tool_items.entry(idx).or_default().arguments.push_str(delta);
                    }
                }
                "response.output_item.done" => {
                    let idx = payload
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if let Some(item) = payload.get("item")
                        && item.get("type").and_then(Value::as_str) == Some("function_call")
                    {
                        let entry = tool_items.entry(idx).or_default();
                        if entry.call_id.is_empty()
                            && let Some(id) = item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                        {
                            entry.call_id = id.to_owned();
                        }
                        if entry.name.is_empty()
                            && let Some(name) = item.get("name").and_then(Value::as_str)
                        {
                            entry.name = name.to_owned();
                        }
                        if entry.arguments.is_empty()
                            && let Some(args) = item.get("arguments").and_then(Value::as_str)
                        {
                            entry.arguments = args.to_owned();
                        }
                    }
                }
                "response.completed" => {
                    if let Some(u) = payload.get("response").and_then(|r| r.get("usage")) {
                        has_usage = true;
                        usage.input_tokens = u
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        usage.output_tokens = u
                            .get("output_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        usage.cache_read_tokens = u
                            .get("input_tokens_details")
                            .and_then(|d| d.get("cached_tokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                    }
                }
                "response.failed" | "error" => {
                    let msg = payload
                        .get("response")
                        .and_then(|r| r.get("error"))
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            payload
                                .get("error")
                                .and_then(|e| e.get("message"))
                                .and_then(Value::as_str)
                        })
                        .map(str::to_owned)
                        .unwrap_or_else(|| payload.to_string());
                    Err(LocalLlmError::StreamError(msg))?;
                }
                _ => {}
            }
        }

        if !tool_items.is_empty() {
            let calls = tool_items
                .into_values()
                .filter(|item| !item.name.trim().is_empty())
                .map(|item| CompletedToolCall {
                    id: if item.call_id.is_empty() {
                        uuid::Uuid::new_v4().to_string()
                    } else {
                        item.call_id
                    },
                    name: item.name,
                    arguments_json: if item.arguments.trim().is_empty() {
                        "{}".to_owned()
                    } else {
                        item.arguments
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

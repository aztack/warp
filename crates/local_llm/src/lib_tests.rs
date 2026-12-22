use ai::api_keys::{
    ApiKeys, CustomEndpoint, CustomEndpointModel, CustomEndpointSchema, is_loopback_endpoint_url,
    normalize_models_list_url, validate_custom_endpoint_url_for_mode,
};
use futures::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use warp_multi_agent_api as api;

use crate::context::{trim_messages_to_budget, truncate_tool_output};
use crate::error::LocalLlmError;
use crate::providers::openai_chat;
use crate::target::{ResolvedLlmTarget, normalize_endpoint_url, resolve_target};
use crate::tools::ToolRegistry;
use crate::translate_in::{LlmMessage, UserPart, prepare_turn};
use crate::{complete_single_shot, generate_multi_agent_output};

async fn spawn_mock_http_server(
    status_line: &'static str,
    content_type: &'static str,
    body: String,
) -> (String, tokio::sync::oneshot::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut req_buf = vec![0u8; 32 * 1024];
        let n = socket.read(&mut req_buf).await.unwrap_or(0);
        let raw_req = String::from_utf8_lossy(&req_buf[..n]).into_owned();
        let _ = tx.send(raw_req);
        let response = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
    });
    (format!("http://{addr}"), rx)
}

#[test]
fn endpoint_url_normalization_handles_all_relay_shapes() {
    assert_eq!(
        normalize_endpoint_url(
            "https://relay.example.com",
            CustomEndpointSchema::OpenaiChatCompletions
        )
        .unwrap(),
        "https://relay.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_endpoint_url(
            "https://relay.example.com/v1/",
            CustomEndpointSchema::OpenaiChatCompletions
        )
        .unwrap(),
        "https://relay.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_endpoint_url(
            "https://relay.example.com/v1/chat/completions",
            CustomEndpointSchema::OpenaiChatCompletions
        )
        .unwrap(),
        "https://relay.example.com/v1/chat/completions"
    );
    assert_eq!(
        normalize_endpoint_url(
            "https://relay.example.com",
            CustomEndpointSchema::AnthropicMessages
        )
        .unwrap(),
        "https://relay.example.com/v1/messages"
    );
    assert_eq!(
        normalize_endpoint_url(
            "https://relay.example.com/v1",
            CustomEndpointSchema::OpenaiResponses
        )
        .unwrap(),
        "https://relay.example.com/v1/responses"
    );
    assert_eq!(
        normalize_models_list_url("https://relay.example.com/v1/chat/completions").as_deref(),
        Some("https://relay.example.com/v1/models")
    );
    assert_eq!(
        normalize_models_list_url("http://localhost:11434").as_deref(),
        Some("http://localhost:11434/v1/models")
    );
}

#[test]
fn mode_aware_url_validation_and_loopback_detection() {
    assert!(validate_custom_endpoint_url_for_mode("http://localhost:11434/v1", true).is_ok());
    assert!(validate_custom_endpoint_url_for_mode("http://192.168.1.50:8000/v1", true).is_ok());
    assert!(validate_custom_endpoint_url_for_mode("http://localhost:11434/v1", false).is_err());
    assert!(validate_custom_endpoint_url_for_mode("http://192.168.1.50:8000/v1", false).is_err());
    assert!(validate_custom_endpoint_url_for_mode("https://api.deepseek.com/v1", false).is_ok());
    assert!(is_loopback_endpoint_url("http://localhost:11434/v1"));
    assert!(is_loopback_endpoint_url("http://127.0.0.1:1234/v1"));
    assert!(!is_loopback_endpoint_url("https://api.deepseek.com/v1"));
}

#[test]
fn target_resolution_prioritizes_deepseek_relays_local_gateways_and_routers() {
    let keys = ApiKeys {
        deepseek: Some("sk-ds".to_owned()),
        ..Default::default()
    };
    let endpoints = vec![CustomEndpoint {
        name: "Ollama".to_owned(),
        url: "http://localhost:11434/v1".to_owned(),
        api_key: String::new(),
        schema: CustomEndpointSchema::OpenaiChatCompletions,
        models: vec![CustomEndpointModel {
            name: "qwen2.5-coder:32b".to_owned(),
            alias: Some("Qwen Local".to_owned()),
            config_key: "cfg-ollama-1".to_owned(),
            context_window: Some(32_768),
            vision_supported: Some(false),
        }],
    }];

    let ds = resolve_target("deepseek-reasoner", &keys, &endpoints, None, None, "hi").unwrap();
    assert_eq!(ds.model_name, "deepseek-reasoner");
    assert!(ds.preserve_same_turn_reasoning);
    assert_eq!(ds.api_key.as_deref(), Some("sk-ds"));

    let local = resolve_target("cfg-ollama-1", &keys, &endpoints, None, None, "hi").unwrap();
    assert_eq!(local.model_name, "qwen2.5-coder:32b");
    assert_eq!(local.api_key, None);
    assert_eq!(local.context_window_limit, 32_768);

    let routers = api::request::settings::CustomModelRouters {
        routers: vec![
            api::request::settings::custom_model_routers::CustomModelRouter {
                config_key: "custom-router:local:smart".to_owned(),
                name: "Smart".to_owned(),
                router: Some(
                    api::request::settings::custom_model_routers::custom_model_router::Router::Complexity(
                        api::request::settings::custom_model_routers::ComplexityBasedRouter {
                            default: "deepseek-chat".to_owned(),
                            easy: "cfg-ollama-1".to_owned(),
                            medium: "deepseek-chat".to_owned(),
                            hard: "deepseek-reasoner".to_owned(),
                        },
                    ),
                ),
            },
        ],
    };
    let easy = resolve_target(
        "custom-router:local:smart",
        &keys,
        &endpoints,
        None,
        Some(&routers),
        "ls files",
    )
    .unwrap();
    assert_eq!(easy.model_name, "qwen2.5-coder:32b");
    let hard = resolve_target(
        "custom-router:local:smart",
        &keys,
        &endpoints,
        None,
        Some(&routers),
        "Please refactor the architecture and fix the concurrency deadlock",
    )
    .unwrap();
    assert_eq!(hard.model_name, "deepseek-reasoner");
}

#[test]
fn deepseek_reasoner_preserves_same_turn_reasoning_and_strips_old_turns() {
    let request = api::Request {
        task_context: Some(api::request::TaskContext {
            tasks: vec![api::Task {
                id: "task-1".to_owned(),
                messages: vec![
                    api::Message {
                        id: "m1".to_owned(),
                        message: Some(api::message::Message::UserQuery(api::message::UserQuery {
                            query: "First question".to_owned(),
                            ..Default::default()
                        })),
                        ..Default::default()
                    },
                    api::Message {
                        id: "m2".to_owned(),
                        message: Some(api::message::Message::AgentReasoning(
                            api::message::AgentReasoning {
                                reasoning: "Old reasoning that should be stripped".to_owned(),
                                finished_duration: None,
                            },
                        )),
                        ..Default::default()
                    },
                    api::Message {
                        id: "m3".to_owned(),
                        message: Some(api::message::Message::AgentOutput(
                            api::message::AgentOutput {
                                text: "First answer".to_owned(),
                            },
                        )),
                        ..Default::default()
                    },
                    api::Message {
                        id: "m4".to_owned(),
                        message: Some(api::message::Message::UserQuery(api::message::UserQuery {
                            query: "Run ls".to_owned(),
                            ..Default::default()
                        })),
                        ..Default::default()
                    },
                    api::Message {
                        id: "m5".to_owned(),
                        message: Some(api::message::Message::AgentReasoning(
                            api::message::AgentReasoning {
                                reasoning: "Active turn reasoning MUST survive".to_owned(),
                                finished_duration: None,
                            },
                        )),
                        ..Default::default()
                    },
                    api::Message {
                        id: "m6".to_owned(),
                        message: Some(api::message::Message::ToolCall(api::message::ToolCall {
                            tool_call_id: "call_1".to_owned(),
                            tool: Some(api::message::tool_call::Tool::RunShellCommand(
                                api::message::tool_call::RunShellCommand {
                                    command: "ls".to_owned(),
                                    is_read_only: true,
                                    ..Default::default()
                                },
                            )),
                        })),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
        }),
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::UserInputs(
                api::request::input::UserInputs {
                    inputs: vec![api::request::input::user_inputs::UserInput {
                        input: Some(
                            api::request::input::user_inputs::user_input::Input::ToolCallResult(
                                api::request::input::ToolCallResult {
                                    tool_call_id: "call_1".to_owned(),
                                    result: Some(
                                        api::request::input::tool_call_result::Result::RunShellCommand(
                                            api::RunShellCommandResult {
                                                command: "ls".to_owned(),
                                                result: Some(
                                                    api::run_shell_command_result::Result::CommandFinished(
                                                        api::ShellCommandFinished {
                                                            output: "Cargo.toml\nsrc".to_owned(),
                                                            exit_code: 0,
                                                            ..Default::default()
                                                        },
                                                    ),
                                                ),
                                                ..Default::default()
                                            },
                                        ),
                                    ),
                                },
                            ),
                        ),
                    }],
                },
            )),
            ..Default::default()
        }),
        ..Default::default()
    };

    let prepared = prepare_turn(&request, 65_536, true);
    let target = ResolvedLlmTarget {
        model_id: "deepseek-reasoner".to_owned(),
        model_name: "deepseek-reasoner".to_owned(),
        display_name: "DeepSeek Reasoner".to_owned(),
        base_url: "https://api.deepseek.com".to_owned(),
        api_key: Some("sk-test".to_owned()),
        schema: CustomEndpointSchema::OpenaiChatCompletions,
        context_window_limit: 65_536,
        preserve_same_turn_reasoning: true,
    };
    let payload = openai_chat::build_payload(
        &target,
        &prepared.system_prompt,
        &prepared.messages,
        prepared.registry.specs(),
        true,
    );
    let msgs = payload["messages"].as_array().unwrap();
    assert!(msgs[2].get("reasoning_content").is_none());
    assert_eq!(
        msgs[4]["reasoning_content"].as_str(),
        Some("Active turn reasoning MUST survive")
    );
}

#[test]
fn tool_registry_projects_mcp_and_parses_local_tools() {
    let mcp = api::request::McpContext {
        servers: vec![api::request::mcp_context::McpServer {
            name: "GitHub Server".to_owned(),
            id: "srv-uuid-1".to_owned(),
            tools: vec![api::request::mcp_context::McpTool {
                name: "list_issues".to_owned(),
                description: "List repo issues".to_owned(),
                input_schema: None,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let registry = ToolRegistry::build(&[], Some(&mcp));
    let mcp_call = registry
        .parse_tool_call(
            "c1".to_owned(),
            "mcp__github_server__list_issues",
            r#"{"state":"open"}"#,
        )
        .unwrap();
    match mcp_call.tool {
        Some(api::message::tool_call::Tool::CallMcpTool(call)) => {
            assert_eq!(call.server_id, "srv-uuid-1");
            assert_eq!(call.name, "list_issues");
            assert!(call.args.unwrap().fields.contains_key("state"));
        }
        other => panic!("unexpected tool: {other:?}"),
    }

    let diff_call = registry
        .parse_tool_call(
            "c2".to_owned(),
            "apply_file_diffs",
            r#"{"summary":"Fix typo","diffs":[{"file_path":"a.rs","search":"foo","replace":"bar"}]}"#,
        )
        .unwrap();
    assert!(matches!(
        diff_call.tool,
        Some(api::message::tool_call::Tool::ApplyFileDiffs(_))
    ));
    assert!(
        registry
            .parse_tool_call("c3".to_owned(), "run_shell_command", "{bad json")
            .is_err()
    );
}

#[test]
fn context_truncation_and_window_trimming_preserve_latest_turn() {
    let huge = "a".repeat(50_000);
    let truncated = truncate_tool_output(&huge, 1_000);
    assert!(truncated.contains("truncated"));
    assert!(truncated.len() < 1_200);

    let mut msgs = vec![
        LlmMessage::User {
            parts: vec![UserPart::Text("old turn".to_owned())],
        },
        LlmMessage::ToolResult {
            tool_call_id: "old".to_owned(),
            content: "x".repeat(20_000),
            is_error: false,
        },
        LlmMessage::User {
            parts: vec![UserPart::Text("latest turn".to_owned())],
        },
    ];
    trim_messages_to_budget("sys", &mut msgs, 2_000);
    assert!(matches!(
        msgs.last(),
        Some(LlmMessage::User { parts }) if matches!(parts.first(), Some(UserPart::Text(t)) if t == "latest turn")
    ));
}

#[tokio::test]
async fn end_to_end_openai_chat_streaming_with_reasoning_tool_call_and_keyless_local_gateway() {
    let sse_body = [
        r#"data: {"choices":[{"delta":{"reasoning_content":"Checking files..."}}]}"#,
        "",
        r#"data: {"choices":[{"delta":{"content":"Let me inspect Cargo.toml."}}]}"#,
        "",
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_abc","type":"function","function":{"name":"read_files","arguments":"{\"files\":[{\"name\":\"Cargo.toml\"}]}"}}]}}]}"#,
        "",
        r#"data: {"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":35,"prompt_cache_hit_tokens":20}}"#,
        "",
        "data: [DONE]",
        "",
    ]
    .join("\n");
    let (base_url, req_rx) = spawn_mock_http_server("200 OK", "text/event-stream", sse_body).await;

    let target = ResolvedLlmTarget {
        model_id: "local-ollama-1".to_owned(),
        model_name: "qwen2.5-coder".to_owned(),
        display_name: "Qwen Local".to_owned(),
        base_url,
        api_key: None,
        schema: CustomEndpointSchema::OpenaiChatCompletions,
        context_window_limit: 32_768,
        preserve_same_turn_reasoning: true,
    };
    let request = api::Request {
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::UserInputs(
                api::request::input::UserInputs {
                    inputs: vec![api::request::input::user_inputs::UserInput {
                        input: Some(
                            api::request::input::user_inputs::user_input::Input::UserQuery(
                                api::request::input::UserQuery {
                                    query: "Inspect Cargo.toml".to_owned(),
                                    ..Default::default()
                                },
                            ),
                        ),
                    }],
                },
            )),
            ..Default::default()
        }),
        ..Default::default()
    };

    let mut stream = generate_multi_agent_output(&request, target).await.unwrap();
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.unwrap());
    }

    let raw_req = req_rx.await.unwrap();
    assert!(raw_req.starts_with("POST /v1/chat/completions HTTP/1.1"));
    assert!(
        !raw_req.to_ascii_lowercase().contains("authorization:"),
        "keyless local gateway must omit Authorization header"
    );

    assert!(matches!(
        events.first().and_then(|e| e.r#type.as_ref()),
        Some(api::response_event::Type::Init(_))
    ));
    let Some(api::response_event::Type::Finished(finished)) =
        events.last().and_then(|e| e.r#type.as_ref())
    else {
        panic!("expected StreamFinished at end");
    };
    assert_eq!(finished.token_usage.len(), 1);
    assert_eq!(finished.token_usage[0].total_input, 120);
    assert_eq!(finished.token_usage[0].output, 35);
    assert_eq!(finished.token_usage[0].input_cache_read, 20);
}

#[tokio::test]
async fn end_to_end_anthropic_messages_streaming_and_http_error_classification() {
    let sse_body = [
        "event: message_start",
        r#"data: {"type":"message_start","message":{"usage":{"input_tokens":80,"cache_read_input_tokens":10}}}"#,
        "",
        "event: content_block_delta",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Planning..."}}"#,
        "",
        "event: content_block_delta",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Done!"}}"#,
        "",
        "event: message_delta",
        r#"data: {"type":"message_delta","usage":{"output_tokens":14}}"#,
        "",
        "event: message_stop",
        r#"data: {"type":"message_stop"}"#,
        "",
    ]
    .join("\n");
    let (base_url, req_rx) = spawn_mock_http_server("200 OK", "text/event-stream", sse_body).await;
    let target = ResolvedLlmTarget {
        model_id: "claude-sonnet-4-5".to_owned(),
        model_name: "claude-sonnet-4-5".to_owned(),
        display_name: "Claude Sonnet 4.5".to_owned(),
        base_url,
        api_key: Some("sk-ant-test".to_owned()),
        schema: CustomEndpointSchema::AnthropicMessages,
        context_window_limit: 200_000,
        preserve_same_turn_reasoning: false,
    };
    let text = complete_single_shot(target, "sys".to_owned(), "hello".to_owned())
        .await
        .unwrap();
    assert_eq!(text, "Done!");
    let raw_req = req_rx.await.unwrap();
    assert!(raw_req.starts_with("POST /v1/messages HTTP/1.1"));
    assert!(
        raw_req
            .to_ascii_lowercase()
            .contains("x-api-key: sk-ant-test")
    );

    let (err_url, _) = spawn_mock_http_server(
        "401 Unauthorized",
        "application/json",
        r#"{"error":{"message":"invalid api key"}}"#.to_owned(),
    )
    .await;
    let bad_target = ResolvedLlmTarget {
        model_id: "deepseek-chat".to_owned(),
        model_name: "deepseek-chat".to_owned(),
        display_name: "DeepSeek Chat".to_owned(),
        base_url: err_url,
        api_key: Some("sk-bad".to_owned()),
        schema: CustomEndpointSchema::OpenaiChatCompletions,
        context_window_limit: 65_536,
        preserve_same_turn_reasoning: false,
    };
    let err = complete_single_shot(bad_target, "sys".to_owned(), "hi".to_owned())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LocalLlmError::AuthenticationFailed { status: 401, .. }
    ));
}

#[tokio::test]
async fn end_to_end_openai_responses_streaming() {
    let sse_body = [
        r#"data: {"type":"response.reasoning_summary_text.delta","delta":"Thinking..."}"#,
        "",
        r#"data: {"type":"response.output_text.delta","delta":"Hello from Responses!"}"#,
        "",
        r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":50,"output_tokens":12}}}"#,
        "",
    ]
    .join("\n");
    let (base_url, req_rx) = spawn_mock_http_server("200 OK", "text/event-stream", sse_body).await;
    let target = ResolvedLlmTarget {
        model_id: "gpt-5".to_owned(),
        model_name: "gpt-5".to_owned(),
        display_name: "GPT-5".to_owned(),
        base_url,
        api_key: Some("sk-resp".to_owned()),
        schema: CustomEndpointSchema::OpenaiResponses,
        context_window_limit: 128_000,
        preserve_same_turn_reasoning: false,
    };
    let text = complete_single_shot(target, "sys".to_owned(), "hi".to_owned())
        .await
        .unwrap();
    assert_eq!(text, "Hello from Responses!");
    let raw_req = req_rx.await.unwrap();
    assert!(raw_req.starts_with("POST /v1/responses HTTP/1.1"));
    assert!(
        raw_req
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-resp")
    );
}

#[tokio::test]
async fn stream_cancellation_aborts_stalled_upstream_and_malformed_tool_args_emit_fallback() {
    let sse_body = [
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_bad","type":"function","function":{"name":"run_shell_command","arguments":"{not valid json"}}]}}]}"#,
        "",
        "data: [DONE]",
        "",
    ]
    .join("\n");
    let (base_url, _) = spawn_mock_http_server("200 OK", "text/event-stream", sse_body).await;
    let target = ResolvedLlmTarget {
        model_id: "deepseek-chat".to_owned(),
        model_name: "deepseek-chat".to_owned(),
        display_name: "DeepSeek Chat".to_owned(),
        base_url,
        api_key: Some("sk-test".to_owned()),
        schema: CustomEndpointSchema::OpenaiChatCompletions,
        context_window_limit: 65_536,
        preserve_same_turn_reasoning: false,
    };
    let request = api::Request::default();
    let mut stream = generate_multi_agent_output(&request, target).await.unwrap();
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.unwrap());
    }
    let has_fallback_text = events.iter().any(|ev| {
        matches!(
            ev.r#type.as_ref(),
            Some(api::response_event::Type::ClientActions(actions))
                if actions.actions.iter().any(|a| matches!(
                    a.action.as_ref(),
                    Some(api::client_action::Action::AddMessagesToTask(add))
                        if add.messages.iter().any(|m| matches!(
                            m.message.as_ref(),
                            Some(api::message::Message::AgentOutput(out))
                                if out.text.contains("Local LLM tool call error")
                        ))
                ))
        )
    });
    assert!(has_fallback_text);

    // Verify cancellation interrupts a hanging SSE stream promptly.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut req_buf = vec![0u8; 8192];
        let _ = socket.read(&mut req_buf).await;
        let _ = socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
            .await;
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    });
    let hanging_target = ResolvedLlmTarget {
        model_id: "local".to_owned(),
        model_name: "local".to_owned(),
        display_name: "Local".to_owned(),
        base_url: format!("http://{addr}"),
        api_key: None,
        schema: CustomEndpointSchema::OpenaiChatCompletions,
        context_window_limit: 8_192,
        preserve_same_turn_reasoning: false,
    };
    let stream = generate_multi_agent_output(&request, hanging_target)
        .await
        .unwrap();
    let (cancel_tx, cancel_rx) = futures::channel::oneshot::channel::<()>();
    let mut cancellable = stream.take_until(cancel_rx);
    let first = cancellable.next().await.unwrap().unwrap();
    assert!(matches!(
        first.r#type,
        Some(api::response_event::Type::Init(_))
    ));
    let _ = cancel_tx.send(());
    let next_after_cancel =
        tokio::time::timeout(std::time::Duration::from_secs(2), cancellable.next())
            .await
            .expect("cancellation must complete promptly");
    assert!(next_after_cancel.is_none());
}

use prost_types::FieldMask;
use warp_multi_agent_api as api;

use crate::tools::ToolRegistry;

const AGENT_OUTPUT_TEXT_PATH: &str = "agent_output.text";
const AGENT_REASONING_TEXT_PATH: &str = "agent_reasoning.reasoning";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TokenUsageSummary {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_read_tokens: u32,
    pub cache_write_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenKind {
    Reasoning,
    Output,
}

struct OpenStreamMessage {
    kind: OpenKind,
    message_id: String,
}

/// Translates streamed LLM deltas into Warp `ResponseEvent` messages matching
/// `AIConversation::apply_client_action` invariants.
pub struct ResponseEventTranslator {
    conversation_id: String,
    request_id: String,
    run_id: String,
    task_id: String,
    model_id: String,
    model_display_name: String,
    open_message: Option<OpenStreamMessage>,
}

impl ResponseEventTranslator {
    pub fn new(
        existing_conversation_id: Option<&str>,
        task_id: String,
        model_id: String,
        model_display_name: String,
    ) -> Self {
        let conversation_id = existing_conversation_id
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        Self {
            conversation_id,
            request_id: uuid::Uuid::new_v4().to_string(),
            run_id: uuid::Uuid::new_v4().to_string(),
            task_id,
            model_id,
            model_display_name,
            open_message: None,
        }
    }

    pub fn init_event(&self) -> api::ResponseEvent {
        api::ResponseEvent {
            r#type: Some(api::response_event::Type::Init(
                api::response_event::StreamInit {
                    conversation_id: self.conversation_id.clone(),
                    request_id: self.request_id.clone(),
                    run_id: self.run_id.clone(),
                },
            )),
        }
    }

    pub fn preamble_event(
        &self,
        is_new_task: bool,
        echoed_inputs: Vec<api::message::Message>,
    ) -> api::ResponseEvent {
        let mut actions = Vec::new();
        if is_new_task {
            actions.push(api::ClientAction {
                action: Some(api::client_action::Action::CreateTask(
                    api::client_action::CreateTask {
                        task: Some(api::Task {
                            id: self.task_id.clone(),
                            ..Default::default()
                        }),
                    },
                )),
            });
        }

        let mut initial_messages: Vec<api::Message> = echoed_inputs
            .into_iter()
            .map(|msg| self.new_message(msg))
            .collect();
        initial_messages.push(self.new_message(api::message::Message::ModelUsed(
            api::message::ModelUsed {
                model_id: self.model_id.clone(),
                model_display_name: self.model_display_name.clone(),
                is_fallback: false,
                prompt_cache_expires_at: None,
            },
        )));

        actions.push(self.add_messages_action(initial_messages));
        wrap_actions(actions)
    }

    pub fn on_reasoning_delta(&mut self, delta: &str) -> Option<api::ResponseEvent> {
        if delta.is_empty() {
            return None;
        }
        Some(self.stream_chunk(OpenKind::Reasoning, delta))
    }

    pub fn on_text_delta(&mut self, delta: &str) -> Option<api::ResponseEvent> {
        if delta.is_empty() {
            return None;
        }
        Some(self.stream_chunk(OpenKind::Output, delta))
    }

    pub fn on_tool_calls(
        &mut self,
        calls: Vec<CompletedToolCall>,
        registry: &ToolRegistry,
    ) -> Option<api::ResponseEvent> {
        if calls.is_empty() {
            return None;
        }
        self.open_message = None;
        let mut messages = Vec::new();
        for call in calls {
            let call_id = if call.id.trim().is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                call.id
            };
            match registry.parse_tool_call(call_id, &call.name, &call.arguments_json) {
                Ok(tool_call) => {
                    messages.push(self.new_message(api::message::Message::ToolCall(tool_call)));
                }
                Err(err) => {
                    log::warn!("Skipping malformed local LLM tool call: {err}");
                    messages.push(self.new_message(api::message::Message::AgentOutput(
                        api::message::AgentOutput {
                            text: format!("\n[Local LLM tool call error: {err}]\n"),
                        },
                    )));
                }
            }
        }
        if messages.is_empty() {
            None
        } else {
            Some(wrap_actions(vec![self.add_messages_action(messages)]))
        }
    }

    pub fn finished_event(&mut self, usage: TokenUsageSummary) -> api::ResponseEvent {
        self.open_message = None;
        let token_usage = if usage.input_tokens > 0 || usage.output_tokens > 0 {
            vec![api::response_event::stream_finished::TokenUsage {
                model_id: self.model_id.clone(),
                total_input: usage.input_tokens,
                output: usage.output_tokens,
                input_cache_read: usage.cache_read_tokens,
                input_cache_write: usage.cache_write_tokens,
                cost_in_cents: 0.0,
            }]
        } else {
            Vec::new()
        };
        api::ResponseEvent {
            r#type: Some(api::response_event::Type::Finished(
                api::response_event::StreamFinished {
                    reason: Some(api::response_event::stream_finished::Reason::Done(
                        api::response_event::stream_finished::Done {},
                    )),
                    token_usage,
                    ..Default::default()
                },
            )),
        }
    }

    fn stream_chunk(&mut self, kind: OpenKind, delta: &str) -> api::ResponseEvent {
        let payload = match kind {
            OpenKind::Reasoning => {
                api::message::Message::AgentReasoning(api::message::AgentReasoning {
                    reasoning: delta.to_owned(),
                    finished_duration: None,
                })
            }
            OpenKind::Output => api::message::Message::AgentOutput(api::message::AgentOutput {
                text: delta.to_owned(),
            }),
        };

        if let Some(open) = &self.open_message
            && open.kind == kind
        {
            let path = match kind {
                OpenKind::Reasoning => AGENT_REASONING_TEXT_PATH,
                OpenKind::Output => AGENT_OUTPUT_TEXT_PATH,
            };
            return wrap_actions(vec![api::ClientAction {
                action: Some(api::client_action::Action::AppendToMessageContent(
                    api::client_action::AppendToMessageContent {
                        task_id: self.task_id.clone(),
                        message: Some(api::Message {
                            id: open.message_id.clone(),
                            task_id: self.task_id.clone(),
                            request_id: self.request_id.clone(),
                            message: Some(payload),
                            ..Default::default()
                        }),
                        mask: Some(FieldMask {
                            paths: vec![path.to_owned()],
                        }),
                    },
                )),
            }]);
        }

        let msg = self.new_message(payload);
        self.open_message = Some(OpenStreamMessage {
            kind,
            message_id: msg.id.clone(),
        });
        wrap_actions(vec![self.add_messages_action(vec![msg])])
    }

    fn new_message(&self, message: api::message::Message) -> api::Message {
        api::Message {
            id: uuid::Uuid::new_v4().to_string(),
            task_id: self.task_id.clone(),
            request_id: self.request_id.clone(),
            message: Some(message),
            ..Default::default()
        }
    }

    fn add_messages_action(&self, messages: Vec<api::Message>) -> api::ClientAction {
        api::ClientAction {
            action: Some(api::client_action::Action::AddMessagesToTask(
                api::client_action::AddMessagesToTask {
                    task_id: self.task_id.clone(),
                    messages,
                },
            )),
        }
    }
}

fn wrap_actions(actions: Vec<api::ClientAction>) -> api::ResponseEvent {
    api::ResponseEvent {
        r#type: Some(api::response_event::Type::ClientActions(
            api::response_event::ClientActions { actions },
        )),
    }
}

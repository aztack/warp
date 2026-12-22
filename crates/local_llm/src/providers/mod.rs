pub mod anthropic;
pub mod openai_chat;
pub mod openai_responses;
pub mod sse;

use futures::stream::BoxStream;

use crate::error::LocalLlmError;
use crate::translate_out::{CompletedToolCall, TokenUsageSummary};

/// Protocol-neutral streamed chunk emitted by any direct-LLM provider adapter.
#[derive(Debug, Clone)]
pub enum ProviderChunk {
    ReasoningDelta(String),
    TextDelta(String),
    ToolCalls(Vec<CompletedToolCall>),
    Usage(TokenUsageSummary),
}

pub type ProviderStream = BoxStream<'static, Result<ProviderChunk, LocalLlmError>>;

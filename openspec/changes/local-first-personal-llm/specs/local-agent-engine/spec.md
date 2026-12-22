## ADDED Requirements

### Requirement: Direct-LLM Agent Mode dispatch in local-only mode
When `ChannelState::is_local_only()` is `true`, `app/src/ai/agent/api/impl.rs::generate_multi_agent_output` MUST dispatch Agent Mode requests to the built-in `crates/local_llm` engine rather than `warp_multi_agent_client`.

#### Scenario: Submitting an Agent Mode query in GUI or TUI
- **WHEN** the user submits an Agent Mode query with a configured personal model in `LocalOnly` mode
- **THEN** `generate_multi_agent_output` resolves the active `LLMId` to its local `ResolvedLlmTarget` (DeepSeek, third-party relay, or local gateway)
- **AND** executes the streaming inference request directly from the client without calling `app.warp.dev/ai/multi-agent`

### Requirement: Multi-protocol SSE streaming adapters
`crates/local_llm` MUST support streaming inference over `OpenaiChatCompletions` (P0), `AnthropicMessages` (P0), and `OpenaiResponses` (P1) using workspace HTTP/SSE primitives, parsing reasoning chunks, assistant text chunks, tool call deltas, and token usage.

#### Scenario: Streaming response from DeepSeek or OpenAI-compatible relay
- **WHEN** the engine sends a turn using `OpenaiChatCompletions` with `stream: true`
- **THEN** `delta.reasoning_content` chunks stream as `AgentReasoning`, `delta.content` chunks stream as `AgentOutput`, and incremental `delta.tool_calls` assemble into typed tool calls upon completion

#### Scenario: Streaming response from Anthropic Messages relay or direct Anthropic API
- **WHEN** the engine sends a turn using `AnthropicMessages` with `stream: true`
- **THEN** `thinking`, `text`, and `tool_use` content blocks stream into corresponding `AgentReasoning`, `AgentOutput`, and `ToolCall` messages, with `usage` mapped to `StreamFinished.token_usage`

#### Scenario: Preserving DeepSeek reasoning_content across same-turn tool loops
- **WHEN** a `deepseek-reasoner` turn emits tool calls and the client sends back `ToolCallResult` inputs within the same user turn
- **THEN** `translate_in` attaches the prior assistant turn's `reasoning_content` to the corresponding assistant tool-call message in the follow-up request
- **AND** omits `reasoning_content` from older completed user turns to avoid bloated context

### Requirement: Warp ResponseEvent protocol contract
`crates/local_llm` MUST emit valid `warp_multi_agent_api::ResponseEvent` sequences compatible with `BlocklistAIController` and `AIConversation::apply_client_action`, including input echoing, streaming appends, cancellation, and stream completion.

#### Scenario: First turn of a new local Agent conversation
- **WHEN** `request.task_context.tasks` is empty and the user sends a prompt
- **THEN** the stream emits `ResponseEvent::Init(StreamInit)` with a locally generated `conversation_id` and `request_id`
- **AND** emits `CreateTask`, echoed `AddMessagesToTask(UserQuery)`, `ModelUsed`, streamed `AddMessagesToTask`/`AppendToMessageContent` deltas, and finally `ResponseEvent::Finished(StreamFinished { reason: Done, .. })`

#### Scenario: Follow-up turn carrying local tool execution results
- **WHEN** the client submits a follow-up request with `tasks` history and `ToolCallResult` inputs
- **THEN** the stream reuses the existing `conversation_id` and active `task_id`, echoes the `ToolCallResult` messages via `AddMessagesToTask`, and streams the model's next reasoning, text, or tool call actions

#### Scenario: Cancelling an in-flight local LLM stream
- **WHEN** the user triggers Stop and `cancellation_rx` resolves during an active SSE response
- **THEN** the engine immediately aborts the upstream HTTP stream and terminates the `ResponseStream` cleanly without leaking tasks or emitting post-cancel actions

### Requirement: Native local tool schema projection and cloud tool exclusion
In `LocalOnly` mode, the engine MUST project JSON Schemas for Warp's pure-local client tool executors and MUST exclude cloud-dependent tools from `supported_tools` and LLM tool declarations.

#### Scenario: Core local coding and terminal tool loop
- **WHEN** the model invokes `run_shell_command`, `write_to_long_running_shell_command`, `read_shell_command_output`, `read_files`, `apply_file_diffs` (via `diffs` search/replace, `new_files`, or `deleted_files`), `grep`, `file_glob_v2`, `read_skill`, or `ask_user_question`
- **THEN** `crates/local_llm` translates the arguments into the matching `warp_multi_agent_api::message::ToolCall` proto
- **AND** Warp's existing `BlocklistAIController` permission, diff preview, and execution pipeline executes the tool locally and feeds the result back on the next turn

#### Scenario: Local MCP server tool invocation
- **WHEN** `request.mcp_context` includes active local MCP server tools or resources
- **THEN** the engine exposes those tools to the model with collision-safe names and maps tool calls back to `CallMcpTool` / `ReadMcpResource` with the exact `server_id` and original tool name

#### Scenario: Cloud-only tools excluded in local-only mode
- **WHEN** `get_supported_tools` builds the tool list while `ChannelState::is_local_only()` is `true`
- **THEN** `SearchCodebase`, `UploadFileArtifact`, and cloud orchestration tools (`RunAgents`, `SendMessageToAgent`, `WaitForEvents`) are omitted so the model uses local `Grep`, `FileGlobV2`, and `ReadFiles` instead

### Requirement: Context window protection and actionable error reporting
`crates/local_llm` MUST protect upstream requests against oversized tool outputs and context window overflows, and MUST translate provider HTTP/network/schema errors into clear local `AIApiError` diagnostics.

#### Scenario: Truncating oversized tool output before LLM serialization
- **WHEN** a `RunShellCommand` or `ReadFiles` result exceeds the per-tool-output size budget
- **THEN** `crates/local_llm` truncates the middle of the payload with an explicit head+tail truncation marker before sending the request to the LLM

#### Scenario: Trimming older history when approaching context_window_limit
- **WHEN** estimated request tokens exceed the configured model `context_window_limit`
- **THEN** the engine compacts older tool outputs first and trims earliest completed exchanges while preserving the system prompt, latest user query, and active tool-call chain

#### Scenario: Surfacing provider authentication, endpoint, or local gateway failures
- **WHEN** the upstream endpoint returns HTTP 401/403, HTTP 404, HTTP 429, malformed SSE/tool JSON, or TCP connection refused on a local gateway
- **THEN** the stream emits an `AIApiError` describing the concrete provider cause (such as invalid API key, normalized URL/model mismatch, rate limit, or local gateway unreachable) without displaying Warp cloud credit or login prompts


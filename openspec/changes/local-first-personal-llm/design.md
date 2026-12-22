## Context

Warp's open-source client repository (`app/` and `crates/`) powers both the desktop GUI (`warp-oss`) and the headless TUI (`warp-tui`). Codebase inspection reveals three architectural boundaries that make local-first detachment clean:

1. **The client already owns the complete local execution loop**: `app/src/ai/blocklist/action_model/execute/` executes Shell commands (including long-running PTY read/write), file reads, file diff edits (supporting `StrReplaceEdit`, `new_files`, `deleted_files`, and `V4AEdit`), Ripgrep search, file globs, local MCP tool/resource calls, Skills reading, and `AskUserQuestion`. Local settings (`settings.toml`), local workflows (`~/.warp/workflows` and `.warp/workflows`), SQLite persistence (`crates/persistence/`), and the ONNX/heuristic input classifier (`crates/input_classifier/`) all work locally without a server.
2. **Agent Mode has a single server choke-point**: `app/src/ai/blocklist/controller.rs::send_request_input` passes the full active conversation history (`conversation.compute_active_tasks() -> Vec<warp_multi_agent_api::Task>`) together with `input`, `mcp_context`, and `settings` into `app/src/ai/agent/api/impl.rs::generate_multi_agent_output`. Downstream controllers (`response_stream.rs`, `controller.rs`, `conversation.rs`) consume only the three top-level variants of `warp_multi_agent_api::ResponseEvent`: `Init`, `ClientActions`, and `Finished`. Furthermore, `app/src/ai/agent_sdk/driver/harness/acp/mapping.rs` provides an in-repo reference for synthesizing these events client-side.
3. **Personal API key and custom endpoint infrastructure already exists**: `crates/ai/src/api_keys.rs` manages OS secure storage (`ApiKeyManager`) and `settings.toml` endpoint definitions (`CustomEndpointDefinitions` with `OpenaiChatCompletions`, `OpenaiResponses`, and `AnthropicMessages`), with UI surfaces in both GUI (`WarpAgentPage`, `CustomEndpointModal`) and TUI (`/api-keys`, `/model`). Three concrete blockers currently prevent standalone local use: login/billing entitlement gates, cloud-oriented SSRF URL and non-empty API key validation, and server-side proxying via `app.warp.dev/ai/multi-agent`.

## Goals / Non-Goals

**Goals:**
- Make `Channel::Oss` (`warp-oss` and `warp-tui`) default to pure local mode with zero Warp server egress and no mandatory login, while keeping Warp account sign-in available via `--warp-cloud` (or `WARP_CLOUD=1`).
- Provide first-class configuration UX for the three prioritized personal model setups:
  1. **DeepSeek API Key** (first-class `LLMProvider::DeepSeek`, built-in `deepseek-chat` and `deepseek-reasoner` presets with full `reasoning_content` streaming and same-turn tool-loop preservation).
  2. **Third-party relays (`base_url` + `api_key`)** supporting OpenAI Chat Completions, Anthropic Messages, and OpenAI Responses with deterministic URL normalization and `/models` discovery.
  3. **Local LLM gateways** (Ollama, LM Studio, vLLM, llama.cpp, local LiteLLM) permitting `http://`, loopback/private LAN hosts, empty API keys, and offline loopback requests.
- Implement a dedicated client-side Direct-LLM Agent Engine in `crates/local_llm` that powers Agent Mode seamlessly across both GUI and TUI.
- Structure delivery into clear phases so MVP (Phase 0 + Phase 1 + Phase 2) is independently verifiable and daily-usable before Phase 3 and Phase 4.

**Non-Goals:**
- Reimplementing Warp's proprietary backend server, Warp Drive cloud sync, team collaboration / Session Sharing, or Oz cloud agent orchestration.
- Cloud semantic codebase embeddings (`SearchCodebase` / `crates/ai/src/index/full_source_code_embedding/`) in MVP; local Agent Mode relies on local `Grep`, `FileGlobV2`, and `ReadFiles`.
- Voice transcription (`/ai/transcribe`) and background passive suggestions (`/ai/passive-suggestions`, which would silently spend personal API tokens) in MVP.
- Changing default behavior of non-OSS release/internal channels (`Stable`, `Preview`, `Dev`, `Local`).

## Decisions

### 1. Runtime Cloud Mode (`WarpCloudMode`) & CLI Opt-In

- **State representation**: Add `WarpCloudMode { LocalOnly, WarpCloud }` to `crates/warp_core/src/channel/`, stored in `ChannelState` with `ChannelState::is_local_only() -> bool` and early-startup mutator `ChannelState::set_cloud_mode(mode)`.
- **Channel defaults**:
  - `Channel::Oss` (`app/src/bin/oss.rs`, `crates/warp_tui/src/bin/oss.rs`, and `ChannelState::init()`) defaults to `WarpCloudMode::LocalOnly`.
  - All other channels (`Stable`, `Preview`, `Dev`, `Local`, `Integration`) default to `WarpCloudMode::WarpCloud`.
- **Explicit cloud opt-in flags**:
  - GUI / shared CLI (`crates/warp_cli/src/lib.rs::Args`): add global `--warp-cloud` flag backed by `WARP_CLOUD` env var.
  - TUI standalone CLI (`crates/warp_tui/src/session.rs::TuiArgs`): add matching `--warp-cloud` flag backed by `WARP_CLOUD` env var.
  - When `--warp-cloud` (or `WARP_CLOUD=1`) is provided, `ChannelState::set_cloud_mode(WarpCloudMode::WarpCloud)` executes before `initialize_app`, restoring Warp account login, `WarpServerConfig::production()`, cloud model catalogs, and existing cloud-backed flows.
  - Existing `--api-key` (`WARP_API_KEY`) non-interactive Warp auth activates only when `WarpCloud` mode is enabled.

### 2. Defense-in-Depth Zero-Egress Boundary

Relying solely on hiding UI elements risks background timers leaking requests; enforce isolation at both lifecycle and transport layers:

1. **Startup & feature lifecycle gating (`ChannelState::is_local_only()`)**:
   - `app/src/lib.rs`: skip `SyncQueue` cloud flushing, RTC GraphQL WebSocket (`rtc.app.warp.dev`), Session Sharing WebSocket (`sessions.app.warp.dev`), `ServerExperiments` remote refresh, `ChangelogModel` fetch, and `AutoupdateState` checks.
   - `app/src/settings/cloud_preferences_syncer.rs`: in `LocalOnly` mode, mark initial load completed immediately and emit `CloudPreferencesSyncerEvent::InitialLoadCompleted` with zero network calls, ensuring `CustomEndpointSettingsModel::sync_or_migrate` (`app/src/ai/custom_endpoints.rs:84`) never stalls.
   - `app/src/font_fallback.rs`: skip remote font downloads from `server_root_url` and rely on local system fonts.
   - `app/src/root_view.rs`: `requires_post_onboarding_login` returns `false` unconditionally in `LocalOnly` mode.
   - `crates/warp_tui/src/{root_view,session}.rs`: boot `RootTuiView` directly into `RootTuiState::Terminal` and bypass `TuiLoginModel` browser device authorization in `LocalOnly` mode.
   - `app/src/ai/{llms,request_usage_model,harness_availability,connected_self_hosted_workers,chatgpt_subscription}.rs`: skip Warp server polling in `LocalOnly` mode.
2. **Transport-level hard short-circuit**:
   - `crates/warp_server_client/src/base_client.rs` and `app/src/server/server_api.rs`: check `ChannelState::is_local_only()` at Warp backend HTTP, GraphQL, WebSocket, and Firebase entry points and immediately fail with a typed local-only error without opening sockets.
   - `crates/local_llm` owns an independent `reqwest::Client` decoupled from `BaseClient`, Firebase auth, and IAP hooks so personal LLM traffic never touches Warp server infrastructure.

### 3. Three-Tier Personal LLM Configuration Model

Reuse OS secure storage (`ApiKeyManager`) and `settings.toml` (`AISettings.custom_endpoints`) across three prioritized tiers:

#### 3.1 Primary: First-Class DeepSeek API Key Provider
- Extend `crates/ai/src/llm_provider.rs::LLMProvider` with `LLMProvider::DeepSeek`:
  - `display_name()` = `"DeepSeek"`
  - `api_key_slug()` = `Some("deepseek")`
  - `api_key_placeholder()` = `Some("sk-...")`
  - `supports_pasted_api_key()` = `true`
  - Include `DeepSeek` at the front of `LLMProvider::API_KEY_PROVIDERS` and update `API_KEY_PROVIDER_VALUE_NAME` so `warp-tui --set-provider-api-key deepseek` and `--clear-provider-api-key deepseek` work out of the box.
- Extend `crates/ai/src/api_keys.rs::ApiKeys` with `#[serde(default)] pub deepseek: Option<String>` for backward-compatible secure-storage deserialization.
- When `ApiKeys.deepseek` is set, automatically publish two built-in model presets targeting `https://api.deepseek.com` via `OpenaiChatCompletions`:
  - `deepseek-chat` (default coding/terminal model)
  - `deepseek-reasoner` (reasoning model with native `reasoning_content` streaming and same-turn tool-call round-tripping)

#### 3.2 Secondary: Third-Party Relay Endpoints (`base_url` + `api_key`)
- Build directly on `CustomEndpointDefinitions` in `settings.toml` plus keychain-backed API keys in `ApiKeyManager`, supporting `OpenaiChatCompletions` (default), `AnthropicMessages`, and `OpenaiResponses`.
- **Deterministic base URL normalization** (handling trailing slashes and varied relay URL shapes cleanly):
  - `OpenaiChatCompletions`: if path already ends with `/chat/completions`, keep verbatim; else if path is non-empty (e.g. `/v1`, `/v1beta/openai`, `/compatible-mode/v1`), append `/chat/completions`; else (bare host root) append `/v1/chat/completions`.
  - `AnthropicMessages`: if path ends with `/messages`, keep verbatim; else if path is non-empty, append `/messages`; else append `/v1/messages`.
  - `OpenaiResponses`: if path ends with `/responses`, keep verbatim; else if path is non-empty, append `/responses`; else append `/v1/responses`.
  - Model discovery (`/models`): normalize analogously (bare host appends `/v1/models`; non-empty path appends `/models`, stripping terminal `/chat/completions` / `/messages` / `/responses` if present).
- Add a "Fetch Models" action in GUI `CustomEndpointModal` to populate relay model IDs without manual typing.
- Add backward-compatible optional fields on `CustomEndpointModel` (`#[serde(default)]`): `context_window: Option<u32>` and `vision_supported: Option<bool>`.

#### 3.3 Fallback: Local LLM Gateways (Ollama / LM Studio / vLLM / llama.cpp / LiteLLM)
- **Mode-aware URL validation** in `crates/ai/src/api_keys.rs`:
  - In `LocalOnly` mode, allow both `http://` and `https://`, and allow `localhost`, `127.0.0.1`, `::1`, and RFC1918 / ULA / link-local LAN addresses.
  - In `WarpCloud` mode, retain strict HTTPS and non-private-host validation to preserve cloud SSRF protection.
- **Optional empty API key**: in `LocalOnly` mode, allow blank `api_key` in `CustomEndpointModal` and `ApiKeyManager`; omit `Authorization` / `x-api-key` headers when blank.
- **Offline loopback bypass**: in `app/src/ai/blocklist/prompt/prompt_alert.rs`, bypass the `NetworkStatus::is_online()` `NoConnection` gate when the active model resolves to a loopback host (`localhost`, `127.0.0.1`, `::1`).
- **Quick presets & TUI parity**: expose one-click templates in `CustomEndpointModal` (DeepSeek, OpenAI-compatible relay, Anthropic-compatible relay, Ollama `http://localhost:11434/v1`, LM Studio `http://localhost:1234/v1`), and add custom endpoint creation/editing flows to TUI `/api-keys`.

#### 3.4 Entitlement Unlock & Local Model Catalog
- `app/src/workspaces/user_workspaces/billing_workspace_settings.rs`: return `true` from `is_byo_api_key_enabled` and `is_byo_endpoint_enabled` when `ChannelState::is_local_only()`.
- `app/src/ai/llms.rs`: build the local catalog strictly from configured first-party provider keys (DeepSeek, OpenAI, Anthropic, Google via OpenAI-compatible endpoint) unioned with `CustomEndpointDefinitions`. Omit the cloud `"auto"` placeholder, auto-select the first available personal model (priority: DeepSeek presets -> custom endpoints -> other configured providers), and route zero-model states to a direct "Configure Personal Model" prompt alert rather than login or out-of-credits alerts.

### 4. Client-Side Direct-LLM Agent Engine (`crates/local_llm`)

#### 4.1 Crate Layout & Integration Point
- Create a dedicated workspace crate `crates/local_llm` (depending on `warp_multi_agent_api`, `ai`, `reqwest`, `reqwest-eventsource`, `serde_json`, `futures`, `uuid`, `anyhow`, `thiserror`) for fast isolated unit testing via `cargo nextest run -p local_llm`.
- Internal modules:
  - `lib.rs`: `generate_multi_agent_output(request, target, cancellation_rx) -> OutputStream` plus single-shot completion helper for Phase 3.
  - `target.rs`: `ResolvedLlmTarget { provider_kind, schema, base_url, api_key: Option<String>, model_name, context_window_limit, is_deepseek_reasoner }` and URL normalization.
  - `prompt.rs`: local system prompt construction injecting OS, shell, CWD, project rules (`AGENTS.md` / `WARP.md`), available skills summary, and tool calling guidelines.
  - `translate_in.rs`: linearizes `warp_multi_agent_api::Request` (`tasks` + `input` + `mcp_context`) into protocol-neutral turn messages and tool specs.
  - `tools.rs`: JSON Schema definitions for core local tools and validated reverse mapping to `warp_multi_agent_api::message::ToolCall`.
  - `translate_out.rs`: streaming state machine emitting `warp_multi_agent_api::ResponseEvent`.
  - `context.rs`: per-tool-result truncation and context window budget trimming.
  - `providers/openai_chat.rs` (P0), `providers/anthropic.rs` (P0), `providers/openai_responses.rs` (P1).
- Single integration point in `app/src/ai/agent/api/impl.rs::generate_multi_agent_output`: when `ChannelState::is_local_only()`, resolve `params.model` against `ApiKeyManager` + `AISettings.custom_endpoints` into `ResolvedLlmTarget` and dispatch to `local_llm::generate_multi_agent_output`.

#### 4.2 Core Local Tool Set & Proto Mapping
In `LocalOnly` mode, `get_supported_tools()` excludes cloud-only tools (`SearchCodebase`, `UploadFileArtifact`, cloud `RunAgents` / `SendMessageToAgent` / `WaitForEvents`) and exposes Warp's pure-local executors:

| LLM Tool Name | Target Proto (`api::message::tool_call::Tool`) | Notes |
| --- | --- | --- |
| `run_shell_command` | `RunShellCommand` | Carries `command`, `is_read_only`, `is_risky`, `uses_pager`, `wait_until_complete`; reuses native approvals and shell blocks |
| `write_to_long_running_shell_command` | `WriteToLongRunningShellCommand` | Interactive input to running PTY blocks |
| `read_shell_command_output` | `ReadShellCommandOutput` | Reads snapshots from long-running commands |
| `read_files` | `ReadFiles` | Supports path and optional `start_line` / `end_line` ranges |
| `apply_file_diffs` | `ApplyFileDiffs` | Prefers `diffs` (`file_path`, `search`, `replace`), `new_files`, and `deleted_files` for high reliability across DeepSeek, relays, and local models |
| `grep` | `Grep` | Uses local `warp_ripgrep` executor |
| `file_glob_v2` | `FileGlobV2` | Uses local file globbing executor |
| `mcp__<server_slug>__<tool_name>` | `CallMcpTool` | Dynamically projected from `request.mcp_context` with lookup table restoring exact `server_id` (UUID) and original `tool_name` |
| `read_mcp_resource` | `ReadMcpResource` | Exposed whenever `mcp_context` provides resources |
| `read_skill` | `ReadSkill` | Reads locally discovered skill files |
| `ask_user_question` | `AskUserQuestion` | Prompts user with structured clarifying choices |

#### 4.3 DeepSeek Reasoner Protocol Invariant
DeepSeek's `deepseek-reasoner` enforces a specific multi-step tool-calling rule:
1. Streaming deltas arrive in `choices[0].delta.reasoning_content`, `choices[0].delta.content`, and `choices[0].delta.tool_calls`.
2. Within the **same user turn** across tool-call iterations (`assistant(tool_calls)` -> `tool(result)` -> next LLM request), the replayed `assistant` message **MUST include its original `reasoning_content`** field; omitting it causes HTTP 400 errors or degraded reasoning on DeepSeek's API.
3. Once a **subsequent user turn** starts, `reasoning_content` from earlier completed user turns SHOULD be omitted to save context tokens.
4. `translate_in.rs` reconstructs same-turn `reasoning_content` directly from Warp's persisted `Message::AgentReasoning` preceding `Message::ToolCall` inside `request.task_context.tasks`.

#### 4.4 `ResponseEvent` Streaming Contract
Matches invariants enforced by `app/src/ai/agent/conversation.rs::apply_client_action` and `acp/mapping.rs`:
1. Emit `ResponseEvent::Init(StreamInit { conversation_id, request_id, run_id })` immediately (reusing `request.metadata.conversation_id` when non-empty, otherwise generating a UUID).
2. If `request.task_context.tasks` is empty, emit `ClientAction::CreateTask` for a new root task; otherwise append to the active `task_id`.
3. **Echo incoming inputs** (`UserQuery` and `ToolCallResult` items from `request.input`) via `AddMessagesToTask` so Warp's `task_store` retains complete history for subsequent `compute_active_tasks()` calls.
4. Emit `ModelUsed` recording the resolved model identifier.
5. Stream reasoning (`AgentReasoning`) and text (`AgentOutput`) via an initial `AddMessagesToTask` followed by `AppendToMessageContent` deltas.
6. Accumulate streamed tool call argument fragments (`index`-keyed for OpenAI, content-block-keyed for Anthropic), parse JSON arguments upon completion, and emit `AddMessagesToTask(ToolCall)`. Surface malformed JSON arguments cleanly without panicking.
7. Emit `ResponseEvent::Finished(StreamFinished { reason: Done, token_usage })` with mapped `input_tokens`, `output_tokens`, and `cached_tokens`.
8. Bind `cancellation_rx` so user cancellation immediately drops the upstream HTTP stream and terminates the `ResponseStream`.

#### 4.5 Context Window Guard & Error Classification
- **Per-tool-output cap**: truncate oversized shell outputs or file reads (e.g., default 32 KB char budget) preserving head + tail with an explicit truncation notice before LLM serialization.
- **Window budget trimming**: estimate token usage against `context_window_limit` (defaulting conservatively by preset or user metadata); compact oldest tool outputs first, then drop oldest completed exchanges while always preserving the system prompt, latest user query, and active tool loop.
- **Provider-specific error mapping**: map HTTP 401/403 (bad key / relay quota), HTTP 404 (normalized URL or unknown model name), HTTP 429 (rate limit), connection refused (local gateway offline), and malformed SSE into actionable `AIApiError` messages without Warp cloud login or credit prompts.

### 5. Phased Roadmap Beyond MVP (Phase 3 & Phase 4)

- **Phase 3 (Follow-up)**:
  - Reuse `crates/local_llm` single-shot completion helper for `app/src/ai_assistant/requests.rs`, `app/src/ai/generate_code_review_content/`, `app/src/ai/generate_block_title/`, and optional AI completions in `app/src/ai/predict/next_command_model.rs`.
  - Audit and harden `app/src/ai/agent_conversations_model.rs` and `restored_conversations.rs` so conversation listing, search, rename, delete, restart restoration, and continuation operate 100% on local SQLite with zero calls to `get_ai_conversation` / `list_ai_conversation_metadata`.
- **Phase 4 (Optional)**:
  - Wire existing ACP support (`app/src/ai/agent_sdk/driver/harness/acp/` + `external_harness.rs`) to local interactive tabs so users can drive local Claude Code, Codex, or Gemini CLI natively without Warp login.
  - Evaluate local `~/.warp/custom_model_routers/*.yaml` definitions inside `crates/local_llm` to route simple vs complex tasks across local gateways and cloud personal models.

## Risks / Trade-offs

- **Tool-calling variance across models and local gateways** -> DeepSeek and frontier relay models handle structured tool calls reliably, whereas small local models can emit malformed JSON or imprecise `search` snippets for `apply_file_diffs`. Mitigate by favoring `StrReplaceEdit` + `new_files`, concise tool guidance in the system prompt, forgiving JSON parsing, and clear recoverable error reporting.
- **Non-standard third-party relay behavior** -> Some relays omit `usage`, reject `stream_options`, or expose custom path prefixes. Mitigate via flexible URL normalization (respecting verbatim full paths), tolerating missing `usage`, and falling back gracefully if `stream_options` is rejected.
- **Upstream `warp_multi_agent_api` proto churn** -> Tracking upstream Warp commits may change proto fields. Mitigate by isolating all proto translation inside `crates/local_llm` behind a single dispatch site in `app/src/ai/agent/api/impl.rs`.
- **OpenAI Responses relay adoption** -> Fewer relays implement `/v1/responses` today than `/v1/chat/completions` or `/v1/messages`. Deliver `OpenaiChatCompletions` + `AnthropicMessages` as Phase 2 P0 and `OpenaiResponses` as Phase 2 P1.
- **AGPL v3 licensing** -> Personal or internal organizational use triggers no source-disclosure obligations; distributing modified binaries or hosting them as a network service requires compliance with `LICENSE-AGPL`.


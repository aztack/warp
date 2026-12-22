## Why

The open-source Warp repository ships only the client codebase; the backend server, hosted authentication, Warp Drive sync backend, and hosted agent orchestration layer remain closed-source. Today, `Channel::Oss` binaries (`warp-oss` and `warp-tui`) still target `https://app.warp.dev`, `wss://rtc.app.warp.dev`, and Firebase Auth, gate BYOK/BYOE behind login state and cloud billing policies, reject `http://`, `localhost`, and empty API keys due to server-side SSRF validation, and proxy all Agent Mode turns through `/ai/multi-agent`. As a result, users cannot run Warp purely locally with their own LLMs.

## What Changes

- **BREAKING**: Switch `Channel::Oss` GUI (`warp-oss`) and TUI (`warp-tui`) binaries to **local-only mode (`WarpCloudMode::LocalOnly`) by default** with zero Warp cloud egress and no login gate, while preserving explicit opt-in Warp account login via `--warp-cloud` (or `WARP_CLOUD=1`).
- Cut off all Warp cloud network paths in local-only mode: short-circuit Warp backend requests at `BaseClient` / `ServerApi`, skip background cloud sync (`SyncQueue`, `CloudPreferencesSyncer`, RTC WebSocket, Session Sharing WebSocket), remote experiments, changelog fetches, remote font fallback downloads, and mandatory onboarding/TUI login flows.
- Unlock personal LLM configuration without login or billing entitlements in both GUI and TUI, prioritizing three model tiers:
  1. **Primary — DeepSeek API Key**: add first-class `LLMProvider::DeepSeek` (default `https://api.deepseek.com`, built-in `deepseek-chat` and `deepseek-reasoner` presets).
  2. **Secondary — Third-party relay (`base_url` + `api_key`)**: extend `CustomEndpointDefinitions` supporting `OpenaiChatCompletions`, `AnthropicMessages`, and `OpenaiResponses`, with deterministic base URL normalization and `/models` discovery.
  3. **Fallback — Local LLM gateway**: permit `http://`, `localhost` / loopback / private LAN hosts, and empty API keys in local-only mode, and allow loopback endpoints to run while offline.
- Introduce a built-in client-side **Direct-LLM Agent Engine** (`crates/local_llm`) wired into `app/src/ai/agent/api/impl.rs::generate_multi_agent_output` that calls user-configured LLM APIs directly and streams `warp_multi_agent_api::ResponseEvent` to Warp's existing local tool executors, approval UI, diff viewer, MCP servers, Skills, and SQLite persistence.
- **Phased delivery boundary**:
  - **MVP (Phase 0 + Phase 1 + Phase 2)**: Local-only runtime + Personal LLM configuration (DeepSeek, third-party relays, local gateways) + Direct-LLM Agent Mode (P0: OpenAI Chat Completions & Anthropic Messages; P1: OpenAI Responses).
  - **Follow-up Phase 3 (non-blocking for MVP)**: Reuse `crates/local_llm` for lightweight single-shot AI features (AI Assistant, Commit/PR content, Block titles, optional Next Command) and harden pure-local SQLite conversation history lifecycle.
  - **Optional Phase 4 (non-blocking for MVP)**: Expose the existing ACP harness driver (`app/src/ai/agent_sdk/driver/harness/acp/`) to local interactive tabs (Claude Code / Codex / Gemini CLI without Warp login) and evaluate `~/.warp/custom_model_routers/*.yaml` locally.

## Capabilities

### New Capabilities
- `local-only-runtime`: Default pure-local execution mode for `Channel::Oss` GUI and TUI, explicit `--warp-cloud` / `WARP_CLOUD=1` opt-in for Warp account login, hard cloud egress short-circuit, login/onboarding bypass, and local-only UI hygiene.
- `personal-llm-config`: Login-free, billing-free personal LLM configuration in GUI and TUI covering first-class DeepSeek API key support, third-party relay endpoints (`base_url` + `api_key` with URL normalization and `/models` discovery), local HTTP/keyless gateways, and local model catalog resolution.
- `local-agent-engine`: Built-in Direct-LLM Agent Mode inference engine supporting OpenAI Chat Completions (including DeepSeek `reasoning_content` same-turn tool-loop preservation), Anthropic Messages, and OpenAI Responses, streaming `warp_multi_agent_api::ResponseEvent` into Warp's native tool and conversation pipeline.

### Modified Capabilities
<!-- Initial OpenSpec change in this repository; openspec/specs/ contains no prior capability specs. -->

## Impact

- **Channel & startup**: `crates/warp_core/src/channel/{config,state,mod}.rs`, `crates/warp_cli/src/lib.rs`, `app/src/bin/oss.rs`, `app/src/lib.rs`, `app/src/root_view.rs`, `crates/warp_tui/src/bin/oss.rs`, `crates/warp_tui/src/{session,root_view}.rs`.
- **Network & cloud sync boundaries**: `crates/warp_server_client/src/base_client.rs`, `app/src/server/server_api.rs`, `app/src/settings/cloud_preferences_syncer.rs`, `app/src/font_fallback.rs`.
- **Model configuration & UI**: `crates/ai/src/{llm_provider,api_keys}.rs`, `app/src/ai/{llms,custom_endpoints,request_usage_model}.rs`, `app/src/workspaces/user_workspaces/billing_workspace_settings.rs`, `app/src/ai/blocklist/prompt/prompt_alert.rs`, `app/src/settings_view/{warp_agent_page,custom_inference_modal,main_page}.rs`, `crates/warp_tui/src/{api_keys_menu,model_menu}.rs`.
- **Agent inference engine**: New workspace crate `crates/local_llm/` (registered in root `Cargo.toml` and `app/Cargo.toml`), integrated at `app/src/ai/agent/api/impl.rs` and `app/src/ai/agent/api.rs`.
- **External dependencies**: Zero new third-party LLM SDK crates required; reuses workspace `reqwest`, `reqwest-eventsource`, `serde_json`, `prost`, `futures`, `uuid`, and `thiserror`.


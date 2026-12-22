## ADDED Requirements

### Requirement: Login-free and billing-free personal LLM configuration
When `ChannelState::is_local_only()` is `true`, both GUI (`WarpAgentPage` / `CustomEndpointModal`) and TUI (`/api-keys` / `/model`) MUST allow configuring first-party provider API keys and custom endpoints without Warp authentication or workspace billing entitlements.

#### Scenario: Viewing AI model settings while logged out in local-only mode
- **WHEN** the user opens Settings -> AI / Models in `warp-oss` or runs `/api-keys` in `warp-tui` in `LocalOnly` mode
- **THEN** `UserWorkspaces::is_byo_api_key_enabled` and `UserWorkspaces::is_byo_endpoint_enabled` both return `true`
- **AND** provider API key inputs and custom endpoint management controls are enabled without displaying upgrade or sign-in CTAs

### Requirement: First-class DeepSeek API key provider
The system MUST support `LLMProvider::DeepSeek` as a first-class personal API key provider persisted in OS secure storage via `ApiKeyManager`, exposing built-in DeepSeek model presets as soon as a key is configured.

#### Scenario: Configuring a DeepSeek API key in GUI or TUI
- **WHEN** the user saves a DeepSeek API key in GUI Settings, via `/api-keys`, or via `warp-tui --set-provider-api-key deepseek`
- **THEN** `ApiKeyManager` persists `ApiKeys.deepseek` in OS secure storage without requiring a Warp server call
- **AND** `deepseek-chat` and `deepseek-reasoner` immediately appear in the model picker targeting `https://api.deepseek.com` with `OpenaiChatCompletions`

#### Scenario: Clearing a DeepSeek API key
- **WHEN** the user clears the DeepSeek API key in GUI Settings or via `warp-tui --clear-provider-api-key deepseek`
- **THEN** `ApiKeys.deepseek` is removed from OS secure storage
- **AND** built-in DeepSeek preset models are removed from the active model picker while any user-defined custom endpoints remain intact

### Requirement: Third-party relay endpoint configuration with flexible URLs and model discovery
The system MUST allow users to configure third-party LLM relays via `CustomEndpointDefinitions` (`base_url`, `api_key`, `schema`, and `models`) supporting `OpenaiChatCompletions`, `AnthropicMessages`, and `OpenaiResponses`, with deterministic endpoint URL normalization and optional `/models` discovery.

#### Scenario: Adding a third-party OpenAI-compatible or Anthropic-compatible relay
- **WHEN** the user adds a custom endpoint with a relay base URL (such as `https://relay.example.com` or `https://relay.example.com/v1`), an API key, a schema (`OpenaiChatCompletions` or `AnthropicMessages`), and one or more model names
- **THEN** non-secret endpoint metadata is saved to `settings.toml` (`AISettings.custom_endpoints`) and the API key is saved to OS secure storage
- **AND** all configured relay models appear in both GUI and TUI model pickers with their endpoint label

#### Scenario: Fetching available model IDs from a relay endpoint
- **WHEN** the user triggers model discovery for a configured base URL and API key in `CustomEndpointModal`
- **THEN** the client queries the normalized `/models` endpoint directly from the user's machine and lets the user select discovered model IDs to add to the endpoint definition

#### Scenario: Normalizing diverse relay base URL formats
- **WHEN** a user supplies `https://relay.example.com`, `https://relay.example.com/v1`, `https://relay.example.com/v1/`, or `https://relay.example.com/v1/chat/completions` for `OpenaiChatCompletions`
- **THEN** the resolved request URL normalizes cleanly to `https://relay.example.com/v1/chat/completions` without duplicating `/v1` or `/chat/completions` segments

### Requirement: Local LLM gateway support (HTTP, private hosts, optional API key, offline use)
When `ChannelState::is_local_only()` is `true`, custom endpoint validation and availability checks MUST permit `http://`, loopback/private LAN hosts, empty API keys, and offline execution for loopback endpoints, while preserving strict HTTPS/non-private validation in `WarpCloud` mode.

#### Scenario: Configuring a keyless local Ollama or LM Studio gateway
- **WHEN** the user adds a custom endpoint with `http://localhost:11434/v1` (or a LAN IP such as `http://192.168.1.20:8000/v1`) and leaves the API key blank in `LocalOnly` mode
- **THEN** `validate_custom_endpoint_url` and `CustomEndpointModal` accept and persist the endpoint
- **AND** requests to that endpoint omit the `Authorization` header instead of failing validation

#### Scenario: Sending a prompt to a loopback local gateway while offline
- **WHEN** `NetworkStatus::is_online()` is `false` and the active model targets `localhost`, `127.0.0.1`, or `::1`
- **THEN** `PromptAlertState::determine_state` does not block submission with `NoConnection`

#### Scenario: Retaining SSRF validation in WarpCloud mode
- **WHEN** the user launches with `--warp-cloud` and attempts to save an `http://localhost` custom endpoint
- **THEN** the strict HTTPS and non-private-host validation continues to reject the URL

### Requirement: Local model catalog assembly and zero-config guidance
When `ChannelState::is_local_only()` is `true`, `LLMPreferences` MUST assemble the model catalog purely from local provider keys and custom endpoints, automatically resolve a usable default model, and surface direct configuration guidance when no personal model is configured.

#### Scenario: Automatic default selection among configured personal models
- **WHEN** the user starts in `LocalOnly` mode without a previously selected valid model and has configured a DeepSeek key and/or custom endpoints
- **THEN** `LLMPreferences` excludes the cloud `"auto"` placeholder and selects the first available personal model (prioritizing DeepSeek presets, then configured custom endpoints, then other configured providers)
- **AND** `AIRequestUsageModel::has_any_ai_remaining` returns `true`

#### Scenario: Prompting before any personal model is configured
- **WHEN** no provider API key and no custom endpoint model is configured in `LocalOnly` mode
- **THEN** the prompt alert guides the user directly to personal model configuration (GUI Settings -> AI / Models or TUI `/api-keys`) without showing Warp login or out-of-credits messages


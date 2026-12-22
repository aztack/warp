## ADDED Requirements

### Requirement: Default local-only mode for OSS builds
`Channel::Oss` binaries (`warp-oss` GUI and `warp-tui` TUI) MUST start in `WarpCloudMode::LocalOnly` by default without requiring a Warp account or contacting Warp cloud servers.

#### Scenario: Launching GUI OSS build with no flags
- **WHEN** the user launches `warp-oss` without `--warp-cloud` and without `WARP_CLOUD=1`
- **THEN** `ChannelState::is_local_only()` returns `true`
- **AND** the application opens directly into a usable local terminal without forcing a login screen or onboarding login gate

#### Scenario: Launching TUI OSS build with no flags
- **WHEN** the user launches `warp-tui` without `--warp-cloud` and without `WARP_CLOUD=1`
- **THEN** `RootTuiView` transitions directly to `RootTuiState::Terminal` without starting `TuiLoginModel` browser device authorization

### Requirement: Explicit CLI opt-in to Warp cloud account login
Both GUI (`warp_cli::Args`) and TUI (`TuiArgs`) MUST provide an explicit `--warp-cloud` CLI flag and `WARP_CLOUD` environment variable to restore Warp cloud connectivity and account login when requested.

#### Scenario: Opting into Warp cloud via CLI flag in GUI
- **WHEN** the user launches `warp-oss --warp-cloud`
- **THEN** `ChannelState::is_local_only()` returns `false`
- **AND** Warp cloud authentication, login UI, and server-backed workflows remain accessible as in upstream `Channel::Oss`

#### Scenario: Opting into Warp cloud via environment variable in TUI
- **WHEN** the user launches `WARP_CLOUD=1 warp-tui`
- **THEN** `ChannelState::is_local_only()` returns `false`
- **AND** `RootTuiView` runs the standard Warp account login flow

### Requirement: Zero Warp cloud network egress in local-only mode
When `ChannelState::is_local_only()` is `true`, the client MUST NOT establish outbound HTTP, GraphQL, WebSocket, Firebase, telemetry, Sentry, autoupdate, or font-download connections to Warp-operated domains.

#### Scenario: Startup and idle operation in offline environment
- **WHEN** `warp-oss` or `warp-tui` starts and runs in `LocalOnly` mode with no internet access
- **THEN** `SyncQueue`, RTC WebSocket, Session Sharing WebSocket, `ServerExperiments`, `ChangelogModel`, `AutoupdateState`, and remote `FontFallback` downloads do not initiate network requests
- **AND** no login-error or network-failure modal interrupts the user

#### Scenario: Transport-level hard short-circuit for Warp backend calls
- **WHEN** any code path invokes a Warp backend request through `BaseClient` or `ServerApi` while `ChannelState::is_local_only()` is `true`
- **THEN** the client short-circuits the request immediately with a local-mode disabled error without opening a socket to `app.warp.dev`, `rtc.app.warp.dev`, `sessions.app.warp.dev`, `oz.warp.dev`, or Firebase

### Requirement: Non-blocking local settings initialization without cloud sync
When `ChannelState::is_local_only()` is `true`, `CloudPreferencesSyncer` MUST complete initialization locally so dependent local settings models do not stall waiting for cloud reconciliation.

#### Scenario: Custom endpoint model initialization in local-only mode
- **WHEN** the application initializes in `LocalOnly` mode with existing or newly edited `settings.toml`
- **THEN** `CloudPreferencesSyncer::has_completed_initial_load()` becomes `true` immediately without network traffic
- **AND** `CustomEndpointSettingsModel` activates custom endpoint definitions from `settings.toml`

### Requirement: Local-only UI hygiene
When `ChannelState::is_local_only()` is `true`, the UI MUST hide or disable Warp-account-only controls that have no local equivalent, including billing upgrade prompts, team management, Warp Drive cloud sync toggles, session sharing, and Oz cloud agent prompts.

#### Scenario: Opening Settings in local-only mode
- **WHEN** the user opens Settings in `warp-oss` while in `LocalOnly` mode
- **THEN** local terminal, theme, keybinding, MCP, workflow, and personal AI model settings remain fully accessible
- **AND** Warp account login banners, credit-purchase CTAs, and team/billing upgrade screens are hidden


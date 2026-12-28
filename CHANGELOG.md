# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `ClaudeClient::stop_task` and `Query::stop_task` target a single background task on the current connection.
- `ClaudeClient::send_task_message` and `Query::send_task_message` send text directly to a task supporting messages.

### Fixed

- A CLI withdrawal cancels its pending control callback without sending an answer or interrupting other callbacks.

## [0.2.1] - 2026-12-25

### Fixed

- `tool!` works in projects that don't depend on `serde_json` themselves.

## [0.2.0] - 2026-12-25

This version has breaking changes, listed under Changed. The most important fix: a tool that nobody approved is no longer allowed.

### Added

- `UserMessage::tool_use_result` holds the details of a tool's result, such as the file that an edit changed.
- Claude can call tools that run in-process (`mcp` feature): put the server from `create_sdk_mcp_server` into `mcp_servers` as `McpServerConfig::Sdk`. `McpSdkServerConfig` has a new field `tools`.

### Fixed

- `tool!` uses the doc comment as the description and declares the type of each argument. It called all of them strings and replaced an argument that didn't parse by its default. `Option` arguments aren't required.
- A permission request is refused when there is no `can_use_tool` callback. It was allowed.
- `can_use_tool` makes the CLI ask (`--permission-prompt-tool stdio`), and an allowed tool gets its input back. `permission_prompt_tool_name` and `plugins` were ignored.
- Hooks are registered under `hookCallbackIds`, so that the CLI calls them. Their input keeps its `hook_event_name`, and `updated_mcp_tool_output` is sent as `updatedMCPToolOutput`.
- Command-line flags match Python SDK 0.1.39: `--allowedTools`, `--disallowedTools`, `--tools` (also for an empty list), `--mcp-config`, `--setting-sources`, `--json-schema` and `--betas`. Sandbox settings go into `--settings`, and file checkpointing is an environment variable.
- A CLI that exits with an error ends the stream with `ClaudeSDKError::Process` and its exit code. Requests that wait for an answer fail at once instead of after the timeout.
- `max_buffer_size` limits the size of a message.
- Callbacks no longer hold up the messages. A callback that panics is answered with an error.
- Hook callbacks that aren't registered and unsupported control requests are answered with an error.
- `SystemMessage::data` holds the message as the CLI sends it. It was always null.
- `check_cli_version` finds the version in `2.1.358 (Claude Code)`.
- Blank lines from the CLI are skipped, and a missing working directory is named in the error.
- No panic when trace logging cuts a message inside a character, or when an environment variable isn't Unicode.
- The examples in the README compile again.

### Changed

- A message or content block without a required field is an error, as in the Python SDK. The field was replaced by a default, so that a result without `is_error` counted as a success.
- Without `setting_sources`, the CLI loads no settings files, as in Python SDK 0.1.39.
- Messages over 1 MB are an error unless `max_buffer_size` is raised.
- Callbacks can run at the same time as each other.
- Setting `user` is a configuration error. The CLI has no flag for it.
- `UserMessage` and `McpSdkServerConfig` have a new field, and with the `mcp` feature `McpServerConfig` has a new variant. Code that builds or matches them in full has to be adapted.
- `tool!` accepts only doc comments as attributes.
- Rust 1.85 or later is required. It was 1.75.

## [0.1.7] - 2026-02-22

### Fixed

- Fix `McpServerConfig` serialization producing duplicate `"type"` JSON keys, which caused the CLI to reject MCP server configurations and hang during initialization

## [0.1.6] - 2026-02-22

### Added

- `ThinkingConfig` enum (`Adaptive`, `Enabled { budget_tokens }`, `Disabled`) for controlling extended thinking behavior
- `Effort` enum (`Low`, `Medium`, `High`, `Max`) for controlling thinking depth
- `thinking` and `effort` fields on `ClaudeAgentOptions` with builder methods `with_thinking()` and `with_effort()`
- `thinking` field takes precedence over the now-deprecated `max_thinking_tokens`

### Changed

- Unknown message types from the CLI are now silently skipped instead of causing errors, improving forward-compatibility with newer CLI versions
- Unknown content block types are similarly skipped rather than erroring
- `parse_message()` return type changed from `Result<Message>` to `Result<Option<Message>>`

### Deprecated

- `max_thinking_tokens` field on `ClaudeAgentOptions` — use `thinking` instead

## [0.1.3] - 2026-01-03

### Added

- Comprehensive integration test suite with Docker infrastructure
  - Core tests: oneshot queries, streaming, multi-turn conversations
  - Error handling tests: connection, timeout, cancellation
  - Concurrent session tests: parallel queries, resource isolation
  - Hook tests: PreToolUse, PostToolUse lifecycle events
  - Budget/cost verification tests
  - Context and session management tests
- Property-based tests using `proptest` crate (19 tests)
- MCP unit tests (29 tests for types, builders, tool execution)
- Mock transport for deterministic unit testing
- Serialization round-trip tests for core types
- Edge case tests (unicode, empty values, boundary conditions)
- New examples:
  - `error_handling.rs` - Error handling patterns
  - `streaming_progress.rs` - Progress indicators for streaming
- Docker integration test infrastructure
  - `Dockerfile.integration-tests` for isolated test environment
  - `docker-compose.integration-tests.yml` for easy test execution
  - OAuth token support for authenticated testing
- GitHub Actions CI with optional integration test job
- Improved documentation with more rustdoc examples in `lib.rs`
- TESTING.md guide for running integration tests

### Changed

- Consolidated redundant test files into comprehensive test modules
- Improved test naming with descriptive assertions

### Fixed

- Removed unused imports and dead code warnings
- Fixed test assertions for `num_turns` behavior

## [0.1.2] - 2025-01-02

### Added

- CI/CD workflow with GitHub Actions
- Automatic publishing to crates.io on version bump
- CHANGELOG.md following Keep a Changelog format

## [0.1.1] - 2025-01-02

### Fixed

- Removed unnecessary `unsafe impl Send for QueryStream` - the type is automatically Send
- Changed `into_stream()` to return `Result` instead of panicking with `.expect()`
- Fixed MCP calculator example to use correct `ToolInputSchema` and `ToolResult` APIs

## [0.1.0] - 2025-01-02

### Added

- Initial release of the Claude Agents SDK for Rust
- `query()` function for one-shot queries returning async streams
- `ClaudeClient` for bidirectional streaming communication
- Full type definitions for Claude Code CLI messages
- Tool permission callbacks (`CanUseTool`)
- Hook system for pre/post tool use events
- MCP server configuration support
- Comprehensive error types with `thiserror`
- Builder pattern for `ClaudeAgentOptions`
- Support for all Claude CLI options (model, system prompt, permissions, etc.)

[Unreleased]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.1.7...v0.2.0
[0.1.7]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.1.3...v0.1.6
[0.1.3]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/jimmystridh/claude-agents-sdk/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/jimmystridh/claude-agents-sdk/releases/tag/v0.1.0

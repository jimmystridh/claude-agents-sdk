//! Subprocess transport implementation for the Claude CLI.
//!
//! This module provides the concrete implementation of the Transport trait
//! that communicates with the Claude CLI via subprocess stdin/stdout.

use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio_stream::Stream;
use tracing::{debug, error, trace, warn};

use super::Transport;
use crate::errors::{ClaudeSDKError, Result};
use crate::types::*;

/// Default maximum buffer size (1MB).
const DEFAULT_MAX_BUFFER_SIZE: usize = 1024 * 1024;

/// Default CLI command name.
const DEFAULT_CLI_PATH: &str = "claude";

/// Subprocess-based transport for communicating with the Claude CLI.
///
/// This transport spawns the Claude CLI as a subprocess and communicates
/// via JSON over stdin/stdout. It handles:
/// - Process lifecycle management
/// - Command-line argument construction from options
/// - Bidirectional JSON message passing
/// - Buffer size limits and error handling
pub struct SubprocessTransport {
    /// CLI path.
    cli_path: PathBuf,
    /// Command-line arguments.
    args: Vec<String>,
    /// Environment variables.
    env: HashMap<String, String>,
    /// Maximum buffer size.
    max_buffer_size: usize,
    /// Child process handle.
    process: Option<Child>,
    /// Stdin handle (wrapped in mutex for thread safety).
    /// Inner Option allows dropping stdin to send EOF to the child process.
    stdin: Option<Arc<Mutex<Option<tokio::process::ChildStdin>>>>,
    /// Stdout lines stream receiver.
    stdout_rx: Option<tokio::sync::mpsc::Receiver<Result<serde_json::Value>>>,
    /// Stderr callback.
    stderr_callback: Option<Arc<dyn Fn(String) + Send + Sync>>,
    /// Whether the transport is ready.
    ready: bool,
    /// Working directory.
    cwd: Option<PathBuf>,
}

impl SubprocessTransport {
    /// Create a new subprocess transport with the given options.
    pub fn new(options: &ClaudeAgentOptions) -> Result<Self> {
        let cli_path = options
            .cli_path
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CLI_PATH));

        // Validate CLI exists
        if !cli_path.exists() {
            // Try to find in PATH
            if which::which(&cli_path).is_err() {
                return Err(ClaudeSDKError::cli_not_found(format!(
                    "Claude CLI not found at '{}'. Please ensure Claude Code is installed.",
                    cli_path.display()
                )));
            }
        }

        let args = Self::build_args(options)?;
        let env = Self::build_env(options);
        let max_buffer_size = options.max_buffer_size.unwrap_or(DEFAULT_MAX_BUFFER_SIZE);

        Ok(Self {
            cli_path,
            args,
            env,
            max_buffer_size,
            process: None,
            stdin: None,
            stdout_rx: None,
            stderr_callback: options.stderr.clone(),
            ready: false,
            cwd: options.cwd.clone(),
        })
    }

    /// Build command-line arguments from options.
    fn build_args(options: &ClaudeAgentOptions) -> Result<Vec<String>> {
        let mut args = vec![
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--verbose".to_string(),
            "--input-format".to_string(),
            "stream-json".to_string(),
        ];

        // System prompt handling:
        // - None: Pass empty string to explicitly disable default system prompt
        // - Text: Pass the custom system prompt
        // - Preset without append: No flags (use CLI's default system prompt)
        // - Preset with append: Only --append-system-prompt (append to CLI default)
        match &options.system_prompt {
            None => {
                // Explicitly disable system prompt
                args.push("--system-prompt".to_string());
                args.push(String::new());
            }
            Some(SystemPromptConfig::Text(text)) => {
                args.push("--system-prompt".to_string());
                args.push(text.clone());
            }
            Some(SystemPromptConfig::Preset(preset)) => {
                // For preset, only add append flag if present
                // Otherwise, let CLI use its default system prompt
                if let Some(ref append) = preset.append {
                    args.push("--append-system-prompt".to_string());
                    args.push(append.clone());
                }
            }
        }

        // Permission mode
        if let Some(mode) = options.permission_mode {
            args.push("--permission-mode".to_string());
            args.push(
                match mode {
                    PermissionMode::Default => "default",
                    PermissionMode::AcceptEdits => "acceptEdits",
                    PermissionMode::Plan => "plan",
                    PermissionMode::BypassPermissions => "bypassPermissions",
                }
                .to_string(),
            );
        }

        // Model
        if let Some(ref model) = options.model {
            args.push("--model".to_string());
            args.push(model.clone());
        }

        // Fallback model
        if let Some(ref model) = options.fallback_model {
            args.push("--fallback-model".to_string());
            args.push(model.clone());
        }

        // Max turns
        if let Some(turns) = options.max_turns {
            args.push("--max-turns".to_string());
            args.push(turns.to_string());
        }

        // Max budget
        if let Some(budget) = options.max_budget_usd {
            args.push("--max-budget-usd".to_string());
            args.push(budget.to_string());
        }

        // Resolve thinking config → --max-thinking-tokens
        // `thinking` takes precedence over the deprecated `max_thinking_tokens`
        let mut resolved_max_thinking_tokens = options.max_thinking_tokens;
        if let Some(ref thinking) = options.thinking {
            match thinking {
                crate::types::ThinkingConfig::Adaptive => {
                    if resolved_max_thinking_tokens.is_none() {
                        resolved_max_thinking_tokens = Some(32_000);
                    }
                }
                crate::types::ThinkingConfig::Enabled { budget_tokens } => {
                    resolved_max_thinking_tokens = Some(*budget_tokens);
                }
                crate::types::ThinkingConfig::Disabled => {
                    resolved_max_thinking_tokens = Some(0);
                }
            }
        }
        if let Some(tokens) = resolved_max_thinking_tokens {
            args.push("--max-thinking-tokens".to_string());
            args.push(tokens.to_string());
        }

        // Effort level
        if let Some(ref effort) = options.effort {
            args.push("--effort".to_string());
            args.push(effort.to_string());
        }

        // Continue conversation
        if options.continue_conversation {
            args.push("--continue".to_string());
        }

        // Resume session
        if let Some(ref session) = options.resume {
            args.push("--resume".to_string());
            args.push(session.clone());
        }

        // Fork session
        if options.fork_session {
            args.push("--fork-session".to_string());
        }

        // Allowed tools
        if !options.allowed_tools.is_empty() {
            args.push("--allowedTools".to_string());
            args.push(options.allowed_tools.join(","));
        }

        // Disallowed tools
        if !options.disallowed_tools.is_empty() {
            args.push("--disallowedTools".to_string());
            args.push(options.disallowed_tools.join(","));
        }

        // Tools (an empty list turns all of them off)
        if let Some(ref tools) = options.tools {
            args.push("--tools".to_string());
            args.push(match tools {
                ToolsConfig::List(list) => list.join(","),
                ToolsConfig::Preset(_) => "default".to_string(),
            });
        }

        // Permission prompt tool ("stdio" sends permission requests to the callback)
        if let Some(ref name) = options.permission_prompt_tool_name {
            args.push("--permission-prompt-tool".to_string());
            args.push(name.clone());
        } else if options.can_use_tool.is_some() {
            args.push("--permission-prompt-tool".to_string());
            args.push("stdio".to_string());
        }

        // MCP servers
        match &options.mcp_servers {
            McpServersConfig::Path(path) => {
                args.push("--mcp-config".to_string());
                args.push(path.to_string_lossy().to_string());
            }
            McpServersConfig::Map(servers) if !servers.is_empty() => {
                let servers = serde_json::to_value(servers).map_err(|e| {
                    ClaudeSDKError::configuration(format!("Failed to serialize MCP servers: {}", e))
                })?;
                args.push("--mcp-config".to_string());
                args.push(serde_json::json!({ "mcpServers": servers }).to_string());
            }
            _ => {}
        }

        // User
        if options.user.is_some() {
            return Err(ClaudeSDKError::configuration(
                "'user' is not supported: the CLI can only run as the current user",
            ));
        }

        // Settings
        if let Some(settings) = Self::build_settings(options)? {
            args.push("--settings".to_string());
            args.push(settings);
        }

        // Setting sources (without any, the CLI loads no settings files)
        let sources: Vec<&str> = options
            .setting_sources
            .iter()
            .flatten()
            .map(|source| match source {
                SettingSource::User => "user",
                SettingSource::Project => "project",
                SettingSource::Local => "local",
            })
            .collect();
        args.push("--setting-sources".to_string());
        args.push(sources.join(","));

        // Plugins
        for plugin in &options.plugins {
            if plugin.plugin_type != "local" {
                return Err(ClaudeSDKError::configuration(format!(
                    "Unsupported plugin type: {}",
                    plugin.plugin_type
                )));
            }
            args.push("--plugin-dir".to_string());
            args.push(plugin.path.clone());
        }

        // Additional directories
        for dir in &options.add_dirs {
            args.push("--add-dir".to_string());
            args.push(dir.to_string_lossy().to_string());
        }

        // Include partial messages
        if options.include_partial_messages {
            args.push("--include-partial-messages".to_string());
        }

        // Output format
        if let Some(ref format) = options.output_format {
            if format["type"] == "json_schema" && !format["schema"].is_null() {
                args.push("--json-schema".to_string());
                args.push(format["schema"].to_string());
            }
        }

        // Agents are sent via the initialize control request, not CLI args

        // Beta features
        if !options.betas.is_empty() {
            let betas: Vec<String> = options
                .betas
                .iter()
                .map(|beta| {
                    serde_json::to_string(beta)
                        .unwrap_or_else(|_| format!("{:?}", beta))
                        .trim_matches('"')
                        .to_string()
                })
                .collect();
            args.push("--betas".to_string());
            args.push(betas.join(","));
        }

        // Extra args
        for (key, value) in &options.extra_args {
            args.push(format!("--{}", key));
            if let Some(v) = value {
                args.push(v.clone());
            }
        }

        Ok(args)
    }

    /// Build the settings, which are JSON or the path of a JSON file.
    ///
    /// The sandbox settings are merged into them, as the CLI has no flag for those.
    fn build_settings(options: &ClaudeAgentOptions) -> Result<Option<String>> {
        let Some(ref sandbox) = options.sandbox else {
            return Ok(options.settings.clone());
        };

        let mut settings = match options.settings.as_deref().map(str::trim) {
            Some(json) if json.starts_with('{') => Self::parse_settings(json)?,
            Some(path) if std::path::Path::new(path).exists() => {
                let json = std::fs::read_to_string(path).map_err(|e| {
                    ClaudeSDKError::configuration(format!(
                        "Failed to read settings file '{}': {}",
                        path, e
                    ))
                })?;
                Self::parse_settings(&json)?
            }
            Some(path) => {
                warn!("Settings file not found: {}", path);
                serde_json::Map::new()
            }
            None => serde_json::Map::new(),
        };

        let sandbox = serde_json::to_value(sandbox).map_err(|e| {
            ClaudeSDKError::configuration(format!("Failed to serialize sandbox settings: {}", e))
        })?;
        settings.insert("sandbox".to_string(), sandbox);
        Ok(Some(serde_json::Value::Object(settings).to_string()))
    }

    fn parse_settings(json: &str) -> Result<serde_json::Map<String, serde_json::Value>> {
        serde_json::from_str(json).map_err(|e| {
            ClaudeSDKError::configuration(format!("Settings are not a JSON object: {}", e))
        })
    }

    /// Build the environment variables that the CLI gets on top of the inherited ones.
    fn build_env(options: &ClaudeAgentOptions) -> HashMap<String, String> {
        let mut env = options.env.clone();

        // Required SDK env vars
        env.insert("CLAUDE_SDK".to_string(), "true".to_string());

        // File checkpointing
        if options.enable_file_checkpointing {
            env.insert(
                "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING".to_string(),
                "true".to_string(),
            );
        }

        env
    }

    /// Start reading stdout in background task.
    fn spawn_stdout_reader(
        stdout: tokio::process::ChildStdout,
        max_buffer_size: usize,
    ) -> tokio::sync::mpsc::Receiver<Result<serde_json::Value>> {
        let (tx, rx) = tokio::sync::mpsc::channel(256);

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            // Enough to see that a line is too long: one byte more, and the newline
            let read_limit = (max_buffer_size as u64).saturating_add(2);

            loop {
                let mut line = Vec::new();
                match (&mut reader)
                    .take(read_limit)
                    .read_until(b'\n', &mut line)
                    .await
                {
                    Ok(1..) => {
                        let line = line.trim_ascii();
                        if line.is_empty() {
                            continue;
                        }
                        if line.len() > max_buffer_size {
                            let _ = tx
                                .send(Err(ClaudeSDKError::json_decode(format!(
                                    "JSON message exceeded maximum buffer size of {} bytes",
                                    max_buffer_size
                                ))))
                                .await;
                            break;
                        }
                        trace!(
                            "Received line from CLI: {:.200}",
                            String::from_utf8_lossy(line)
                        );

                        let result = match serde_json::from_slice(line) {
                            Ok(value) => Ok(value),
                            Err(e) => Err(ClaudeSDKError::json_decode_with_context(
                                "Failed to parse JSON from CLI",
                                Some(String::from_utf8_lossy(line).into_owned()),
                                None,
                                e,
                            )),
                        };

                        if tx.send(result).await.is_err() {
                            debug!("Stdout reader: receiver dropped");
                            break;
                        }
                    }
                    Ok(0) => {
                        debug!("Stdout reader: EOF received");
                        break;
                    }
                    Err(e) => {
                        let _ = tx
                            .send(Err(ClaudeSDKError::cli_connection_with_source(
                                "Failed to read from CLI stdout",
                                e,
                            )))
                            .await;
                        break;
                    }
                }
            }

            debug!("Stdout reader task finished");
        });

        rx
    }

    /// Start reading stderr in background task.
    fn spawn_stderr_reader(
        stderr: tokio::process::ChildStderr,
        callback: Option<Arc<dyn Fn(String) + Send + Sync>>,
    ) {
        tokio::spawn(async move {
            let reader = BufReader::new(stderr);
            let mut lines = reader.lines();

            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        trace!("CLI stderr: {}", line);
                        if let Some(ref cb) = callback {
                            cb(line);
                        }
                    }
                    Ok(None) => {
                        // EOF
                        break;
                    }
                    Err(e) => {
                        warn!("Error reading stderr: {}", e);
                        break;
                    }
                }
            }

            debug!("Stderr reader task finished");
        });
    }
}

#[async_trait]
impl Transport for SubprocessTransport {
    async fn connect(&mut self) -> Result<()> {
        debug!(
            "Starting CLI process: {} {:?}",
            self.cli_path.display(),
            self.args
        );

        let mut cmd = Command::new(&self.cli_path);
        cmd.args(&self.args)
            .envs(&self.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Some(ref cwd) = self.cwd {
            cmd.current_dir(cwd);
        }

        let mut child = cmd.spawn().map_err(|e| {
            let missing_cwd = self.cwd.as_ref().filter(|cwd| !cwd.exists());
            if let Some(cwd) = missing_cwd {
                ClaudeSDKError::cli_connection_with_source(
                    format!("Working directory does not exist: {}", cwd.display()),
                    e,
                )
            } else if e.kind() == std::io::ErrorKind::NotFound {
                ClaudeSDKError::cli_not_found(format!(
                    "Failed to start Claude CLI at '{}': {}",
                    self.cli_path.display(),
                    e
                ))
            } else {
                ClaudeSDKError::cli_connection_with_source(
                    format!("Failed to start Claude CLI: {}", e),
                    e,
                )
            }
        })?;

        // Take stdin and wrap in mutex
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ClaudeSDKError::cli_connection("Failed to open stdin to CLI process"))?;
        self.stdin = Some(Arc::new(Mutex::new(Some(stdin))));

        // Take stdout and start reader task
        let stdout = child.stdout.take().ok_or_else(|| {
            ClaudeSDKError::cli_connection("Failed to open stdout from CLI process")
        })?;
        self.stdout_rx = Some(Self::spawn_stdout_reader(stdout, self.max_buffer_size));

        // Take stderr and start reader task
        if let Some(stderr) = child.stderr.take() {
            Self::spawn_stderr_reader(stderr, self.stderr_callback.clone());
        }

        self.process = Some(child);
        self.ready = true;

        debug!("CLI process started successfully");
        Ok(())
    }

    async fn write(&self, data: &str) -> Result<()> {
        let stdin_arc = self
            .stdin
            .as_ref()
            .ok_or_else(|| ClaudeSDKError::cli_connection("Transport not connected"))?;

        let mut stdin_guard = stdin_arc.lock().await;
        let stdin = stdin_guard
            .as_mut()
            .ok_or_else(|| ClaudeSDKError::cli_connection("Stdin already closed"))?;

        trace!("Writing to CLI: {:.200}", data);

        stdin.write_all(data.as_bytes()).await.map_err(|e| {
            ClaudeSDKError::cli_connection_with_source("Failed to write to CLI stdin", e)
        })?;

        stdin.write_all(b"\n").await.map_err(|e| {
            ClaudeSDKError::cli_connection_with_source("Failed to write newline to CLI stdin", e)
        })?;

        stdin.flush().await.map_err(|e| {
            ClaudeSDKError::cli_connection_with_source("Failed to flush CLI stdin", e)
        })?;

        Ok(())
    }

    fn message_stream(&self) -> Pin<Box<dyn Stream<Item = Result<serde_json::Value>> + Send + '_>> {
        // The message_stream method from the Transport trait cannot be properly
        // implemented with &self because we need to take ownership of the channel.
        // Users should use take_stdout_rx() instead which takes &mut self.
        //
        // This returns an empty stream - the actual message stream is obtained
        // via take_stdout_rx() on SubprocessTransport directly.
        //
        // Note: If custom transport support is re-added in the future, this trait
        // method should be redesigned to use &mut self or an Arc-wrapped receiver.
        warn!("message_stream() called on SubprocessTransport - use take_stdout_rx() instead");
        Box::pin(futures::stream::empty())
    }

    async fn close(&mut self) -> Result<()> {
        self.ready = false;

        // Close stdin first
        if let Some(stdin) = self.stdin.take() {
            drop(stdin);
        }

        // Wait for process to exit or kill it
        if let Some(mut process) = self.process.take() {
            // Give it a moment to exit gracefully
            match tokio::time::timeout(std::time::Duration::from_secs(2), process.wait()).await {
                Ok(Ok(status)) => {
                    debug!("CLI process exited with status: {:?}", status);
                }
                Ok(Err(e)) => {
                    error!("Error waiting for CLI process: {}", e);
                }
                Err(_) => {
                    warn!("CLI process did not exit in time, killing");
                    let _ = process.kill().await;
                }
            }
        }

        Ok(())
    }

    async fn end_input(&self) -> Result<()> {
        // Drop the ChildStdin handle to send EOF to the process
        if let Some(stdin_arc) = &self.stdin {
            let mut guard = stdin_arc.lock().await;
            if let Some(mut stdin) = guard.take() {
                // Flush before dropping
                let _ = stdin.flush().await;
            }
        }
        Ok(())
    }

    fn is_ready(&self) -> bool {
        self.ready
    }
}

impl SubprocessTransport {
    /// Get the stdout receiver for message reading.
    pub fn take_stdout_rx(
        &mut self,
    ) -> Option<tokio::sync::mpsc::Receiver<Result<serde_json::Value>>> {
        self.stdout_rx.take()
    }

    /// Take the process handle, to wait for the exit without holding on to the transport.
    pub(crate) fn take_process(&mut self) -> Option<Child> {
        self.process.take()
    }

    /// Give the process handle back, so that [`close`](Transport::close) can end the process.
    pub(crate) fn restore_process(&mut self, process: Child) {
        self.process = Some(process);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_args_basic() {
        let options = ClaudeAgentOptions::default();
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(args.contains(&"--output-format".to_string()));
        assert!(args.contains(&"stream-json".to_string()));
        assert!(args.contains(&"--verbose".to_string()));
        assert!(args.contains(&"--input-format".to_string()));
    }

    #[test]
    fn test_build_args_with_model() {
        let options = ClaudeAgentOptions::new().with_model("claude-3-sonnet");
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(args.contains(&"--model".to_string()));
        assert!(args.contains(&"claude-3-sonnet".to_string()));
    }

    #[test]
    fn test_build_args_always_streaming() {
        let options = ClaudeAgentOptions::default();
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(args.contains(&"--input-format".to_string()));
        assert!(!args.contains(&"--print".to_string()));
        assert!(!args.contains(&"--agents".to_string()));
    }

    #[test]
    fn test_build_env() {
        let mut options = ClaudeAgentOptions::default();
        options
            .env
            .insert("CUSTOM_VAR".to_string(), "value".to_string());

        let env = SubprocessTransport::build_env(&options);

        assert_eq!(env.get("CLAUDE_SDK"), Some(&"true".to_string()));
        assert_eq!(env.get("CUSTOM_VAR"), Some(&"value".to_string()));
    }

    #[test]
    fn test_build_args_system_prompt_none() {
        let options = ClaudeAgentOptions::default();
        let args = SubprocessTransport::build_args(&options).unwrap();

        let sp_idx = args.iter().position(|a| a == "--system-prompt");
        assert!(sp_idx.is_some(), "Should have --system-prompt flag");
        assert_eq!(
            args[sp_idx.unwrap() + 1],
            "",
            "System prompt should be empty string"
        );
    }

    #[test]
    fn test_build_args_system_prompt_string() {
        let options = ClaudeAgentOptions::new().with_system_prompt("You are a pirate.");
        let args = SubprocessTransport::build_args(&options).unwrap();

        let sp_idx = args.iter().position(|a| a == "--system-prompt");
        assert!(sp_idx.is_some(), "Should have --system-prompt flag");
        assert_eq!(
            args[sp_idx.unwrap() + 1],
            "You are a pirate.",
            "System prompt should match"
        );
    }

    #[test]
    fn test_build_args_system_prompt_preset_no_append() {
        use crate::types::{SystemPromptConfig, SystemPromptPreset};

        let mut options = ClaudeAgentOptions::new();
        options.system_prompt = Some(SystemPromptConfig::Preset(SystemPromptPreset {
            preset_type: "preset".to_string(),
            preset: "claude_code".to_string(),
            append: None,
        }));
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(!args.contains(&"--system-prompt".to_string()));
        assert!(!args.contains(&"--append-system-prompt".to_string()));
    }

    #[test]
    fn test_build_args_system_prompt_preset_with_append() {
        use crate::types::{SystemPromptConfig, SystemPromptPreset};

        let mut options = ClaudeAgentOptions::new();
        options.system_prompt = Some(SystemPromptConfig::Preset(SystemPromptPreset {
            preset_type: "preset".to_string(),
            preset: "claude_code".to_string(),
            append: Some("Be concise.".to_string()),
        }));
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(!args.contains(&"--system-prompt".to_string()));

        let append_idx = args.iter().position(|a| a == "--append-system-prompt");
        assert!(append_idx.is_some());
        assert_eq!(args[append_idx.unwrap() + 1], "Be concise.");
    }

    #[test]
    fn test_build_args_agents_not_in_cli_args() {
        use crate::types::AgentDefinition;

        let mut options = ClaudeAgentOptions::new();
        options.agents = Some(std::collections::HashMap::from([(
            "test_agent".to_string(),
            AgentDefinition {
                description: "Test".to_string(),
                prompt: "Do stuff".to_string(),
                tools: None,
                model: None,
            },
        )]));
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(!args.contains(&"--agents".to_string()));
    }

    // ====================================================================
    // ThinkingConfig → CLI args tests
    // ====================================================================

    #[test]
    fn test_build_args_thinking_adaptive_default() {
        let options =
            ClaudeAgentOptions::new().with_thinking(crate::types::ThinkingConfig::Adaptive);
        let args = SubprocessTransport::build_args(&options).unwrap();

        let idx = args
            .iter()
            .position(|a| a == "--max-thinking-tokens")
            .expect("Should have --max-thinking-tokens");
        assert_eq!(args[idx + 1], "32000");
    }

    #[test]
    fn test_build_args_thinking_adaptive_preserves_explicit_tokens() {
        let mut options =
            ClaudeAgentOptions::new().with_thinking(crate::types::ThinkingConfig::Adaptive);
        options.max_thinking_tokens = Some(16000);
        let args = SubprocessTransport::build_args(&options).unwrap();

        let idx = args
            .iter()
            .position(|a| a == "--max-thinking-tokens")
            .expect("Should have --max-thinking-tokens");
        assert_eq!(
            args[idx + 1],
            "16000",
            "Adaptive should preserve explicit max_thinking_tokens"
        );
    }

    #[test]
    fn test_build_args_thinking_enabled_overrides_tokens() {
        let mut options =
            ClaudeAgentOptions::new().with_thinking(crate::types::ThinkingConfig::Enabled {
                budget_tokens: 50000,
            });
        options.max_thinking_tokens = Some(16000);
        let args = SubprocessTransport::build_args(&options).unwrap();

        let idx = args
            .iter()
            .position(|a| a == "--max-thinking-tokens")
            .expect("Should have --max-thinking-tokens");
        assert_eq!(
            args[idx + 1],
            "50000",
            "Enabled should override max_thinking_tokens"
        );
    }

    #[test]
    fn test_build_args_thinking_disabled() {
        let options =
            ClaudeAgentOptions::new().with_thinking(crate::types::ThinkingConfig::Disabled);
        let args = SubprocessTransport::build_args(&options).unwrap();

        let idx = args
            .iter()
            .position(|a| a == "--max-thinking-tokens")
            .expect("Should have --max-thinking-tokens");
        assert_eq!(args[idx + 1], "0", "Disabled should set tokens to 0");
    }

    #[test]
    fn test_build_args_legacy_max_thinking_tokens() {
        let mut options = ClaudeAgentOptions::new();
        options.max_thinking_tokens = Some(8000);
        let args = SubprocessTransport::build_args(&options).unwrap();

        let idx = args
            .iter()
            .position(|a| a == "--max-thinking-tokens")
            .expect("Should have --max-thinking-tokens");
        assert_eq!(args[idx + 1], "8000");
    }

    #[test]
    fn test_build_args_no_thinking_no_tokens() {
        let options = ClaudeAgentOptions::new();
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(
            !args.contains(&"--max-thinking-tokens".to_string()),
            "Should not have --max-thinking-tokens when neither thinking nor max_thinking_tokens set"
        );
    }

    // ====================================================================
    // Effort → CLI args tests
    // ====================================================================

    #[test]
    fn test_build_args_effort() {
        let options = ClaudeAgentOptions::new().with_effort(crate::types::Effort::High);
        let args = SubprocessTransport::build_args(&options).unwrap();

        let idx = args
            .iter()
            .position(|a| a == "--effort")
            .expect("Should have --effort flag");
        assert_eq!(args[idx + 1], "high");
    }

    #[test]
    fn test_build_args_effort_all_variants() {
        for (effort, expected) in [
            (crate::types::Effort::Low, "low"),
            (crate::types::Effort::Medium, "medium"),
            (crate::types::Effort::High, "high"),
            (crate::types::Effort::Max, "max"),
        ] {
            let options = ClaudeAgentOptions::new().with_effort(effort);
            let args = SubprocessTransport::build_args(&options).unwrap();

            let idx = args
                .iter()
                .position(|a| a == "--effort")
                .expect("Should have --effort flag");
            assert_eq!(args[idx + 1], expected);
        }
    }

    #[test]
    fn test_build_args_no_effort() {
        let options = ClaudeAgentOptions::new();
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert!(
            !args.contains(&"--effort".to_string()),
            "Should not have --effort when not set"
        );
    }

    // ====================================================================
    // Flags that Python SDK 0.1.39 sends
    // ====================================================================

    fn value_of<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        let index = args.iter().position(|arg| arg == flag)?;
        Some(&args[index + 1])
    }

    fn sandbox() -> SandboxSettings {
        SandboxSettings {
            enabled: true,
            ..Default::default()
        }
    }

    fn settings_with(sandbox: SandboxSettings, settings: Option<String>) -> serde_json::Value {
        let mut options = ClaudeAgentOptions::new();
        options.sandbox = Some(sandbox);
        options.settings = settings;
        let args = SubprocessTransport::build_args(&options).unwrap();
        serde_json::from_str(value_of(&args, "--settings").unwrap()).unwrap()
    }

    #[test]
    fn test_build_args_tool_lists_are_comma_separated() {
        let mut options = ClaudeAgentOptions::new();
        options.allowed_tools = vec!["Read".to_string(), "Bash(ls:*)".to_string()];
        options.disallowed_tools = vec!["Write".to_string(), "Edit".to_string()];
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert_eq!(value_of(&args, "--allowedTools"), Some("Read,Bash(ls:*)"));
        assert_eq!(value_of(&args, "--disallowedTools"), Some("Write,Edit"));
    }

    #[test]
    fn test_build_args_tools() {
        for (tools, expected) in [
            (
                ToolsConfig::List(vec!["Read".to_string(), "Edit".to_string()]),
                "Read,Edit",
            ),
            (ToolsConfig::List(vec![]), ""),
            (
                ToolsConfig::Preset(ToolsPreset {
                    preset_type: "preset".to_string(),
                    preset: "claude_code".to_string(),
                }),
                "default",
            ),
        ] {
            let mut options = ClaudeAgentOptions::new();
            options.tools = Some(tools);
            let args = SubprocessTransport::build_args(&options).unwrap();

            assert_eq!(value_of(&args, "--tools"), Some(expected));
        }
    }

    #[test]
    fn test_build_args_mcp_servers() {
        let mut options = ClaudeAgentOptions::new();
        options.mcp_servers = McpServersConfig::Map(HashMap::from([(
            "docs".to_string(),
            McpServerConfig::Http(McpHttpServerConfig {
                server_type: "http".to_string(),
                url: "http://localhost:1/mcp".to_string(),
                headers: HashMap::new(),
            }),
        )]));
        let args = SubprocessTransport::build_args(&options).unwrap();

        let config: serde_json::Value =
            serde_json::from_str(value_of(&args, "--mcp-config").unwrap()).unwrap();
        assert_eq!(
            config,
            serde_json::json!({
                "mcpServers": {"docs": {"type": "http", "url": "http://localhost:1/mcp"}}
            })
        );
    }

    #[test]
    fn test_build_args_setting_sources() {
        for (sources, expected) in [
            (None, ""),
            (Some(vec![]), ""),
            (
                Some(vec![SettingSource::User, SettingSource::Project]),
                "user,project",
            ),
        ] {
            let mut options = ClaudeAgentOptions::new();
            options.setting_sources = sources;
            let args = SubprocessTransport::build_args(&options).unwrap();

            assert_eq!(value_of(&args, "--setting-sources"), Some(expected));
        }
    }

    #[test]
    fn test_file_checkpointing_is_an_environment_variable() {
        let mut options = ClaudeAgentOptions::new();
        let variable = "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING";
        options.enable_file_checkpointing = true;

        let args = SubprocessTransport::build_args(&options).unwrap();
        let env = SubprocessTransport::build_env(&options);

        assert!(!args.iter().any(|arg| arg.contains("checkpointing")));
        assert_eq!(env.get(variable).map(String::as_str), Some("true"));
    }

    #[test]
    fn test_build_args_sandbox_becomes_settings() {
        assert_eq!(settings_with(sandbox(), None)["sandbox"]["enabled"], true);
    }

    #[test]
    fn test_build_args_sandbox_is_merged_into_settings_json() {
        let settings = settings_with(sandbox(), Some(r#" {"model": "opus"} "#.to_string()));

        assert_eq!(settings["model"], "opus");
        assert_eq!(settings["sandbox"]["enabled"], true);
    }

    #[test]
    fn test_build_args_sandbox_is_merged_into_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"model": "opus"}"#).unwrap();

        let settings = settings_with(sandbox(), Some(path.display().to_string()));

        assert_eq!(settings["model"], "opus");
        assert_eq!(settings["sandbox"]["enabled"], true);
    }

    #[test]
    fn test_build_args_sandbox_with_unusable_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(
            settings_with(sandbox(), Some(path.display().to_string()))["sandbox"]["enabled"],
            true
        );

        for content in ["not json", "[]"] {
            std::fs::write(&path, content).unwrap();
            let mut options = ClaudeAgentOptions::new();
            options.sandbox = Some(sandbox());
            options.settings = Some(path.display().to_string());

            assert!(matches!(
                SubprocessTransport::build_args(&options),
                Err(ClaudeSDKError::Configuration { .. })
            ));
        }
    }

    #[test]
    fn test_build_args_output_format() {
        let mut options = ClaudeAgentOptions::new();
        options.output_format = Some(serde_json::json!({
            "type": "json_schema",
            "schema": {"type": "object"}
        }));
        let args = SubprocessTransport::build_args(&options).unwrap();
        assert_eq!(
            value_of(&args, "--json-schema"),
            Some(r#"{"type":"object"}"#)
        );

        options.output_format = Some(serde_json::json!({"type": "text"}));
        let args = SubprocessTransport::build_args(&options).unwrap();
        assert_eq!(value_of(&args, "--json-schema"), None);
    }

    #[test]
    fn test_build_args_betas() {
        let mut options = ClaudeAgentOptions::new();
        options.betas = vec![SdkBeta::Context1m, SdkBeta::Context1m];
        let args = SubprocessTransport::build_args(&options).unwrap();

        assert_eq!(
            value_of(&args, "--betas"),
            Some("context-1m-2025-08-07,context-1m-2025-08-07")
        );
    }

    #[test]
    fn test_build_args_permission_prompt_tool() {
        let mut options = ClaudeAgentOptions::new();
        let args = SubprocessTransport::build_args(&options).unwrap();
        assert_eq!(value_of(&args, "--permission-prompt-tool"), None);

        options.permission_prompt_tool_name = Some("mcp__auth__prompt".to_string());
        let args = SubprocessTransport::build_args(&options).unwrap();
        assert_eq!(
            value_of(&args, "--permission-prompt-tool"),
            Some("mcp__auth__prompt")
        );

        let options = ClaudeAgentOptions::new()
            .with_can_use_tool(|_, _, _| async { PermissionResult::allow() });
        let args = SubprocessTransport::build_args(&options).unwrap();
        assert_eq!(value_of(&args, "--permission-prompt-tool"), Some("stdio"));
    }

    #[test]
    fn test_build_args_plugins() {
        let mut options = ClaudeAgentOptions::new();
        options.plugins = vec![SdkPluginConfig {
            plugin_type: "local".to_string(),
            path: "/plugins/demo".to_string(),
        }];
        let args = SubprocessTransport::build_args(&options).unwrap();
        assert_eq!(value_of(&args, "--plugin-dir"), Some("/plugins/demo"));

        options.plugins[0].plugin_type = "remote".to_string();
        assert!(matches!(
            SubprocessTransport::build_args(&options),
            Err(ClaudeSDKError::Configuration { .. })
        ));
    }

    #[test]
    fn test_build_args_user_is_refused() {
        let mut options = ClaudeAgentOptions::new();
        options.user = Some("somebody".to_string());

        assert!(matches!(
            SubprocessTransport::build_args(&options),
            Err(ClaudeSDKError::Configuration { .. })
        ));
    }
}

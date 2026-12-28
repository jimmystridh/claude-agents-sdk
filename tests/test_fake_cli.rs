//! Tests that run the SDK against a stand-in CLI.
//!
//! The stand-in is a shell script that speaks the control protocol. The real
//! `claude` is never started.

#![cfg(unix)]

use claude_agents_sdk::{
    query, query_all, query_result, ClaudeAgentOptions, ClaudeClient, ClaudeSDKError, HookEvent,
    HookInput, HookMatcher, HookOutput, Message, PermissionResult, SyncHookOutput,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio_stream::StreamExt;

const HELPERS: &str = r#"
say() { printf '%s\n' "$1"; }
ask() { say '{"type":"control_request","request_id":"ask_1","request":'"$1"'}'; }
show_reply() { read -r reply; say '{"type":"system","subtype":"reply","data":'"$reply"'}'; }
send_result() {
    say '{"type":"result","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":'"$1"',"num_turns":1,"session_id":"s"}'
}
finish() { send_result false; cat > /dev/null; }
answer_initialize() {
    read -r initialize
    id=${initialize#*'"request_id":"'}
    id=${id%%'"'*}
    say '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'","response":{}}}'
}
"#;

const ASK_TO_RUN_LS: &str =
    r#"ask '{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}'"#;

fn options_for(script: &str) -> ClaudeAgentOptions {
    let mut options = ClaudeAgentOptions::new();
    options.cli_path =
        Some(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake_cli.sh").into());
    options.env.insert(
        "FAKE_CLI_SCRIPT".to_string(),
        format!("{HELPERS}\n{script}"),
    );
    options
}

/// Fails a test that would otherwise hang.
async fn before_deadline<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), work)
        .await
        .expect("the SDK should not hang")
}

/// Sends one message with a client and collects what comes back, up to the result.
async fn converse(options: ClaudeAgentOptions) -> Vec<Message> {
    before_deadline(async {
        let mut client = ClaudeClient::new(Some(options));
        client.connect().await.unwrap();
        client.query("Hello").await.unwrap();

        let mut messages = Vec::new();
        {
            let mut stream = client.receive_messages();
            while let Some(message) = stream.next().await {
                let message = message.unwrap();
                let done = message.is_result();
                messages.push(message);
                if done {
                    break;
                }
            }
        }
        client.disconnect().await.unwrap();
        messages
    })
    .await
}

/// The control response that the stand-in got to its request.
fn reply_in(messages: &[Message]) -> Value {
    messages
        .iter()
        .find_map(|message| match message {
            Message::System(system) if system.subtype == "reply" => {
                Some(system.data["response"].clone())
            }
            _ => None,
        })
        .expect("the CLI should get a reply")
}

#[tokio::test]
async fn withdrawing_a_request_drops_only_its_callback_and_sends_no_answer() {
    let script = r#"answer_initialize
        ask '{"subtype":"can_use_tool","tool_name":"First","input":{}}'
        say '{"type":"control_request","request_id":"other","request":{"subtype":"can_use_tool","tool_name":"Second","input":{}}}'
        read -r stop
        say '{"type":"control_cancel_request","request_id":"ask_1"}'
        id=${stop#*'"request_id":"'}
        id=${id%%'"'*}
        say '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'","response":{}}}'
        show_reply; finish"#;
    let (started, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let options = options_for(script).with_can_use_tool(move |tool, _, _| {
        let (answer, wait) = tokio::sync::oneshot::channel();
        started.send((tool, answer)).unwrap();
        async move { wait.await.unwrap() }
    });
    before_deadline(async {
        let mut client = ClaudeClient::new(Some(options));
        client.connect().await.unwrap();
        let mut pending = HashMap::new();
        for _ in 0..2 {
            let (tool, answer) = requests.recv().await.unwrap();
            pending.insert(tool, answer);
        }
        client.stop_task("first").await.unwrap();
        pending.get_mut("First").unwrap().closed().await;
        pending
            .remove("Second")
            .unwrap()
            .send(PermissionResult::allow())
            .unwrap();
        let message = client.receive_messages().next().await.unwrap().unwrap();
        assert_eq!(reply_in(&[message])["request_id"], "other");
        client.disconnect().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn send_task_message_only_addresses_the_chosen_agent() {
    let options = options_for(
        r#"answer_initialize
        read -r msg
        case "$msg" in *'"subtype":"send_task_message"'*) ;; *) exit 9 ;; esac
        case "$msg" in *'"message":"focus"'*) ;; *) exit 9 ;; esac
        case "$msg" in *'"task_id":"review"'*) ;; *) exit 9 ;; esac
        id=${msg#*'"request_id":"'}
        id=${id%%'"'*}
        say '{"type":"control_response","response":{"subtype":"error","request_id":"'"$id"'","error":"task finished"}}'
        answer_initialize
        case "$initialize" in *'"subtype":"send_task_message"'*'"task_id":"other"'*) ;; *) exit 9 ;; esac"#,
    );
    before_deadline(async {
        let mut client = ClaudeClient::new(Some(options));
        client.connect().await.unwrap();
        assert!(client.send_task_message("", "go").await.is_err());
        assert!(client.send_task_message("task", " ").await.is_err());
        let error = client
            .send_task_message("review", "focus")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("task finished"));
        client.send_task_message("other", "continue").await.unwrap();
        client.disconnect().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn stop_task_targets_one_task_and_reports_rejection_without_interrupting() {
    let options = options_for(
        r#"answer_initialize
        read -r stop
        case "$stop" in *'"subtype":"stop_task"'*'"task_id":"review/one"'*) ;; *) exit 9 ;; esac
        id=${stop#*'"request_id":"'}
        id=${id%%'"'*}
        say '{"type":"control_response","response":{"subtype":"error","request_id":"'"$id"'","error":"task finished"}}'
        answer_initialize
        case "$initialize" in *'"subtype":"stop_task"'*'"task_id":"review/two"'*) ;; *) exit 9 ;; esac
        read -r prompt
        case "$prompt" in *'"type":"user"'*) finish ;; *) exit 9 ;; esac"#,
    );
    before_deadline(async {
        let mut client = ClaudeClient::new(Some(options));
        client.connect().await.unwrap();
        assert!(client.stop_task("").await.is_err());
        let error = client.stop_task("review/one").await.unwrap_err();
        assert!(error.to_string().contains("task finished"));
        client.stop_task("review/two").await.unwrap();
        client.query("continue").await.unwrap();
        assert!(client
            .receive_messages()
            .next()
            .await
            .unwrap()
            .unwrap()
            .is_result());
        client.disconnect().await.unwrap();
    })
    .await
}

// ============================================================================
// Permission requests
// ============================================================================

#[tokio::test]
async fn test_permission_request_without_callback_is_refused() {
    let script = format!("answer_initialize; read -r prompt; {ASK_TO_RUN_LS}; show_reply; finish");

    let reply = reply_in(&converse(options_for(&script)).await);

    assert_eq!(reply["subtype"], "error");
    assert_eq!(reply["request_id"], "ask_1");
    assert!(reply["error"]
        .as_str()
        .unwrap()
        .contains("canUseTool callback is not provided"));
}

#[tokio::test]
async fn test_can_use_tool_makes_the_cli_ask() {
    let script = format!(
        r#"case " $* " in *" --permission-prompt-tool stdio "*) ;; *) exit 9 ;; esac
        answer_initialize; read -r prompt; {ASK_TO_RUN_LS}; show_reply; finish"#
    );
    let options = options_for(&script)
        .with_can_use_tool(|_, _, _| async { PermissionResult::deny_with_message("not today") });

    let reply = reply_in(&converse(options).await);

    assert_eq!(reply["subtype"], "success");
    assert_eq!(reply["response"]["behavior"], "deny");
    assert_eq!(reply["response"]["message"], "not today");
}

#[tokio::test]
async fn test_allowed_tool_gets_its_original_input_back() {
    let script = format!("answer_initialize; read -r prompt; {ASK_TO_RUN_LS}; show_reply; finish");
    let options =
        options_for(&script).with_can_use_tool(|_, _, _| async { PermissionResult::allow() });

    let reply = reply_in(&converse(options).await);

    assert_eq!(
        reply["response"],
        json!({"behavior": "allow", "updatedInput": {"command": "ls"}})
    );
}

#[tokio::test]
async fn test_messages_arrive_while_a_callback_runs() {
    let script = format!(
        r#"answer_initialize; read -r prompt; {ASK_TO_RUN_LS}
        say '{{"type":"system","subtype":"meanwhile"}}'
        show_reply; finish"#
    );
    let message_seen = Arc::new(Notify::new());
    let callback_may_finish = Arc::clone(&message_seen);
    let options = options_for(&script).with_can_use_tool(move |_, _, _| {
        let callback_may_finish = Arc::clone(&callback_may_finish);
        async move {
            callback_may_finish.notified().await;
            PermissionResult::allow()
        }
    });

    before_deadline(async {
        let mut client = ClaudeClient::new(Some(options));
        client.connect().await.unwrap();
        client.query("Hello").await.unwrap();

        let mut subtypes = Vec::new();
        {
            let mut stream = client.receive_messages();
            while let Some(Ok(Message::System(system))) = stream.next().await {
                message_seen.notify_one();
                subtypes.push(system.subtype);
            }
        }
        client.disconnect().await.unwrap();
        assert_eq!(subtypes, ["meanwhile", "reply"]);
    })
    .await;
}

#[tokio::test]
async fn test_panicking_callback_is_answered_with_an_error() {
    let script = format!("answer_initialize; read -r prompt; {ASK_TO_RUN_LS}; show_reply; finish");
    let options = options_for(&script).with_can_use_tool(|tool_name, _, _| async move {
        assert_ne!(tool_name, "Bash", "this callback panics on purpose");
        PermissionResult::allow()
    });

    let reply = reply_in(&converse(options).await);

    assert_eq!(reply["subtype"], "error");
}

// ============================================================================
// Hooks and other control requests
// ============================================================================

#[tokio::test]
async fn test_registered_hook_is_called() {
    let script = r#"
        answer_initialize; read -r prompt
        callback_id=${initialize#*'"hookCallbackIds":['}
        callback_id=${callback_id%%']'*}
        ask '{"subtype":"hook_callback","callback_id":'"$callback_id"',"tool_use_id":"tu_1","input":{"hook_event_name":"PreToolUse","session_id":"s","transcript_path":"/t","cwd":"/","tool_name":"Bash","tool_input":{}}}'
        show_reply; finish"#;
    let mut options = options_for(script);
    options.hooks = Some(HashMap::from([(
        HookEvent::PreToolUse,
        vec![HookMatcher {
            matcher: Some("Bash".to_string()),
            hooks: vec![Arc::new(|input, tool_use_id, _| {
                Box::pin(async move {
                    let HookInput::PreToolUse(input) = input else {
                        panic!("Expected PreToolUse input");
                    };
                    HookOutput::Sync(SyncHookOutput {
                        system_message: Some(format!(
                            "{} {}",
                            input.tool_name,
                            tool_use_id.unwrap()
                        )),
                        ..Default::default()
                    })
                })
            })],
            timeout: None,
        }],
    )]));

    let reply = reply_in(&converse(options).await);

    assert_eq!(reply["response"], json!({"systemMessage": "Bash tu_1"}));
}

#[tokio::test]
async fn test_unknown_hook_callback_is_answered_with_an_error() {
    let script = r#"
        answer_initialize; read -r prompt
        ask '{"subtype":"hook_callback","callback_id":"nobody","tool_use_id":null,"input":{}}'
        show_reply; finish"#;

    let reply = reply_in(&converse(options_for(script)).await);

    assert_eq!(reply["subtype"], "error");
    assert!(reply["error"].as_str().unwrap().contains("nobody"));
}

#[tokio::test]
async fn test_unsupported_control_requests_are_answered_with_an_error() {
    for subtype in ["added_in_a_later_cli", "interrupt"] {
        let script = format!(
            r#"answer_initialize; read -r prompt
            ask '{{"subtype":"{subtype}"}}'
            show_reply; finish"#
        );

        let reply = reply_in(&converse(options_for(&script)).await);

        assert_eq!(reply["subtype"], "error", "{subtype}");
        assert_eq!(reply["request_id"], "ask_1", "{subtype}");
    }
}

// ============================================================================
// Exit codes
// ============================================================================

fn exit_code_of(error: &ClaudeSDKError) -> Option<i32> {
    match error {
        ClaudeSDKError::Process { exit_code, .. } => *exit_code,
        other => panic!("Expected a process error, got: {other}"),
    }
}

#[tokio::test]
async fn test_crash_during_a_query_reports_the_exit_code() {
    let script = r#"
        answer_initialize; read -r prompt
        say '{"type":"system","subtype":"working"}'
        exit 3"#;

    let items: Vec<_> = before_deadline(async {
        let stream = query("Hello", Some(options_for(script))).await.unwrap();
        stream.collect().await
    })
    .await;

    assert_eq!(items.len(), 2);
    assert!(items[0].is_ok());
    assert_eq!(exit_code_of(items[1].as_ref().unwrap_err()), Some(3));
}

#[tokio::test]
async fn test_crash_by_signal_is_an_error() {
    let script = "answer_initialize; read -r prompt; kill -9 $$";

    let result = before_deadline(query_all("Hello", Some(options_for(script)))).await;

    let error = result.unwrap_err();
    assert_eq!(exit_code_of(&error), None);
    assert!(error.to_string().contains("signal"));
}

#[tokio::test]
async fn test_crash_at_startup_reports_the_exit_code() {
    let result = before_deadline(query("Hello", Some(options_for("exit 4")))).await;

    assert_eq!(exit_code_of(&result.err().unwrap()), Some(4));
}

#[tokio::test]
async fn test_request_fails_when_the_cli_exits_without_answering() {
    before_deadline(async {
        let mut client = ClaudeClient::new(Some(options_for(
            "answer_initialize; read -r interrupt; exit 0",
        )));
        client.connect().await.unwrap();

        let error = client.interrupt().await.unwrap_err();

        assert!(matches!(error, ClaudeSDKError::CLIConnection { .. }));
    })
    .await;
}

#[tokio::test]
async fn test_clean_exit_ends_the_stream_without_an_error() {
    let script = "answer_initialize; read -r prompt; send_result false; exit 0";

    let messages = before_deadline(query_all("Hello", Some(options_for(script))))
        .await
        .unwrap();

    assert_eq!(messages.len(), 1);
}

#[tokio::test]
async fn test_result_is_kept_when_the_cli_then_exits_with_an_error() {
    let script = "answer_initialize; read -r prompt; send_result true; exit 1";

    let messages = before_deadline(query_all("Hello", Some(options_for(script))))
        .await
        .unwrap();
    let (_, result) = before_deadline(query_result("Hello", Some(options_for(script))))
        .await
        .unwrap();

    assert_eq!(messages.len(), 1);
    assert!(messages[0].as_result().unwrap().is_error);
    assert!(result.is_error);
}

#[tokio::test]
async fn test_result_without_is_error_doesnt_count_as_a_success() {
    let script = r#"
        answer_initialize; read -r prompt
        say '{"type":"result","subtype":"success","duration_ms":1,"duration_api_ms":1,"num_turns":1,"session_id":"s"}'
        cat > /dev/null"#;
    let options =
        || options_for(script).with_can_use_tool(|_, _, _| async { PermissionResult::allow() });

    let one_shot = before_deadline(query_result("Hello", Some(options()))).await;
    let conversation = before_deadline(async {
        let mut client = ClaudeClient::new(Some(options()));
        client.connect().await.unwrap();
        client.query("Hello").await.unwrap();
        client.receive_response().await
    })
    .await;

    for error in [one_shot.unwrap_err(), conversation.unwrap_err()] {
        assert!(error.to_string().contains("'is_error'"), "{error}");
    }
}

// ============================================================================
// Transport
// ============================================================================

#[tokio::test]
async fn test_message_over_max_buffer_size_is_an_error() {
    let script = r#"
        answer_initialize; read -r prompt
        say '{"type":"system","subtype":"small"}'
        say '{"type":"system","subtype":"'"$(head -c 5000 /dev/zero | tr '\0' x)"'"}'
        finish"#;
    let mut options = options_for(script);
    options.max_buffer_size = Some(1000);

    let items: Vec<_> = before_deadline(async {
        let stream = query("Hello", Some(options)).await.unwrap();
        stream.collect().await
    })
    .await;

    assert_eq!(items.len(), 2);
    assert!(items[0].is_ok());
    match items[1].as_ref().unwrap_err() {
        ClaudeSDKError::JSONDecode { message, .. } => {
            assert!(message.contains("maximum buffer size of 1000 bytes"));
        }
        other => panic!("Expected a JSON decode error, got: {other}"),
    }
}

#[tokio::test]
async fn test_blank_lines_are_skipped() {
    let script = r#"answer_initialize; read -r prompt; say ''; say '  '; finish"#;

    let messages = converse(options_for(script)).await;

    assert_eq!(messages.len(), 1);
}

fn log_everything() -> tracing::subscriber::DefaultGuard {
    tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(std::io::sink)
            .finish(),
    )
}

/// Texts of three-byte characters, of which at least two have a character across
/// any given byte.
fn wide_texts() -> [String; 3] {
    ["", "x", "xx"].map(|padding| format!("{padding}{}", "€".repeat(100)))
}

#[tokio::test]
async fn test_trace_logging_of_wide_characters_from_the_cli() {
    let _guard = log_everything();
    let mut script = "answer_initialize; read -r prompt\n".to_string();
    for text in wide_texts() {
        script.push_str(&format!(
            "say '{{\"type\":\"system\",\"subtype\":\"{text}\"}}'\n"
        ));
    }
    script.push_str("finish");

    let messages = converse(options_for(&script)).await;

    assert_eq!(messages.len(), 4);
}

#[tokio::test]
async fn test_trace_logging_of_wide_characters_to_the_cli() {
    let _guard = log_everything();

    before_deadline(async {
        let mut client = ClaudeClient::new(Some(options_for("answer_initialize; cat > /dev/null")));
        client.connect().await.unwrap();
        for text in wide_texts() {
            client.query(&text).await.unwrap();
        }
        client.disconnect().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn test_missing_working_directory_is_named() {
    let options = options_for("exit 0").with_cwd("/no/such/directory");

    let error = before_deadline(query("Hello", Some(options)))
        .await
        .err()
        .unwrap();

    assert!(matches!(error, ClaudeSDKError::CLIConnection { .. }));
    assert!(error
        .to_string()
        .contains("Working directory does not exist: /no/such/directory"));
}

#[test]
fn test_environment_variable_that_is_not_unicode() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "test_clean_exit_ends_the_stream_without_an_error",
        ])
        .env("NOT_UNICODE", std::ffi::OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

// ============================================================================
// In-process tools
// ============================================================================

#[cfg(feature = "mcp")]
mod in_process_tools {
    use super::*;
    use claude_agents_sdk::mcp::{
        create_sdk_mcp_server, McpSdkServerConfig, SdkMcpTool, ToolAnnotations, ToolContent,
        ToolInputSchema, ToolResult,
    };
    use claude_agents_sdk::{McpServerConfig, McpServersConfig, McpStdioServerConfig};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn server(tools: Vec<SdkMcpTool>) -> McpSdkServerConfig {
        create_sdk_mcp_server("calculator", "2.0.0", tools).0
    }

    fn add_tool() -> SdkMcpTool {
        SdkMcpTool::new(
            "add",
            "Add two numbers",
            ToolInputSchema::object()
                .number_property("a", "First number")
                .number_property("b", "Second number")
                .required_property("a")
                .required_property("b"),
            |input| async move {
                let sum = input["a"].as_f64().unwrap() + input["b"].as_f64().unwrap();
                ToolResult::text(sum.to_string())
            },
        )
    }

    /// A tool without arguments that always gives the same result.
    fn constant_tool(name: &str, result: ToolResult) -> SdkMcpTool {
        SdkMcpTool::new(name, "", ToolInputSchema::object(), move |_| {
            let result = result.clone();
            async move { result }
        })
    }

    fn options_with(script: &str, server: McpSdkServerConfig) -> ClaudeAgentOptions {
        let mut options = options_for(script);
        options.mcp_servers = McpServersConfig::Map(HashMap::from([(
            "calc".to_string(),
            McpServerConfig::Sdk(server),
        )]));
        options
    }

    fn ask_server(server_name: &str, message: &Value) -> String {
        let request =
            json!({"subtype": "mcp_message", "server_name": server_name, "message": message});
        format!("ask '{request}'")
    }

    /// The JSON-RPC answer that the stand-in gets from the server `calc`.
    async fn answer_to(server: McpSdkServerConfig, message: Value) -> Value {
        let script = format!(
            "answer_initialize; read -r prompt; {}; show_reply; finish",
            ask_server("calc", &message)
        );

        let reply = reply_in(&converse(options_with(&script, server)).await);

        assert_eq!(reply["subtype"], "success");
        reply["response"]["mcp_response"].clone()
    }

    async fn call(server: McpSdkServerConfig, params: Value) -> Value {
        let message = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params});
        let answer = answer_to(server, message).await;
        assert_eq!(answer["jsonrpc"], "2.0");
        assert_eq!(answer["id"], 7);
        answer
    }

    fn error_result(text: &str) -> Value {
        json!({"content": [{"type": "text", "text": text}], "isError": true})
    }

    #[tokio::test]
    async fn test_cli_is_told_about_the_servers() {
        let script = r#"
            while [ "$1" != --mcp-config ]; do shift; done
            answer_initialize; read -r prompt
            say '{"type":"system","subtype":"config","data":'"$2"'}'
            finish"#;
        let mut options = options_with(script, server(vec![add_tool()]));
        let McpServersConfig::Map(servers) = &mut options.mcp_servers else {
            panic!("Expected a map of servers");
        };
        servers.insert(
            "files".to_string(),
            McpServerConfig::Stdio(McpStdioServerConfig {
                server_type: "stdio".to_string(),
                command: "file-server".to_string(),
                args: Vec::new(),
                env: HashMap::new(),
            }),
        );

        let messages = converse(options).await;

        let Message::System(system) = &messages[0] else {
            panic!("Expected the configuration");
        };
        assert_eq!(
            system.data,
            json!({"mcpServers": {
                "calc": {"type": "sdk", "name": "calculator"},
                "files": {"type": "stdio", "command": "file-server"},
            }})
        );
    }

    #[tokio::test]
    async fn test_handshake() {
        let initialize = json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}}
        });
        let answer = answer_to(server(vec![add_tool()]), initialize).await;
        assert_eq!(
            answer,
            json!({"jsonrpc": "2.0", "id": 0, "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "calculator", "version": "2.0.0"},
            }})
        );

        let ping = json!({"jsonrpc": "2.0", "id": "p", "method": "ping"});
        assert_eq!(
            answer_to(server(vec![]), ping).await,
            json!({"jsonrpc": "2.0", "id": "p", "result": {}})
        );
    }

    #[tokio::test]
    async fn test_notifications_are_only_acknowledged() {
        for method in ["notifications/initialized", "notifications/cancelled"] {
            let answer = answer_to(server(vec![]), json!({"jsonrpc": "2.0", "method": method}));

            assert_eq!(answer.await, json!({"jsonrpc": "2.0", "result": {}}));
        }
    }

    #[tokio::test]
    async fn test_servers_are_reachable_before_the_session_is_initialized() {
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
        let script = format!(
            r#"read -r initialize
            {}; read -r reply
            id=${{initialize#*'"request_id":"'}}; id=${{id%%'"'*}}
            say '{{"type":"control_response","response":{{"subtype":"success","request_id":"'"$id"'","response":{{}}}}}}'
            read -r prompt
            say '{{"type":"system","subtype":"reply","data":'"$reply"'}}'
            finish"#,
            ask_server("calc", &list)
        );

        let reply = reply_in(&converse(options_with(&script, server(vec![add_tool()]))).await);

        let tools = &reply["response"]["mcp_response"]["result"]["tools"];
        assert_eq!(tools[0]["name"], "add");
    }

    #[tokio::test]
    async fn test_tools_are_listed() {
        let forget =
            constant_tool("forget", ToolResult::text("done")).with_annotations(ToolAnnotations {
                read_only_hint: Some(false),
                destructive_hint: Some(true),
                ..Default::default()
            });
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});

        let answer = answer_to(server(vec![add_tool(), forget]), list).await;

        assert_eq!(
            answer,
            json!({"jsonrpc": "2.0", "id": 1, "result": {"tools": [
                {
                    "name": "add",
                    "description": "Add two numbers",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "a": {"type": "number", "description": "First number"},
                            "b": {"type": "number", "description": "Second number"},
                        },
                        "required": ["a", "b"],
                    },
                },
                {
                    "name": "forget",
                    "description": "",
                    "inputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": false, "destructiveHint": true},
                },
            ]}})
        );
    }

    #[tokio::test]
    async fn test_tool_is_called_with_its_arguments() {
        let answer = call(
            server(vec![
                constant_tool("other", ToolResult::text("x")),
                add_tool(),
            ]),
            json!({"name": "add", "arguments": {"a": 2, "b": 0.5}}),
        )
        .await;

        assert_eq!(
            answer["result"],
            json!({"content": [{"type": "text", "text": "2.5"}], "isError": false})
        );
    }

    #[tokio::test]
    async fn test_arguments_can_be_left_out() {
        let echo = SdkMcpTool::new("echo", "", ToolInputSchema::object(), |input| async move {
            ToolResult::text(input.to_string())
        });

        for params in [
            json!({"name": "echo"}),
            json!({"name": "echo", "arguments": null}),
        ] {
            let answer = call(server(vec![echo.clone()]), params).await;

            assert_eq!(answer["result"]["content"][0]["text"], "{}");
        }
    }

    #[tokio::test]
    async fn test_image_results_are_passed_on() {
        let chart = constant_tool(
            "chart",
            ToolResult::with_content(vec![
                ToolContent::text("Sales"),
                ToolContent::image("aGVq", "image/png"),
            ]),
        );

        let answer = call(server(vec![chart]), json!({"name": "chart"})).await;

        assert_eq!(
            answer["result"]["content"],
            json!([
                {"type": "text", "text": "Sales"},
                {"type": "image", "data": "aGVq", "mimeType": "image/png"},
            ])
        );
    }

    #[tokio::test]
    async fn test_failures_are_results_that_claude_can_read() {
        let fail = constant_tool("fail", ToolResult::error("No such account"));
        let answer = call(server(vec![fail]), json!({"name": "fail"})).await;
        assert_eq!(answer["result"], error_result("No such account"));

        let answer = call(server(vec![add_tool()]), json!({"name": "divide"})).await;
        assert_eq!(answer["result"], error_result("Tool 'divide' not found"));

        let panics = SdkMcpTool::new(
            "panics",
            "",
            ToolInputSchema::object(),
            |input| async move {
                assert!(input["ready"].is_boolean(), "this tool panics on purpose");
                ToolResult::text("ready")
            },
        );
        let answer = call(server(vec![panics]), json!({"name": "panics"})).await;
        assert_eq!(answer["result"], error_result("Tool 'panics' panicked"));
    }

    #[tokio::test]
    async fn test_arguments_that_dont_fit_the_schema_never_reach_the_tool() {
        for (arguments, problem) in [
            (json!({"a": 1}), "'b' is a required property"),
            (json!({"a": 1, "b": "2"}), "'b' is not of type 'number'"),
            (json!([1, 2]), "the arguments are not an object"),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let mut tool = add_tool();
            let counted = Arc::clone(&calls);
            tool.handler = Arc::new(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { ToolResult::text("called") })
            });

            let answer = call(
                server(vec![tool]),
                json!({"name": "add", "arguments": arguments}),
            )
            .await;

            assert_eq!(
                answer["result"],
                error_result(&format!("Input validation error: {problem}"))
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn test_requests_that_cant_be_routed_are_json_rpc_errors() {
        let unknown_method = json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"});
        assert_eq!(
            answer_to(server(vec![]), unknown_method).await,
            json!({"jsonrpc": "2.0", "id": 3, "error": {
                "code": -32601, "message": "Method 'resources/list' not found"
            }})
        );

        let answer = call(server(vec![add_tool()]), json!({"arguments": {}})).await;
        assert_eq!(answer["error"]["code"], -32602);

        let list = json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"});
        let script = format!(
            "answer_initialize; read -r prompt; {}; show_reply; finish",
            ask_server("nobody", &list)
        );
        let reply = reply_in(&converse(options_with(&script, server(vec![]))).await);
        assert_eq!(
            reply["response"]["mcp_response"],
            json!({"jsonrpc": "2.0", "id": 4, "error": {
                "code": -32601, "message": "Server 'nobody' not found"
            }})
        );
    }

    #[tokio::test]
    async fn test_one_shot_query_stays_open_for_its_tools() {
        let add = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "add", "arguments": {"a": 15, "b": 27}}
        });
        let script = format!(
            "answer_initialize; read -r prompt; sleep 0.2; {}; show_reply; finish",
            ask_server("calc", &add)
        );
        let options = options_with(&script, server(vec![add_tool()]));

        let messages = before_deadline(query_all("Add 15 and 27", Some(options)))
            .await
            .unwrap();

        let result = &reply_in(&messages)["response"]["mcp_response"]["result"];
        assert_eq!(result["content"][0]["text"], "42");
    }
}

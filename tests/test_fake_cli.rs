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

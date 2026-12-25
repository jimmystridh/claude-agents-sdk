//! Tests for message parsing.

use claude_agents_sdk::_internal::message_parser::*;
use claude_agents_sdk::*;
use serde_json::{json, Value};

#[test]
fn test_parse_user_message_text() {
    let raw = json!({
        "type": "user",
        "message": {
            "content": "Hello, Claude!"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::User(user) => {
            assert_eq!(user.text(), Some("Hello, Claude!"));
        }
        _ => panic!("Expected user message"),
    }
}

#[test]
fn test_parse_user_message_with_uuid() {
    let raw = json!({
        "type": "user",
        "message": {
            "content": "Hello"
        },
        "uuid": "user_123"
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::User(user) => {
            assert_eq!(user.uuid, Some("user_123".to_string()));
        }
        _ => panic!("Expected user message"),
    }
}

#[test]
fn test_parse_user_message_with_content_blocks() {
    let raw = json!({
        "type": "user",
        "message": {
            "content": [
                {"type": "text", "text": "Hello"},
                {"type": "text", "text": " world"}
            ]
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::User(user) => match &user.content {
            UserMessageContent::Blocks(blocks) => {
                assert_eq!(blocks.len(), 2);
            }
            _ => panic!("Expected blocks"),
        },
        _ => panic!("Expected user message"),
    }
}

#[test]
fn test_parse_user_message_with_tool_use_result() {
    let tool_use_result = json!({
        "filePath": "/path/to/file.py",
        "oldString": "old code",
        "newString": "new code",
        "structuredPatch": [
            {
                "oldStart": 33,
                "oldLines": 7,
                "newStart": 33,
                "newLines": 7
            }
        ]
    });
    let raw = json!({
        "type": "user",
        "message": {
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "toolu_vrtx_123",
                    "content": "The file has been updated."
                }
            ]
        },
        "uuid": "msg-abc123",
        "tool_use_result": tool_use_result
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::User(user) => {
            assert_eq!(user.uuid.as_deref(), Some("msg-abc123"));
            let tool_use_result = user.tool_use_result.expect("tool_use_result should exist");
            assert_eq!(tool_use_result["filePath"], "/path/to/file.py");
            assert_eq!(tool_use_result["oldString"], "old code");
            assert_eq!(tool_use_result["newString"], "new code");
            assert_eq!(tool_use_result["structuredPatch"][0]["oldStart"], 33);
        }
        _ => panic!("Expected user message"),
    }
}

#[test]
fn test_parse_user_message_with_string_content_and_tool_use_result() {
    let raw = json!({
        "type": "user",
        "message": {
            "content": "Simple string content"
        },
        "tool_use_result": {
            "filePath": "/path/to/file.py",
            "userModified": true
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::User(user) => {
            assert_eq!(user.text(), Some("Simple string content"));
            let tool_use_result = user.tool_use_result.expect("tool_use_result should exist");
            assert_eq!(tool_use_result["filePath"], "/path/to/file.py");
            assert_eq!(tool_use_result["userModified"], true);
        }
        _ => panic!("Expected user message"),
    }
}

#[test]
fn test_parse_assistant_message_text() {
    let raw = json!({
        "type": "assistant",
        "message": {
            "content": [
                {"type": "text", "text": "Hello, I'm Claude!"}
            ],
            "model": "claude-3-sonnet-20240229"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Assistant(asst) => {
            assert_eq!(asst.text(), "Hello, I'm Claude!");
            assert_eq!(asst.model, "claude-3-sonnet-20240229");
        }
        _ => panic!("Expected assistant message"),
    }
}

#[test]
fn test_parse_assistant_message_with_tool_use() {
    let raw = json!({
        "type": "assistant",
        "message": {
            "content": [
                {"type": "text", "text": "Let me check that for you."},
                {
                    "type": "tool_use",
                    "id": "toolu_01234",
                    "name": "Bash",
                    "input": {"command": "ls -la"}
                }
            ],
            "model": "claude-3"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Assistant(asst) => {
            assert_eq!(asst.content.len(), 2);
            let tools = asst.tool_uses();
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].name, "Bash");
            assert_eq!(tools[0].input["command"], "ls -la");
        }
        _ => panic!("Expected assistant message"),
    }
}

#[test]
fn test_parse_assistant_message_with_thinking() {
    let raw = json!({
        "type": "assistant",
        "message": {
            "content": [
                {
                    "type": "thinking",
                    "thinking": "Let me think about this...",
                    "signature": "sig123"
                },
                {"type": "text", "text": "Here's my answer."}
            ],
            "model": "claude-3-opus"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Assistant(asst) => {
            assert_eq!(asst.content.len(), 2);
            match &asst.content[0] {
                ContentBlock::Thinking(thinking) => {
                    assert_eq!(thinking.thinking, "Let me think about this...");
                    assert_eq!(thinking.signature, "sig123");
                }
                _ => panic!("Expected thinking block"),
            }
        }
        _ => panic!("Expected assistant message"),
    }
}

#[test]
fn test_parse_assistant_message_with_error() {
    let raw = json!({
        "type": "assistant",
        "error": "rate_limit",
        "message": {
            "content": [{"type": "text", "text": "Error occurred"}],
            "model": "claude-3"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Assistant(asst) => {
            assert_eq!(asst.error, Some(AssistantMessageError::RateLimit));
        }
        _ => panic!("Expected assistant message"),
    }
}

#[test]
fn test_parse_system_message() {
    let raw = json!({
        "type": "system",
        "subtype": "init",
        "session_id": "sess_123",
        "agents": ["test-agent"]
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::System(sys) => {
            assert_eq!(sys.subtype, "init");
            assert_eq!(sys.data["session_id"], "sess_123");
        }
        _ => panic!("Expected system message"),
    }
}

#[test]
fn test_parse_system_message_as_the_cli_sends_it() {
    let raw = json!({
        "type": "system",
        "subtype": "init",
        "session_id": "sess_123",
        "slash_commands": ["compact"]
    });

    let msg = parse_message(raw.clone()).unwrap().unwrap();
    match msg {
        Message::System(sys) => {
            assert_eq!(sys.subtype, "init");
            assert_eq!(sys.data, raw);
        }
        _ => panic!("Expected system message"),
    }
}

#[test]
fn test_parse_result_message() {
    let raw = json!({
        "type": "result",
        "subtype": "success",
        "duration_ms": 1500,
        "duration_api_ms": 800,
        "is_error": false,
        "num_turns": 5,
        "session_id": "sess_abc123",
        "total_cost_usd": 0.0123,
        "usage": {
            "input_tokens": 100,
            "output_tokens": 200
        },
        "result": "Task completed successfully"
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Result(result) => {
            assert_eq!(result.subtype, "success");
            assert_eq!(result.duration_ms, 1500);
            assert_eq!(result.duration_api_ms, 800);
            assert!(!result.is_error);
            assert_eq!(result.num_turns, 5);
            assert_eq!(result.session_id, "sess_abc123");
            assert_eq!(result.total_cost_usd, Some(0.0123));
            assert!(result.usage.is_some());
            assert_eq!(
                result.result,
                Some("Task completed successfully".to_string())
            );
        }
        _ => panic!("Expected result message"),
    }
}

#[test]
fn test_parse_result_message_camel_case() {
    // Test that camelCase field names also work
    let raw = json!({
        "type": "result",
        "subtype": "success",
        "durationMs": 1000,
        "durationApiMs": 500,
        "isError": false,
        "numTurns": 2,
        "sessionId": "sess_xyz",
        "totalCostUsd": 0.01
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Result(result) => {
            assert_eq!(result.duration_ms, 1000);
            assert_eq!(result.duration_api_ms, 500);
            assert!(!result.is_error);
            assert_eq!(result.num_turns, 2);
            assert_eq!(result.session_id, "sess_xyz");
            assert_eq!(result.total_cost_usd, Some(0.01));
        }
        _ => panic!("Expected result message"),
    }
}

#[test]
fn test_parse_stream_event() {
    let raw = json!({
        "type": "stream_event",
        "uuid": "evt_123",
        "session_id": "sess_456",
        "event": {
            "type": "content_block_delta",
            "delta": {"type": "text_delta", "text": "Hello"}
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::StreamEvent(evt) => {
            assert_eq!(evt.uuid, "evt_123");
            assert_eq!(evt.session_id, "sess_456");
            assert_eq!(evt.event["type"], "content_block_delta");
        }
        _ => panic!("Expected stream event"),
    }
}

#[test]
fn test_parse_tool_result_block() {
    let raw = json!({
        "type": "assistant",
        "message": {
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "toolu_123",
                    "content": "Command output here",
                    "is_error": false
                }
            ],
            "model": "claude-3"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Assistant(asst) => match &asst.content[0] {
            ContentBlock::ToolResult(result) => {
                assert_eq!(result.tool_use_id, "toolu_123");
                assert_eq!(result.is_error, Some(false));
            }
            _ => panic!("Expected tool result block"),
        },
        _ => panic!("Expected assistant message"),
    }
}

#[test]
fn test_parse_unknown_message_type() {
    let raw = json!({
        "type": "unknown_type",
        "data": {}
    });

    let result = parse_message(raw).unwrap();
    assert!(result.is_none(), "Unknown message type should return None");
}

#[test]
fn test_parse_missing_type() {
    let raw = json!({
        "content": "Hello"
    });

    let result = parse_message(raw);
    assert!(result.is_err());
}

#[test]
fn test_is_control_request() {
    let raw = json!({
        "type": "control_request",
        "request_id": "req_123",
        "request": {"subtype": "interrupt"}
    });
    assert!(is_control_request(&raw));

    let raw = json!({
        "type": "assistant",
        "content": []
    });
    assert!(!is_control_request(&raw));
}

#[test]
fn test_is_control_response() {
    let raw = json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": "req_123"
        }
    });
    assert!(is_control_response(&raw));

    let raw = json!({
        "type": "result",
        "subtype": "success"
    });
    assert!(!is_control_response(&raw));
}

#[test]
fn test_parse_control_request_can_use_tool() {
    let raw = json!({
        "type": "control_request",
        "request_id": "req_001",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": {"command": "rm -rf /"},
            "permission_suggestions": null,
            "blocked_path": null
        }
    });

    let request = parse_control_request(raw).unwrap();
    assert_eq!(request.request_id, "req_001");
    match request.request {
        ControlRequestPayload::CanUseTool {
            tool_name, input, ..
        } => {
            assert_eq!(tool_name, "Bash");
            assert_eq!(input["command"], "rm -rf /");
        }
        _ => panic!("Expected CanUseTool request"),
    }
}

#[test]
fn test_parse_control_response_success() {
    let raw = json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": "req_123",
            "response": {"initialized": true}
        }
    });

    let response = parse_control_response(raw).unwrap();
    assert!(response.is_success());
    assert_eq!(response.request_id(), "req_123");
    assert!(response.data().is_some());
}

#[test]
fn test_parse_control_response_error() {
    let raw = json!({
        "type": "control_response",
        "response": {
            "subtype": "error",
            "request_id": "req_456",
            "error": "Tool not found"
        }
    });

    let response = parse_control_response(raw).unwrap();
    assert!(!response.is_success());
    assert_eq!(response.error(), Some("Tool not found"));
}

// ============================================================================
// Unknown/Forward-Compatibility Tests
// ============================================================================

#[test]
fn test_parse_rate_limit_event_skipped() {
    let raw = json!({
        "type": "rate_limit_event",
        "data": {"remaining": 10, "reset_at": "2026-01-01T00:00:00Z"}
    });

    let result = parse_message(raw).unwrap();
    assert!(result.is_none(), "rate_limit_event should be skipped");
}

#[test]
fn test_parse_unknown_content_block_skipped() {
    let raw = json!({
        "type": "assistant",
        "message": {
            "content": [
                {"type": "server_tool_use", "id": "st_1", "name": "web_search"},
                {"type": "text", "text": "Here are the results."}
            ],
            "model": "claude-3"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Assistant(asst) => {
            assert_eq!(
                asst.content.len(),
                1,
                "Unknown block should be filtered out"
            );
            assert_eq!(asst.text(), "Here are the results.");
        }
        _ => panic!("Expected assistant message"),
    }
}

#[test]
fn test_parse_mixed_known_and_unknown_content_blocks() {
    let raw = json!({
        "type": "assistant",
        "message": {
            "content": [
                {"type": "future_block_type"},
                {"type": "text", "text": "First"},
                {"type": "another_new_type", "data": {}},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}},
                {"type": "yet_another_type"}
            ],
            "model": "claude-3"
        }
    });

    let msg = parse_message(raw).unwrap().unwrap();
    match msg {
        Message::Assistant(asst) => {
            assert_eq!(
                asst.content.len(),
                2,
                "Only known blocks (text + tool_use) should survive"
            );
            assert!(matches!(&asst.content[0], ContentBlock::Text(_)));
            assert!(matches!(&asst.content[1], ContentBlock::ToolUse(_)));
        }
        _ => panic!("Expected assistant message"),
    }
}

// ============================================================================
// Required fields
// ============================================================================

/// One complete message of each kind, and where the fields of that kind are.
fn complete_messages() -> Vec<(&'static str, &'static str, Value)> {
    let block_in = |message_type: &str, block: Value| json!({"type": message_type, "message": {"model": "claude", "content": [block]}});
    let block = "/message/content/0";
    vec![
        (
            "system message",
            "",
            json!({"type": "system", "subtype": "init"}),
        ),
        (
            "result message",
            "",
            json!({
                "type": "result", "subtype": "success", "duration_ms": 1, "duration_api_ms": 1,
                "is_error": false, "num_turns": 1, "session_id": "s"
            }),
        ),
        (
            "stream_event message",
            "",
            json!({"type": "stream_event", "uuid": "u", "session_id": "s", "event": {}}),
        ),
        (
            "text block",
            block,
            block_in("assistant", json!({"type": "text", "text": "Hi"})),
        ),
        (
            "thinking block",
            block,
            block_in(
                "assistant",
                json!({"type": "thinking", "thinking": "Hm", "signature": ""}),
            ),
        ),
        (
            "tool_use block",
            block,
            block_in(
                "assistant",
                json!({"type": "tool_use", "id": "t", "name": "Bash", "input": {}}),
            ),
        ),
        (
            "tool_result block",
            block,
            block_in("user", json!({"type": "tool_result", "tool_use_id": "t"})),
        ),
    ]
}

#[test]
fn test_every_required_field_is_reported_when_it_is_missing() {
    let mut checked = Vec::new();
    for (kind, place, complete) in complete_messages() {
        parse_message(complete.clone()).unwrap().unwrap();

        let fields = complete.pointer(place).unwrap().as_object().unwrap();
        for field in fields.keys().filter(|field| *field != "type") {
            let mut incomplete = complete.clone();
            let holder = incomplete.pointer_mut(place).unwrap();
            holder.as_object_mut().unwrap().remove(field);

            let error = parse_message(incomplete).unwrap_err().to_string();

            let expected = format!("Missing required field in {kind}: '{field}'");
            assert!(error.contains(&expected), "{error}");
            checked.push(format!("{kind} {field}"));
        }
    }
    assert_eq!(checked.len(), 17, "{checked:?}");
}

#[test]
fn test_missing_model_is_reported() {
    let raw = json!({"type": "assistant", "message": {"content": []}});

    let error = parse_message(raw.clone()).unwrap_err();

    let ClaudeSDKError::MessageParse {
        message,
        raw_message,
    } = error
    else {
        panic!("Expected a parse error, got: {error}");
    };
    assert_eq!(
        message,
        "Missing required field in assistant message: 'message.model'"
    );
    assert_eq!(raw_message, Some(raw));
}

#[test]
fn test_field_of_the_wrong_type_is_not_called_missing() {
    let raw = json!({"type": "system", "subtype": 5});

    let error = parse_message(raw).unwrap_err().to_string();

    assert!(
        error.contains("Invalid field in system message: 'subtype'"),
        "{error}"
    );
}

#[test]
fn test_fractional_durations_are_accepted() {
    let raw = json!({
        "type": "result", "subtype": "success", "duration_ms": 12.7, "duration_api_ms": 3.0,
        "is_error": false, "num_turns": 1, "session_id": "s"
    });

    let message = parse_message(raw).unwrap().unwrap();

    let result = message.as_result().unwrap();
    assert_eq!((result.duration_ms, result.duration_api_ms), (12, 3));
}

#[test]
fn test_null_tool_use_result_counts_as_absent() {
    let raw = json!({"type": "user", "message": {"content": "Hi"}, "tool_use_result": null});

    let Message::User(user) = parse_message(raw).unwrap().unwrap() else {
        panic!("Expected user message");
    };

    assert!(user.tool_use_result.is_none());
}

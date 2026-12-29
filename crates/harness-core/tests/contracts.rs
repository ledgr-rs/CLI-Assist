use harness_core::{
    AgentEvent, CoreError, LlmProvider, Message, PermissionMode, ProviderError, Role, SessionMeta,
    SessionRecord, SessionStore, StopReason, StoreError, TokenUsage, Tool, ToolCall, ToolError,
    ToolOutput, ToolResult, ToolSpec,
};
use serde_json::json;

fn sample_tool_call() -> ToolCall {
    ToolCall {
        id: "call_1".into(),
        name: "read_file".into(),
        arguments: json!({ "path": "src/lib.rs" }),
    }
}

fn sample_usage() -> TokenUsage {
    TokenUsage {
        input_tokens: 12,
        output_tokens: 7,
        cached_input_tokens: 3,
    }
}

fn sample_tool_result() -> ToolResult {
    ToolResult {
        tool_call_id: "call_1".into(),
        name: "read_file".into(),
        content: "fn main() {}".into(),
        is_error: false,
        truncated: false,
    }
}

#[test]
fn agent_event_wire_tags_and_round_trip() {
    let cases = [
        (
            "session_started",
            AgentEvent::SessionStarted {
                session_id: "sess-1".into(),
                model: "test/model".into(),
                workspace_root: "/workspace".into(),
            },
            json!({
                "type": "session_started",
                "session_id": "sess-1",
                "model": "test/model",
                "workspace_root": "/workspace"
            }),
        ),
        (
            "turn_started",
            AgentEvent::TurnStarted { turn: 1 },
            json!({ "type": "turn_started", "turn": 1 }),
        ),
        (
            "text_delta",
            AgentEvent::TextDelta {
                delta: "hello".into(),
            },
            json!({ "type": "text_delta", "delta": "hello" }),
        ),
        (
            "tool_call_requested",
            AgentEvent::ToolCallRequested {
                call: sample_tool_call(),
            },
            json!({
                "type": "tool_call_requested",
                "call": {
                    "id": "call_1",
                    "name": "read_file",
                    "arguments": { "path": "src/lib.rs" }
                }
            }),
        ),
        (
            "approval_required",
            AgentEvent::ApprovalRequired {
                call_id: "call_1".into(),
                summary: "edit_file src/lib.rs".into(),
            },
            json!({
                "type": "approval_required",
                "call_id": "call_1",
                "summary": "edit_file src/lib.rs"
            }),
        ),
        (
            "tool_call_completed",
            AgentEvent::ToolCallCompleted {
                result: sample_tool_result(),
                duration_ms: 42,
            },
            json!({
                "type": "tool_call_completed",
                "result": {
                    "tool_call_id": "call_1",
                    "name": "read_file",
                    "content": "fn main() {}",
                    "is_error": false,
                    "truncated": false
                },
                "duration_ms": 42
            }),
        ),
        (
            "tool_call_denied",
            AgentEvent::ToolCallDenied {
                call_id: "call_1".into(),
                reason: "permission mode read-only".into(),
            },
            json!({
                "type": "tool_call_denied",
                "call_id": "call_1",
                "reason": "permission mode read-only"
            }),
        ),
        (
            "usage_updated",
            AgentEvent::UsageUpdated {
                turn_usage: sample_usage(),
                total_usage: TokenUsage {
                    input_tokens: 20,
                    output_tokens: 10,
                    cached_input_tokens: 5,
                },
            },
            json!({
                "type": "usage_updated",
                "turn_usage": {
                    "input_tokens": 12,
                    "output_tokens": 7,
                    "cached_input_tokens": 3
                },
                "total_usage": {
                    "input_tokens": 20,
                    "output_tokens": 10,
                    "cached_input_tokens": 5
                }
            }),
        ),
        (
            "session_finished",
            AgentEvent::SessionFinished {
                reason: StopReason::EndTurn,
                total_turns: 2,
                total_usage: sample_usage(),
            },
            json!({
                "type": "session_finished",
                "reason": "end_turn",
                "total_turns": 2,
                "total_usage": {
                    "input_tokens": 12,
                    "output_tokens": 7,
                    "cached_input_tokens": 3
                }
            }),
        ),
        (
            "error",
            AgentEvent::Error {
                message: "stream failed".into(),
                recoverable: true,
            },
            json!({
                "type": "error",
                "message": "stream failed",
                "recoverable": true
            }),
        ),
    ];

    for (tag, event, expected) in cases {
        let value = serde_json::to_value(&event).expect("serialize AgentEvent");
        assert_eq!(
            value.get("type").and_then(|value| value.as_str()),
            Some(tag)
        );
        assert_eq!(value, expected, "unexpected wire shape for {tag}");
        let round_trip: AgentEvent = serde_json::from_value(value).expect("deserialize AgentEvent");
        assert_eq!(round_trip, event, "round-trip mismatch for {tag}");
    }
}

#[test]
fn session_record_wire_tags_and_round_trip() {
    let meta = SessionMeta {
        version: 2,
        session_id: "sess-1".into(),
        created_at: "2026-12-29T00:00:00Z".into(),
        workspace_root: "/workspace".into(),
        model: "test/model".into(),
    };
    let message = Message {
        role: Role::User,
        content: "hello".into(),
        tool_calls: Vec::new(),
        tool_call_id: None,
    };
    let usage = sample_usage();
    let cases = [
        (
            "meta",
            SessionRecord::Meta(meta),
            json!({
                "kind": "meta",
                "version": 2,
                "session_id": "sess-1",
                "created_at": "2026-12-29T00:00:00Z",
                "workspace_root": "/workspace",
                "model": "test/model"
            }),
        ),
        (
            "message",
            SessionRecord::Message {
                seq: 1,
                data: message,
            },
            json!({
                "kind": "message",
                "seq": 1,
                "data": { "role": "user", "content": "hello" }
            }),
        ),
        (
            "usage",
            SessionRecord::Usage {
                seq: 2,
                data: usage,
            },
            json!({
                "kind": "usage",
                "seq": 2,
                "data": {
                    "input_tokens": 12,
                    "output_tokens": 7,
                    "cached_input_tokens": 3
                }
            }),
        ),
        (
            "compaction",
            SessionRecord::Compaction {
                seq: 3,
                summary: "summary".into(),
                replaces_through_seq: 2,
            },
            json!({
                "kind": "compaction",
                "seq": 3,
                "summary": "summary",
                "replaces_through_seq": 2
            }),
        ),
    ];

    for (tag, record, expected) in cases {
        let value = serde_json::to_value(&record).expect("serialize SessionRecord");
        assert_eq!(
            value.get("kind").and_then(|value| value.as_str()),
            Some(tag)
        );
        assert_eq!(value, expected, "unexpected wire shape for {tag}");
        let round_trip: SessionRecord =
            serde_json::from_value(value).expect("deserialize SessionRecord");
        assert_eq!(round_trip, record, "round-trip mismatch for {tag}");
    }
}

#[test]
fn role_wire_names_and_round_trip() {
    let cases = [
        (Role::System, "system"),
        (Role::User, "user"),
        (Role::Assistant, "assistant"),
        (Role::Tool, "tool"),
    ];
    for (role, expected) in cases {
        let value = serde_json::to_value(role).expect("serialize Role");
        assert_eq!(value, json!(expected));
        let round_trip: Role = serde_json::from_value(value).expect("deserialize Role");
        assert_eq!(round_trip, role);
    }
}

#[test]
fn stop_reason_wire_names_and_round_trip() {
    let cases = [
        (StopReason::EndTurn, "end_turn"),
        (StopReason::ToolUse, "tool_use"),
        (StopReason::MaxTokens, "max_tokens"),
        (StopReason::TurnBudgetExceeded, "turn_budget_exceeded"),
        (StopReason::TokenBudgetExceeded, "token_budget_exceeded"),
        (StopReason::Cancelled, "cancelled"),
        (StopReason::Error, "error"),
    ];
    for (reason, expected) in cases {
        let value = serde_json::to_value(reason).expect("serialize StopReason");
        assert_eq!(value, json!(expected));
        let round_trip: StopReason = serde_json::from_value(value).expect("deserialize StopReason");
        assert_eq!(round_trip, reason);
    }
}

#[test]
fn permission_mode_wire_names_and_round_trip() {
    let cases = [
        (PermissionMode::ReadOnly, "read_only"),
        (PermissionMode::Ask, "ask"),
        (PermissionMode::Auto, "auto"),
    ];
    for (mode, expected) in cases {
        let value = serde_json::to_value(mode).expect("serialize PermissionMode");
        assert_eq!(value, json!(expected));
        let round_trip: PermissionMode =
            serde_json::from_value(value).expect("deserialize PermissionMode");
        assert_eq!(round_trip, mode);
    }
}

#[test]
fn permission_mode_default_is_ask() {
    assert_eq!(PermissionMode::default(), PermissionMode::Ask);
}

#[test]
fn message_omits_empty_tool_calls_and_none_tool_call_id() {
    let message = Message {
        role: Role::Assistant,
        content: "thinking".into(),
        tool_calls: Vec::new(),
        tool_call_id: None,
    };
    let value = serde_json::to_value(&message).expect("serialize Message");
    assert_eq!(value, json!({ "role": "assistant", "content": "thinking" }));
    let object = value.as_object().expect("Message serializes as an object");
    assert!(!object.contains_key("tool_calls"));
    assert!(!object.contains_key("tool_call_id"));

    let round_trip: Message = serde_json::from_value(value).expect("deserialize Message");
    assert_eq!(round_trip, message);

    let minimal: Message = serde_json::from_value(json!({ "role": "user", "content": "hi" }))
        .expect("deserialize minimal Message");
    assert_eq!(
        minimal,
        Message {
            role: Role::User,
            content: "hi".into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    );
}

#[test]
fn message_serializes_tool_calls_and_tool_call_id_when_present() {
    let message = Message {
        role: Role::Tool,
        content: "result".into(),
        tool_calls: vec![sample_tool_call()],
        tool_call_id: Some("call_1".into()),
    };
    let value = serde_json::to_value(&message).expect("serialize Message");
    assert_eq!(
        value,
        json!({
            "role": "tool",
            "content": "result",
            "tool_calls": [{
                "id": "call_1",
                "name": "read_file",
                "arguments": { "path": "src/lib.rs" }
            }],
            "tool_call_id": "call_1"
        })
    );
    let round_trip: Message = serde_json::from_value(value).expect("deserialize Message");
    assert_eq!(round_trip, message);
}

#[test]
fn token_usage_default_is_zero() {
    let usage = TokenUsage::default();
    assert_eq!(usage.input_tokens, 0);
    assert_eq!(usage.output_tokens, 0);
    assert_eq!(usage.cached_input_tokens, 0);
    assert_eq!(usage.total_billable_tokens(), 0);
}

#[test]
fn token_usage_add_assign_and_merge_saturate_at_u64_max() {
    let mut total = TokenUsage {
        input_tokens: u64::MAX - 1,
        output_tokens: 5,
        cached_input_tokens: u64::MAX,
    };
    let delta = TokenUsage {
        input_tokens: 10,
        output_tokens: u64::MAX,
        cached_input_tokens: 1,
    };
    total.add_assign(&delta);
    assert_eq!(
        total,
        TokenUsage {
            input_tokens: u64::MAX,
            output_tokens: u64::MAX,
            cached_input_tokens: u64::MAX,
        }
    );

    let mut merged = TokenUsage {
        input_tokens: 3,
        output_tokens: 4,
        cached_input_tokens: 1,
    };
    merged.merge(&TokenUsage {
        input_tokens: 10,
        output_tokens: 20,
        cached_input_tokens: 5,
    });
    assert_eq!(
        merged,
        TokenUsage {
            input_tokens: 13,
            output_tokens: 24,
            cached_input_tokens: 6,
        }
    );
}

#[test]
fn token_usage_total_billable_tokens_is_saturating_input_plus_output() {
    let saturated = TokenUsage {
        input_tokens: u64::MAX,
        output_tokens: 10,
        cached_input_tokens: 40,
    };
    assert_eq!(saturated.total_billable_tokens(), u64::MAX);

    let normal = TokenUsage {
        input_tokens: 100,
        output_tokens: 25,
        cached_input_tokens: 40,
    };
    assert_eq!(normal.total_billable_tokens(), 125);
}

#[test]
fn tool_result_from_output_preserves_error_and_truncated_flags() {
    let output = ToolOutput {
        content: "partial output".into(),
        is_error: true,
        truncated: true,
    };
    let result = ToolResult::from_output("call_1", "shell", output);
    assert_eq!(
        result,
        ToolResult {
            tool_call_id: "call_1".into(),
            name: "shell".into(),
            content: "partial output".into(),
            is_error: true,
            truncated: true,
        }
    );

    let ok = ToolResult::from_output(
        String::from("call_2"),
        String::from("read_file"),
        ToolOutput {
            content: "ok".into(),
            is_error: false,
            truncated: false,
        },
    );
    assert_eq!(ok.tool_call_id, "call_2");
    assert_eq!(ok.name, "read_file");
    assert_eq!(ok.content, "ok");
    assert!(!ok.is_error);
    assert!(!ok.truncated);
}

#[test]
fn tool_spec_round_trips() {
    let spec = ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        parameters: json!({ "type": "object" }),
        mutates_state: false,
    };
    let value = serde_json::to_value(&spec).expect("serialize ToolSpec");
    assert_eq!(
        value,
        json!({
            "name": "read_file",
            "description": "Read a file",
            "parameters": { "type": "object" },
            "mutates_state": false
        })
    );
    let round_trip: ToolSpec = serde_json::from_value(value).expect("deserialize ToolSpec");
    assert_eq!(round_trip, spec);
}

#[test]
fn error_types_implement_std_error() {
    fn assert_error<E: std::error::Error + Send + Sync + 'static>() {}

    assert_error::<ProviderError>();
    assert_error::<ToolError>();
    assert_error::<StoreError>();
    assert_error::<CoreError>();
}

#[test]
fn traits_are_object_safe() {
    fn assert_object_safe(_: &dyn LlmProvider, _: &dyn Tool, _: &dyn SessionStore) {}

    let _: fn(&dyn LlmProvider, &dyn Tool, &dyn SessionStore) = assert_object_safe;
}

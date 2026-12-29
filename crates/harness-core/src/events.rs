use serde::{Deserialize, Serialize};

use crate::types::{StopReason, TokenUsage, ToolCall, ToolResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    SessionStarted {
        session_id: String,
        model: String,
        workspace_root: String,
    },
    TurnStarted {
        turn: u32,
    },
    TextDelta {
        delta: String,
    },
    ToolCallRequested {
        call: ToolCall,
    },
    ApprovalRequired {
        call_id: String,
        summary: String,
    },
    ToolCallCompleted {
        result: ToolResult,
        duration_ms: u64,
    },
    ToolCallDenied {
        call_id: String,
        reason: String,
    },
    UsageUpdated {
        turn_usage: TokenUsage,
        total_usage: TokenUsage,
    },
    SessionFinished {
        reason: StopReason,
        total_turns: u32,
        total_usage: TokenUsage,
    },
    Error {
        message: String,
        recoverable: bool,
    },
}

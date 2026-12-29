//! Core domain contracts for cli-assist v2.
//!
//! This crate is intentionally free of async runtimes, HTTP clients,
//! filesystem access, and terminal dependencies.

pub mod error;
pub mod events;
pub mod traits;
pub mod types;

pub use error::{CoreError, ProviderError, StoreError, ToolError};
pub use events::AgentEvent;
pub use traits::{ChunkStream, LlmProvider, SessionStore, Tool};
pub use types::{
    ChatRequest, Message, PermissionMode, Role, SessionMeta, SessionRecord, StopReason,
    StreamChunk, TokenUsage, ToolCall, ToolOutput, ToolResult, ToolSpec,
};

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

use crate::{
    ChatRequest, ProviderError, SessionRecord, StoreError, StreamChunk, ToolError, ToolOutput,
    ToolSpec,
};

pub type ChunkStream<'a> =
    Pin<Box<dyn Stream<Item = Result<StreamChunk, ProviderError>> + Send + 'a>>;

pub trait LlmProvider: Send + Sync {
    fn stream_chat<'a>(&'a self, request: ChatRequest) -> ChunkStream<'a>;
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput, ToolError>;
}

pub trait SessionStore: Send + Sync {
    fn append(&self, session_id: &str, record: &SessionRecord) -> Result<(), StoreError>;
    fn load(&self, session_id: &str) -> Result<Vec<SessionRecord>, StoreError>;
}

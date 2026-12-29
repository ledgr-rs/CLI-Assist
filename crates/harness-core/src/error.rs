use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("provider request failed: {0}")]
    Request(String),
    #[error("provider returned HTTP status {0}")]
    HttpStatus(u16),
    #[error("provider authentication failed")]
    Authentication,
    #[error("provider returned an invalid response: {0}")]
    InvalidResponse(String),
    #[error("provider stream failed: {0}")]
    Stream(String),
    #[error("provider request was cancelled")]
    Cancelled,
}

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("invalid tool arguments: {0}")]
    InvalidArguments(String),
    #[error("tool path escapes workspace: {0}")]
    PathOutsideWorkspace(String),
    #[error("tool not found: {0}")]
    NotFound(String),
    #[error("tool timed out after {0} seconds")]
    Timeout(u64),
    #[error("tool execution failed: {0}")]
    Execution(String),
    #[error("tool I/O failed: {0}")]
    Io(String),
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("session store I/O failed: {0}")]
    Io(String),
    #[error("session record could not be serialized: {0}")]
    Serialize(String),
    #[error("session record could not be deserialized: {0}")]
    Deserialize(String),
    #[error("unsupported session version: {0}")]
    UnsupportedVersion(u32),
    #[error("session not found: {0}")]
    SessionNotFound(String),
}

#[derive(Debug, Error)]
pub enum CoreError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("invalid core input: {0}")]
    InvalidInput(String),
}

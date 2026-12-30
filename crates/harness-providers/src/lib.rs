//! Inference provider adapters for cli-assist v2.

mod config;
mod openai;
mod sse;
mod wire;

pub use config::{
    DEFAULT_APP_REFERER, DEFAULT_APP_TITLE, DEFAULT_MAX_ATTEMPTS, OPENROUTER_BASE_URL,
    OpenAiCompatConfig,
};
pub use openai::OpenAiCompatProvider;

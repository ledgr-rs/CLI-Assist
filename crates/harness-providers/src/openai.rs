use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use futures_util::stream;
use harness_core::{
    ChatRequest, ChunkStream, LlmProvider, ProviderError, StopReason, StreamChunk, TokenUsage,
};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use serde_json::Value;

use crate::config::OpenAiCompatConfig;
use crate::sse::{SseEvent, SseParser};
use crate::wire::{build_request_body, map_finish_reason, parse_stream_chunk};

const MAX_ERROR_BODY_BYTES: usize = 4 * 1024;
const MAX_ERROR_MESSAGE_CHARS: usize = 512;

pub struct OpenAiCompatProvider {
    config: OpenAiCompatConfig,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    pub fn new(config: OpenAiCompatConfig) -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder().build().map_err(|error| {
            let raw = format!("failed to build HTTP client: {error}");
            ProviderError::Request(sanitize_text(
                &raw,
                config.api_key.as_deref(),
                MAX_ERROR_MESSAGE_CHARS,
            ))
        })?;
        Ok(Self { config, client })
    }

    async fn send_with_retries(
        &self,
        endpoint: &str,
        body: &[u8],
    ) -> Result<reqwest::Response, ProviderError> {
        let max_attempts = self.config.effective_max_attempts();
        let mut attempt = 1;

        loop {
            match self.send_once_with_timeout(endpoint, body).await {
                Ok(response) => {
                    let status = response.status();
                    if status.is_success() {
                        return Ok(response);
                    }

                    let status_code = status.as_u16();
                    let retry_after = parse_retry_after_seconds(response.headers());
                    let message =
                        read_error_message(response, self.config.api_key.as_deref()).await;

                    if status_code == 401 || status_code == 403 {
                        return Err(ProviderError::Authentication);
                    }

                    let retryable = status_code == 429 || (500..=599).contains(&status_code);
                    if retryable && attempt < max_attempts {
                        sleep_until_retry(&self.config, attempt, retry_after).await;
                        attempt += 1;
                        continue;
                    }

                    return Err(http_error(status_code, message));
                }
                Err(error) => {
                    let retryable = !error.is_builder();
                    if retryable && attempt < max_attempts {
                        sleep_until_retry(&self.config, attempt, None).await;
                        attempt += 1;
                        continue;
                    }

                    let raw = error.message();
                    let message = sanitize_text(
                        &raw,
                        self.config.api_key.as_deref(),
                        MAX_ERROR_MESSAGE_CHARS,
                    );
                    return Err(ProviderError::Request(message));
                }
            }
        }
    }

    async fn send_once_with_timeout(
        &self,
        endpoint: &str,
        body: &[u8],
    ) -> Result<reqwest::Response, AttemptError> {
        match tokio::time::timeout(self.config.request_timeout, self.send_once(endpoint, body))
            .await
        {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(AttemptError::Http(error)),
            Err(_elapsed) => Err(AttemptError::Timeout),
        }
    }

    async fn send_once(
        &self,
        endpoint: &str,
        body: &[u8],
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut request = self
            .client
            .post(endpoint)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "text/event-stream")
            .body(body.to_vec());

        if let Some(api_key) = self.config.api_key.as_deref().filter(|key| !key.is_empty()) {
            request = request.bearer_auth(api_key);
        }
        if let Some(referer) = self.config.app_referer.as_deref() {
            request = request.header("HTTP-Referer", referer);
        }
        if let Some(title) = self.config.app_title.as_deref() {
            request = request.header("X-Title", title);
        }

        request.send().await
    }
}

enum AttemptError {
    Timeout,
    Http(reqwest::Error),
}

impl AttemptError {
    fn is_builder(&self) -> bool {
        matches!(self, Self::Http(error) if error.is_builder())
    }

    fn message(self) -> String {
        match self {
            Self::Timeout => "HTTP request timed out before response headers".to_string(),
            Self::Http(error) => format!("HTTP request failed: {}", error.without_url()),
        }
    }
}

impl fmt::Debug for OpenAiCompatProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatProvider")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl LlmProvider for OpenAiCompatProvider {
    fn stream_chat<'a>(&'a self, request: ChatRequest) -> ChunkStream<'a> {
        let body = match build_request_body(&request).and_then(|value| {
            serde_json::to_vec(&value).map_err(|error| {
                ProviderError::Request(format!("failed to serialize request body: {error}"))
            })
        }) {
            Ok(body) => body,
            Err(error) => {
                return Box::pin(stream::once(async move {
                    Err::<StreamChunk, ProviderError>(error)
                }));
            }
        };

        let state = State::Connecting {
            provider: self,
            endpoint: self.config.endpoint_url(),
            body,
        };

        Box::pin(stream::unfold(state, next_event))
    }
}

enum State<'a> {
    Connecting {
        provider: &'a OpenAiCompatProvider,
        endpoint: String,
        body: Vec<u8>,
    },
    Streaming(StreamingState<'a>),
    Finished,
}

struct StreamingState<'a> {
    response: reqwest::Response,
    parser: SseParser,
    pending: VecDeque<Result<StreamChunk, ProviderError>>,
    config: &'a OpenAiCompatConfig,
    finish_reason: Option<StopReason>,
    saw_tool_call: bool,
    usage: Option<TokenUsage>,
    done_emitted: bool,
    finished_reading: bool,
}

impl<'a> StreamingState<'a> {
    fn new(response: reqwest::Response, config: &'a OpenAiCompatConfig) -> Self {
        Self {
            response,
            parser: SseParser::new(),
            pending: VecDeque::new(),
            config,
            finish_reason: None,
            saw_tool_call: false,
            usage: None,
            done_emitted: false,
            finished_reading: false,
        }
    }

    async fn next_item(&mut self) -> Option<Result<StreamChunk, ProviderError>> {
        loop {
            if let Some(item) = self.pending.pop_front() {
                return Some(item);
            }
            if self.finished_reading {
                return None;
            }

            match self.response.chunk().await {
                Ok(Some(bytes)) => {
                    let events = self.parser.push(&bytes);
                    self.process_events(events);
                }
                Ok(None) => {
                    let events = self.parser.finish();
                    self.process_events(events);
                    self.finish_at_eof();
                }
                Err(error) => {
                    let raw = format!("failed to read response stream: {}", error.without_url());
                    let message = sanitize_text(
                        &raw,
                        self.config.api_key.as_deref(),
                        MAX_ERROR_MESSAGE_CHARS,
                    );
                    self.queue_error(ProviderError::Stream(message));
                }
            }
        }
    }

    fn process_events(&mut self, events: Vec<SseEvent>) {
        for event in events {
            if self.finished_reading {
                break;
            }
            match event {
                SseEvent::Data(data) => self.process_event(&data),
            }
        }
    }

    fn process_event(&mut self, data: &str) {
        let data = data.trim();
        if data.is_empty() {
            return;
        }
        if data == "[DONE]" {
            self.finalize_done();
            return;
        }

        let payload = match parse_stream_chunk(data) {
            Ok(payload) => payload,
            Err(error) => {
                self.queue_error(error);
                return;
            }
        };

        if let Some(error) = payload.error.as_ref() {
            let raw = error
                .message()
                .unwrap_or("provider reported a stream error");
            let message =
                sanitize_text(raw, self.config.api_key.as_deref(), MAX_ERROR_MESSAGE_CHARS);
            self.queue_error(ProviderError::Stream(message));
            return;
        }

        if let Some(usage) = payload.usage {
            self.usage = Some(usage.into_token_usage());
        }

        for choice in payload.choices {
            if let Some(content) = choice.delta.content
                && !content.is_empty()
            {
                self.pending.push_back(Ok(StreamChunk::TextDelta(content)));
            }

            if let Some(tool_calls) = choice.delta.tool_calls {
                for tool_call in tool_calls {
                    self.saw_tool_call = true;
                    let (name, arguments_delta) = match tool_call.function {
                        Some(function) => (function.name, function.arguments.unwrap_or_default()),
                        None => (None, String::new()),
                    };
                    if tool_call.id.is_some() || name.is_some() || !arguments_delta.is_empty() {
                        self.pending.push_back(Ok(StreamChunk::ToolCallDelta {
                            index: tool_call.index,
                            id: tool_call.id,
                            name,
                            arguments_delta,
                        }));
                    }
                }
            }

            if let Some(finish_reason) = choice.finish_reason {
                self.finish_reason = Some(map_finish_reason(&finish_reason));
            }
        }
    }

    fn finalize_done(&mut self) {
        if self.done_emitted {
            return;
        }
        self.done_emitted = true;
        self.finished_reading = true;

        if let Some(usage) = self.usage.take() {
            self.pending.push_back(Ok(StreamChunk::Usage(usage)));
        }

        let reason = self.finish_reason.unwrap_or(if self.saw_tool_call {
            StopReason::ToolUse
        } else {
            StopReason::EndTurn
        });
        self.pending.push_back(Ok(StreamChunk::Done(reason)));
    }

    fn finish_at_eof(&mut self) {
        if self.finished_reading {
            return;
        }
        if self.finish_reason.is_some() {
            self.finalize_done();
        } else {
            self.queue_error(ProviderError::Stream(
                "provider stream ended before [DONE] or finish_reason".to_string(),
            ));
        }
    }

    fn queue_error(&mut self, error: ProviderError) {
        self.finished_reading = true;
        self.pending.push_back(Err(error));
    }
}

async fn next_event<'a>(
    mut state: State<'a>,
) -> Option<(Result<StreamChunk, ProviderError>, State<'a>)> {
    loop {
        match state {
            State::Connecting {
                provider,
                endpoint,
                body,
            } => match provider.send_with_retries(&endpoint, &body).await {
                Ok(response) => {
                    state = State::Streaming(StreamingState::new(response, &provider.config));
                }
                Err(error) => return Some((Err(error), State::Finished)),
            },
            State::Streaming(mut streaming) => {
                return match streaming.next_item().await {
                    Some(item) => {
                        let is_error = item.is_err();
                        Some((
                            item,
                            if is_error {
                                State::Finished
                            } else {
                                State::Streaming(streaming)
                            },
                        ))
                    }
                    None => None,
                };
            }
            State::Finished => return None,
        }
    }
}

async fn sleep_until_retry(config: &OpenAiCompatConfig, attempt: usize, retry_after: Option<u64>) {
    let delay = retry_delay(config, attempt, retry_after);
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}

fn retry_delay(
    config: &OpenAiCompatConfig,
    attempt: usize,
    retry_after_seconds: Option<u64>,
) -> Duration {
    if let Some(seconds) = retry_after_seconds {
        return Duration::from_secs(seconds).min(config.max_retry_delay);
    }

    let exponent = u32::try_from(attempt.saturating_sub(1)).unwrap_or(u32::MAX);
    let multiplier = 1u32.checked_shl(exponent).unwrap_or(u32::MAX);
    config
        .retry_base_delay
        .saturating_mul(multiplier)
        .min(config.max_retry_delay)
}

fn parse_retry_after_seconds(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

async fn read_error_message(
    mut response: reqwest::Response,
    api_key: Option<&str>,
) -> Option<String> {
    let mut bytes = Vec::new();
    while bytes.len() < MAX_ERROR_BODY_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = MAX_ERROR_BODY_BYTES - bytes.len();
                let take = remaining.min(chunk.len());
                if take == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..take]);
            }
            Ok(None) | Err(_) => break,
        }
    }

    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let raw = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .or_else(|| value.get("message").and_then(Value::as_str))?;
    let sanitized = sanitize_text(raw, api_key, MAX_ERROR_MESSAGE_CHARS);
    if sanitized.is_empty() {
        None
    } else {
        Some(sanitized)
    }
}

fn http_error(status: u16, message: Option<String>) -> ProviderError {
    match message {
        Some(message) => ProviderError::Request(format!("HTTP {status}: {message}")),
        None => ProviderError::HttpStatus(status),
    }
}

fn sanitize_text(input: &str, api_key: Option<&str>, max_chars: usize) -> String {
    let mut text = input.split_whitespace().collect::<Vec<_>>().join(" ");

    if let Some(api_key) = api_key.filter(|key| !key.is_empty()) {
        text = text.replace(api_key, "[REDACTED]");
    }

    let text = redact_bearer_tokens(&text);
    if text.chars().count() > max_chars {
        let mut truncated = text.chars().take(max_chars).collect::<String>();
        truncated.push_str("...");
        truncated
    } else {
        text
    }
}

fn redact_bearer_tokens(text: &str) -> String {
    let mut output = Vec::new();
    let mut redact_next = false;

    for token in text.split_whitespace() {
        if redact_next {
            output.push("[REDACTED]".to_string());
            redact_next = false;
        } else if token.eq_ignore_ascii_case("bearer") {
            output.push(token.to_string());
            redact_next = true;
        } else {
            output.push(token.to_string());
        }
    }

    output.join(" ")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{retry_delay, sanitize_text};
    use crate::OpenAiCompatConfig;

    #[test]
    fn retry_delay_uses_exponential_backoff_and_clamps_to_max() {
        let config = OpenAiCompatConfig {
            retry_base_delay: Duration::from_millis(250),
            max_retry_delay: Duration::from_millis(600),
            ..OpenAiCompatConfig::default()
        };

        assert_eq!(retry_delay(&config, 1, None), Duration::from_millis(250));
        assert_eq!(retry_delay(&config, 2, None), Duration::from_millis(500));
        assert_eq!(retry_delay(&config, 3, None), Duration::from_millis(600));
        assert_eq!(retry_delay(&config, 1, Some(0)), Duration::ZERO);
        assert_eq!(
            retry_delay(&config, 1, Some(10)),
            Duration::from_millis(600)
        );
    }

    #[test]
    fn sanitize_text_redacts_api_keys_and_bearer_tokens() {
        let sanitized = sanitize_text(
            "bad key sk-secret with Bearer token-123\nand   spaces",
            Some("sk-secret"),
            200,
        );

        assert_eq!(
            sanitized,
            "bad key [REDACTED] with Bearer [REDACTED] and spaces"
        );
    }
}

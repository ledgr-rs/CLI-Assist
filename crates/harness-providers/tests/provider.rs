use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use harness_core::{
    ChatRequest, LlmProvider, Message, ProviderError, Role, StopReason, StreamChunk, TokenUsage,
    ToolCall, ToolSpec,
};
use harness_providers::{
    DEFAULT_APP_REFERER, DEFAULT_APP_TITLE, OpenAiCompatConfig, OpenAiCompatProvider,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn json_body(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

#[derive(Debug)]
struct Reply {
    status: u16,
    content_type: String,
    headers: Vec<(String, String)>,
    chunks: Vec<Vec<u8>>,
    chunk_delay: Duration,
    declare_content_length: bool,
    close_without_response: bool,
}

impl Reply {
    fn sse(body: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream".to_string(),
            headers: Vec::new(),
            chunks: vec![body.as_bytes().to_vec()],
            chunk_delay: Duration::ZERO,
            declare_content_length: false,
            close_without_response: false,
        }
    }

    fn sse_chunks(chunks: Vec<Vec<u8>>, chunk_delay: Duration) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream".to_string(),
            headers: Vec::new(),
            chunks,
            chunk_delay,
            declare_content_length: false,
            close_without_response: false,
        }
    }

    fn error(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "application/json".to_string(),
            headers: Vec::new(),
            chunks: vec![body.as_bytes().to_vec()],
            chunk_delay: Duration::ZERO,
            declare_content_length: true,
            close_without_response: false,
        }
    }

    fn close_without_response() -> Self {
        Self {
            status: 0,
            content_type: String::new(),
            headers: Vec::new(),
            chunks: Vec::new(),
            chunk_delay: Duration::ZERO,
            declare_content_length: false,
            close_without_response: true,
        }
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

struct MockServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: JoinHandle<()>,
}

impl MockServer {
    async fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("mock server address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded_requests = Arc::clone(&requests);

        let task = tokio::spawn(async move {
            let mut replies = replies.into_iter();
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let Some(reply) = replies.next() else {
                    break;
                };
                let Some(request) = read_request(&mut stream).await else {
                    continue;
                };
                recorded_requests
                    .lock()
                    .expect("requests lock")
                    .push(request);
                send_reply(&mut stream, reply).await;
            }
        });

        Self {
            addr,
            requests,
            task,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut scratch = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        let read = stream.read(&mut scratch).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&scratch[..read]);
    };

    let header_text = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next()?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next()?.to_string();
    let path = request_parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut scratch).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&scratch[..read]);
    }
    body.truncate(content_length);

    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn send_reply(stream: &mut TcpStream, reply: Reply) {
    if reply.close_without_response {
        let _ = stream.shutdown().await;
        return;
    }

    let reason = match reply.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let body_length: usize = reply.chunks.iter().map(Vec::len).sum();

    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: close\r\n",
        reply.status, reason, reply.content_type
    );
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if reply.declare_content_length {
        head.push_str(&format!("Content-Length: {body_length}\r\n"));
    }
    head.push_str("\r\n");

    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.flush().await;
    for chunk in reply.chunks {
        let _ = stream.write_all(&chunk).await;
        let _ = stream.flush().await;
        if !reply.chunk_delay.is_zero() {
            tokio::time::sleep(reply.chunk_delay).await;
        }
    }
    let _ = stream.shutdown().await;
}

fn test_config(base_url: String, api_key: Option<&str>, max_attempts: usize) -> OpenAiCompatConfig {
    OpenAiCompatConfig {
        base_url,
        api_key: api_key.map(str::to_string),
        app_referer: None,
        app_title: None,
        max_attempts,
        request_timeout: Duration::from_secs(5),
        retry_base_delay: Duration::from_millis(1),
        max_retry_delay: Duration::from_millis(10),
    }
}

fn build_provider(config: OpenAiCompatConfig) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(config).expect("build provider")
}

fn simple_request(text: &str) -> ChatRequest {
    ChatRequest {
        model: "test-model".to_string(),
        system: String::new(),
        messages: vec![Message {
            role: Role::User,
            content: text.to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
    }
}

fn sse_stream(events: &[&str]) -> String {
    let mut body = String::new();
    for event in events {
        body.push_str("data: ");
        body.push_str(event);
        body.push_str("\n\n");
    }
    body
}

async fn collect_stream(
    provider: &OpenAiCompatProvider,
    request: ChatRequest,
) -> Vec<Result<StreamChunk, ProviderError>> {
    provider.stream_chat(request).collect().await
}

fn unwrap_chunks(results: Vec<Result<StreamChunk, ProviderError>>) -> Vec<StreamChunk> {
    results
        .into_iter()
        .map(|item| item.expect("expected successful stream chunk"))
        .collect()
}

fn done_after(text: &str) -> String {
    sse_stream(&[
        &format!(r#"{{"choices":[{{"delta":{{"content":"{text}"}},"finish_reason":"stop"}}]}}"#),
        "[DONE]",
    ])
}

#[tokio::test]
async fn serializes_request_payload_and_trims_trailing_base_url_slash() {
    let server = MockServer::start(vec![Reply::sse(&done_after("ok"))]).await;
    let config = test_config(format!("http://{}/v1///", server.addr), Some("sk-test"), 1);
    let provider = build_provider(config);
    let request = ChatRequest {
        model: "openai/gpt-test".to_string(),
        system: "You are terse.".to_string(),
        messages: vec![
            Message {
                role: Role::User,
                content: "hello".to_string(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    arguments: json!({"path": "Cargo.toml"}),
                }],
                tool_call_id: None,
            },
            Message {
                role: Role::Tool,
                content: "file body".to_string(),
                tool_calls: Vec::new(),
                tool_call_id: Some("call_1".to_string()),
            },
        ],
        tools: vec![ToolSpec {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: json!({"type": "object"}),
            mutates_state: false,
        }],
        max_tokens: Some(321),
        temperature: Some(0.25),
    };

    let chunks = unwrap_chunks(collect_stream(&provider, request).await);
    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("ok".to_string()),
            StreamChunk::Done(StopReason::EndTurn),
        ]
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let recorded = &requests[0];
    assert_eq!(recorded.method, "POST");
    assert_eq!(recorded.path, "/v1/chat/completions");
    assert_eq!(
        recorded.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        recorded.headers.get("accept").map(String::as_str),
        Some("text/event-stream")
    );

    let body = recorded.json_body();
    assert_eq!(body["model"], "openai/gpt-test");
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(body["max_tokens"], 321);
    assert_eq!(body["temperature"], 0.25);
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "You are terse."})
    );
    assert_eq!(
        body["messages"][1],
        json!({"role": "user", "content": "hello"})
    );
    assert_eq!(
        body["messages"][2]["tool_calls"][0]["function"]["name"],
        "read_file"
    );
    let arguments = body["messages"][2]["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .expect("arguments string");
    assert_eq!(
        serde_json::from_str::<Value>(arguments).expect("arguments JSON"),
        json!({"path": "Cargo.toml"})
    );
    assert_eq!(
        body["messages"][3],
        json!({"role": "tool", "content": "file body", "tool_call_id": "call_1"})
    );
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    assert_eq!(body["tools"][0]["function"]["description"], "Read a file");
    assert_eq!(
        body["tools"][0]["function"]["parameters"],
        json!({"type": "object"})
    );
}

#[tokio::test]
async fn openrouter_config_sends_auth_and_attribution_headers() {
    let server = MockServer::start(vec![Reply::sse(&done_after("ok"))]).await;
    let mut config = OpenAiCompatConfig::openrouter("sk-or-test-key");
    config.base_url = server.base_url();
    let provider = build_provider(config);

    let chunks = collect_stream(&provider, simple_request("hi")).await;
    assert!(chunks.iter().all(Result::is_ok));

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let headers = &requests[0].headers;
    assert_eq!(
        headers.get("authorization").map(String::as_str),
        Some("Bearer sk-or-test-key")
    );
    assert_eq!(
        headers.get("http-referer").map(String::as_str),
        Some(DEFAULT_APP_REFERER)
    );
    assert_eq!(
        headers.get("x-title").map(String::as_str),
        Some(DEFAULT_APP_TITLE)
    );
}

#[tokio::test]
async fn omits_auth_and_attribution_headers_when_not_configured() {
    for api_key in [None, Some("")] {
        let server = MockServer::start(vec![Reply::sse(&done_after("ok"))]).await;
        let provider = build_provider(test_config(server.base_url(), api_key, 1));

        let chunks = collect_stream(&provider, simple_request("hi")).await;
        assert!(chunks.iter().all(Result::is_ok));

        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let headers = &requests[0].headers;
        assert!(!headers.contains_key("authorization"));
        assert!(!headers.contains_key("http-referer"));
        assert!(!headers.contains_key("x-title"));
    }
}

#[tokio::test]
async fn provider_debug_output_redacts_api_key() {
    let provider = build_provider(OpenAiCompatConfig::openrouter("sk-provider-secret"));
    let rendered = format!("{provider:?}");

    assert!(!rendered.contains("sk-provider-secret"));
    assert!(rendered.contains("[REDACTED]"));
}

#[tokio::test]
async fn parses_fragmented_crlf_sse_with_utf8_comment_and_multiline_data() {
    let body = concat!(
        ": OPENROUTER PROCESSING\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"A\u{2014}\u{2713}\"},\r\n",
        "data: \"finish_reason\":\"stop\"}]}\r\n",
        "\r\n",
        "data: [DONE]\r\n",
        "\r\n",
    );
    let bytes = body.as_bytes();
    let em_dash_start = body.find('\u{2014}').expect("em dash present");
    let done_start = body.find("[DONE]").expect("DONE present");
    let split_points = [
        body.find("OPENROUTER").expect("comment") + 4,
        body.find("finish_reason").expect("finish reason") + 5,
        em_dash_start + 1,
        em_dash_start + 2,
        done_start + 2,
    ];
    let mut sorted_points = split_points.to_vec();
    sorted_points.sort_unstable();
    let mut chunks = Vec::new();
    let mut start = 0;
    for end in sorted_points {
        if end > start && end < bytes.len() {
            chunks.push(bytes[start..end].to_vec());
            start = end;
        }
    }
    if start < bytes.len() {
        chunks.push(bytes[start..].to_vec());
    }

    let server = MockServer::start(vec![Reply::sse_chunks(chunks, Duration::from_millis(5))]).await;
    let provider = build_provider(test_config(server.base_url(), None, 1));

    let chunks = unwrap_chunks(collect_stream(&provider, simple_request("hi")).await);
    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("A\u{2014}\u{2713}".to_string()),
            StreamChunk::Done(StopReason::EndTurn),
        ]
    );
}

#[tokio::test]
async fn streams_text_and_fragmented_tool_calls_with_usage_before_single_done() {
    let body = sse_stream(&[
        r#"{"choices":[{"delta":{"content":"Hel"}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        r#"{"choices":[{"delta":{"content":"lo"}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"Cargo.toml\"}"}}]}}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":3}}}"#,
        "[DONE]",
    ]);
    let server = MockServer::start(vec![Reply::sse(&body)]).await;
    let provider = build_provider(test_config(server.base_url(), Some("sk-test"), 1));

    let chunks = unwrap_chunks(collect_stream(&provider, simple_request("read Cargo.toml")).await);

    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("Hel".to_string()),
            StreamChunk::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                arguments_delta: "{\"pa".to_string(),
            },
            StreamChunk::TextDelta("lo".to_string()),
            StreamChunk::ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments_delta: "th\":\"Cargo.toml\"}".to_string(),
            },
            StreamChunk::Usage(TokenUsage {
                input_tokens: 12,
                output_tokens: 5,
                cached_input_tokens: 3,
            }),
            StreamChunk::Done(StopReason::ToolUse),
        ]
    );
}

#[tokio::test]
async fn request_timeout_does_not_abort_an_active_stream() {
    let events = [
        "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"c\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let chunks = events
        .iter()
        .map(|event| event.as_bytes().to_vec())
        .collect();
    let server =
        MockServer::start(vec![Reply::sse_chunks(chunks, Duration::from_millis(80))]).await;
    let mut config = test_config(server.base_url(), None, 1);
    config.request_timeout = Duration::from_millis(120);
    let provider = build_provider(config);

    let chunks = timeout(
        Duration::from_secs(2),
        collect_stream(&provider, simple_request("hi")),
    )
    .await
    .expect("active stream must not be aborted by pre-response timeout");
    let chunks = unwrap_chunks(chunks);

    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("a".to_string()),
            StreamChunk::TextDelta("b".to_string()),
            StreamChunk::TextDelta("c".to_string()),
            StreamChunk::Done(StopReason::EndTurn),
        ]
    );
}

#[tokio::test]
async fn maps_explicit_finish_reasons_for_stop_tool_calls_length_and_filter() {
    let cases = [
        ("stop", StopReason::EndTurn),
        ("tool_calls", StopReason::ToolUse),
        ("length", StopReason::MaxTokens),
        ("content_filter", StopReason::Error),
    ];

    for (finish_reason, expected) in cases {
        let payload = format!(
            r#"{{"choices":[{{"delta":{{"content":"x"}},"finish_reason":"{finish_reason}"}}]}}"#
        );
        let body = sse_stream(&[&payload, "[DONE]"]);
        let server = MockServer::start(vec![Reply::sse(&body)]).await;
        let provider = build_provider(test_config(server.base_url(), None, 1));

        let chunks = unwrap_chunks(collect_stream(&provider, simple_request("hi")).await);

        assert_eq!(
            chunks,
            vec![
                StreamChunk::TextDelta("x".to_string()),
                StreamChunk::Done(expected),
            ],
            "finish_reason={finish_reason}"
        );
    }
}

#[tokio::test]
async fn clean_eof_after_explicit_finish_reason_emits_done_once() {
    let body = sse_stream(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]);
    let server = MockServer::start(vec![Reply::sse(&body)]).await;
    let provider = build_provider(test_config(server.base_url(), None, 1));

    let chunks = unwrap_chunks(collect_stream(&provider, simple_request("hi")).await);

    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("ok".to_string()),
            StreamChunk::Done(StopReason::EndTurn),
        ]
    );
}

#[tokio::test]
async fn retries_429_honoring_zero_retry_after_then_succeeds() {
    let server = MockServer::start(vec![
        Reply::error(429, r#"{"error":{"message":"slow down"}}"#).with_header("Retry-After", "0"),
        Reply::sse(&done_after("ok")),
    ])
    .await;
    let mut config = test_config(server.base_url(), Some("sk-test"), 3);
    config.retry_base_delay = Duration::from_secs(2);
    config.max_retry_delay = Duration::from_secs(5);
    let provider = build_provider(config);

    let chunks = timeout(
        Duration::from_millis(500),
        collect_stream(&provider, simple_request("hi")),
    )
    .await
    .expect("Retry-After: 0 should skip exponential backoff");
    let chunks = unwrap_chunks(chunks);

    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("ok".to_string()),
            StreamChunk::Done(StopReason::EndTurn),
        ]
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn retries_503_then_succeeds_without_duplicate_chunks() {
    let server = MockServer::start(vec![
        Reply::error(503, r#"{"error":{"message":"unavailable"}}"#),
        Reply::sse(&done_after("fresh")),
    ])
    .await;
    let provider = build_provider(test_config(server.base_url(), Some("sk-test"), 3));

    let chunks = unwrap_chunks(collect_stream(&provider, simple_request("hi")).await);

    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("fresh".to_string()),
            StreamChunk::Done(StopReason::EndTurn),
        ]
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn retries_pre_response_transport_failure_then_succeeds() {
    let server = MockServer::start(vec![
        Reply::close_without_response(),
        Reply::sse(&done_after("recovered")),
    ])
    .await;
    let provider = build_provider(test_config(server.base_url(), Some("sk-test"), 2));

    let chunks = unwrap_chunks(collect_stream(&provider, simple_request("hi")).await);

    assert_eq!(
        chunks,
        vec![
            StreamChunk::TextDelta("recovered".to_string()),
            StreamChunk::Done(StopReason::EndTurn),
        ]
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn stops_after_max_attempts_on_repeated_500_and_redacts_key() {
    let server = MockServer::start(vec![
        Reply::error(500, r#"{"error":{"message":"boom for sk-secret-500"}}"#),
        Reply::error(500, r#"{"error":{"message":"boom for sk-secret-500"}}"#),
        Reply::error(500, r#"{"error":{"message":"boom for sk-secret-500"}}"#),
    ])
    .await;
    let provider = build_provider(test_config(server.base_url(), Some("sk-secret-500"), 3));

    let chunks = collect_stream(&provider, simple_request("hi")).await;

    assert_eq!(chunks.len(), 1);
    let error = chunks[0].as_ref().expect_err("500 must fail");
    let rendered = error.to_string();
    assert!(rendered.contains("HTTP 500"), "{rendered}");
    assert!(rendered.contains("boom for [REDACTED]"), "{rendered}");
    assert!(!rendered.contains("sk-secret-500"), "{rendered}");
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn fails_immediately_on_401_without_retry_or_key_leak() {
    let server = MockServer::start(vec![
        Reply::error(401, r#"{"error":{"message":"bad key sk-leak-me"}}"#),
        Reply::sse(&done_after("should-not-retry")),
    ])
    .await;
    let provider = build_provider(test_config(server.base_url(), Some("sk-leak-me"), 3));

    let chunks = collect_stream(&provider, simple_request("hi")).await;

    assert_eq!(chunks.len(), 1);
    let error = chunks[0].as_ref().expect_err("401 must fail");
    assert!(matches!(error, ProviderError::Authentication));
    assert!(!error.to_string().contains("sk-leak-me"));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn fails_immediately_on_other_client_errors_without_retry() {
    for status in [400, 403, 404] {
        let server = MockServer::start(vec![
            Reply::error(status, r#"{"error":{"message":"client error"}}"#),
            Reply::sse(&done_after("should-not-retry")),
        ])
        .await;
        let provider = build_provider(test_config(server.base_url(), Some("sk-test"), 3));

        let chunks = collect_stream(&provider, simple_request("hi")).await;

        assert_eq!(chunks.len(), 1, "status={status}");
        assert!(chunks[0].is_err(), "status={status}");
        assert_eq!(server.requests().len(), 1, "status={status}");
    }
}

#[tokio::test]
async fn mid_stream_error_object_returns_provider_error_instead_of_hanging() {
    let body = sse_stream(&[
        r#"{"choices":[{"delta":{"content":"partial"}}]}"#,
        r#"{"error":{"message":"overloaded"}}"#,
    ]);
    let server = MockServer::start(vec![Reply::sse(&body)]).await;
    let provider = build_provider(test_config(server.base_url(), Some("sk-test"), 1));

    let chunks = timeout(
        Duration::from_secs(1),
        collect_stream(&provider, simple_request("hi")),
    )
    .await
    .expect("mid-stream error must not hang");

    assert_eq!(chunks.len(), 2);
    assert_eq!(
        chunks[0].as_ref().expect("first chunk"),
        &StreamChunk::TextDelta("partial".to_string())
    );
    let error = chunks[1].as_ref().expect_err("stream error expected");
    assert!(matches!(error, ProviderError::Stream(_)));
    assert!(error.to_string().contains("overloaded"));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn premature_eof_without_done_or_finish_reason_returns_provider_error() {
    let body = sse_stream(&[r#"{"choices":[{"delta":{"content":"partial"}}]}"#]);
    let server = MockServer::start(vec![Reply::sse(&body)]).await;
    let provider = build_provider(test_config(server.base_url(), Some("sk-test"), 1));

    let chunks = collect_stream(&provider, simple_request("hi")).await;

    assert_eq!(chunks.len(), 2);
    assert_eq!(
        chunks[0].as_ref().expect("first chunk"),
        &StreamChunk::TextDelta("partial".to_string())
    );
    let error = chunks[1].as_ref().expect_err("premature EOF must fail");
    assert!(matches!(error, ProviderError::Stream(_)));
    assert!(
        !chunks
            .iter()
            .any(|chunk| { matches!(chunk, Ok(StreamChunk::Done(_))) })
    );
}

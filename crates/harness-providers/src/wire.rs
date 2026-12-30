use harness_core::{ChatRequest, Message, ProviderError, Role, StopReason, TokenUsage};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) fn build_request_body(request: &ChatRequest) -> Result<Value, ProviderError> {
    let mut messages = Vec::with_capacity(request.messages.len() + 1);

    if !request.system.is_empty() {
        messages.push(WireMessage {
            role: "system",
            content: request.system.clone(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }

    for message in &request.messages {
        messages.push(convert_message(message)?);
    }

    let tools = request
        .tools
        .iter()
        .map(|tool| WireTool {
            r#type: "function",
            function: WireToolFunction {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: tool.parameters.clone(),
            },
        })
        .collect();

    let wire = WireRequest {
        model: &request.model,
        messages,
        tools,
        max_tokens: request.max_tokens,
        temperature: request.temperature,
        stream: true,
        stream_options: WireStreamOptions {
            include_usage: true,
        },
    };

    serde_json::to_value(wire)
        .map_err(|error| ProviderError::Request(format!("failed to serialize request: {error}")))
}

fn convert_message(message: &Message) -> Result<WireMessage, ProviderError> {
    let role = match message.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };

    let mut tool_calls = Vec::new();
    if message.role == Role::Assistant {
        for call in &message.tool_calls {
            let arguments = serde_json::to_string(&call.arguments).map_err(|error| {
                ProviderError::Request(format!("failed to serialize tool arguments: {error}"))
            })?;
            tool_calls.push(WireToolCall {
                id: call.id.clone(),
                r#type: "function",
                function: WireToolCallFunction {
                    name: call.name.clone(),
                    arguments,
                },
            });
        }
    }

    let tool_call_id = (message.role == Role::Tool)
        .then(|| message.tool_call_id.clone())
        .flatten();

    Ok(WireMessage {
        role,
        content: message.content.clone(),
        tool_calls,
        tool_call_id,
    })
}

#[derive(Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    stream: bool,
    stream_options: WireStreamOptions,
}

#[derive(Serialize)]
struct WireStreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    content: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

#[derive(Serialize)]
struct WireTool {
    r#type: &'static str,
    function: WireToolFunction,
}

#[derive(Serialize)]
struct WireToolFunction {
    name: String,
    description: String,
    parameters: Value,
}

#[derive(Serialize)]
struct WireToolCall {
    id: String,
    r#type: &'static str,
    function: WireToolCallFunction,
}

#[derive(Serialize)]
struct WireToolCallFunction {
    name: String,
    arguments: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StreamChunkPayload {
    #[serde(default)]
    pub choices: Vec<ChunkChoice>,
    #[serde(default)]
    pub usage: Option<WireUsage>,
    #[serde(default)]
    pub error: Option<WireError>,
}

pub(crate) fn parse_stream_chunk(data: &str) -> Result<StreamChunkPayload, ProviderError> {
    serde_json::from_str(data).map_err(|error| {
        ProviderError::InvalidResponse(format!("invalid stream chunk JSON: {error}"))
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChunkChoice {
    #[serde(default)]
    pub delta: ChunkDelta,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ChunkDelta {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<ChunkToolCallDelta>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChunkToolCallDelta {
    pub index: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub function: Option<ChunkFunctionDelta>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChunkFunctionDelta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct WireUsage {
    #[serde(default)]
    pub prompt_tokens: Option<u64>,
    #[serde(default)]
    pub completion_tokens: Option<u64>,
    #[serde(default)]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
}

impl WireUsage {
    pub(crate) fn into_token_usage(self) -> TokenUsage {
        TokenUsage {
            input_tokens: self.prompt_tokens.unwrap_or(0),
            output_tokens: self.completion_tokens.unwrap_or(0),
            cached_input_tokens: self
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens)
                .unwrap_or(0),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct PromptTokensDetails {
    #[serde(default)]
    pub cached_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum WireError {
    Object(WireErrorObject),
    Text(String),
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireErrorObject {
    #[serde(default)]
    pub message: Option<String>,
}

impl WireError {
    pub(crate) fn message(&self) -> Option<&str> {
        match self {
            Self::Object(object) => object.message.as_deref(),
            Self::Text(message) => Some(message),
        }
    }
}

pub(crate) fn map_finish_reason(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        "content_filter" => StopReason::Error,
        _ => StopReason::Error,
    }
}

#[cfg(test)]
mod tests {
    use harness_core::{ChatRequest, Message, Role, StopReason, TokenUsage, ToolCall, ToolSpec};
    use serde_json::json;

    use super::{WireUsage, build_request_body, map_finish_reason, parse_stream_chunk};

    fn sample_request() -> ChatRequest {
        ChatRequest {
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
                        arguments: json!({"path": "Cargo.toml", "limit": 20}),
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
                parameters: json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }),
                mutates_state: false,
            }],
            max_tokens: Some(512),
            temperature: Some(0.5),
        }
    }

    #[test]
    fn serializes_system_tools_tool_calls_and_stream_options() {
        let body = build_request_body(&sample_request()).expect("request body");

        assert_eq!(body["model"], "openai/gpt-test");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["temperature"], 0.5);

        let messages = body["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 4);
        assert_eq!(
            messages[0],
            json!({"role": "system", "content": "You are terse."})
        );
        assert_eq!(messages[1], json!({"role": "user", "content": "hello"}));

        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["content"], "");
        assert_eq!(messages[2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(messages[2]["tool_calls"][0]["type"], "function");
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["name"],
            "read_file"
        );
        let raw_arguments = messages[2]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .expect("arguments must be a JSON string");
        let parsed_arguments: serde_json::Value =
            serde_json::from_str(raw_arguments).expect("arguments string contains JSON");
        assert_eq!(parsed_arguments, json!({"path": "Cargo.toml", "limit": 20}));

        assert_eq!(
            messages[3],
            json!({
                "role": "tool",
                "content": "file body",
                "tool_call_id": "call_1"
            })
        );

        let tools = body["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(
            tools[0],
            json!({
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {
                        "type": "object",
                        "properties": {"path": {"type": "string"}},
                        "required": ["path"]
                    }
                }
            })
        );
    }

    #[test]
    fn omits_absent_system_tools_limits_and_empty_tool_calls() {
        let request = ChatRequest {
            model: "local-model".to_string(),
            system: String::new(),
            messages: vec![Message {
                role: Role::Assistant,
                content: "hi".to_string(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            }],
            tools: Vec::new(),
            max_tokens: None,
            temperature: None,
        };

        let body = build_request_body(&request).expect("request body");

        assert!(body.get("tools").is_none());
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("temperature").is_none());
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["messages"].as_array().expect("messages").len(), 1);
        assert_eq!(
            body["messages"][0],
            json!({"role": "assistant", "content": "hi"})
        );
    }

    #[test]
    fn parses_content_and_fragmented_tool_call_deltas() {
        let payload = parse_stream_chunk(
            r#"{"choices":[{"delta":{"content":"hi","tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\":"}}]},"finish_reason":null}]}"#,
        )
        .expect("valid chunk");

        assert!(payload.error.is_none());
        assert!(payload.usage.is_none());
        let choice = &payload.choices[0];
        assert!(choice.finish_reason.is_none());
        assert_eq!(choice.delta.content.as_deref(), Some("hi"));
        let tool_call = &choice.delta.tool_calls.as_ref().expect("tool calls")[0];
        assert_eq!(tool_call.index, 0);
        assert_eq!(tool_call.id.as_deref(), Some("call_1"));
        let function = tool_call.function.as_ref().expect("function delta");
        assert_eq!(function.name.as_deref(), Some("read_file"));
        assert_eq!(function.arguments.as_deref(), Some(r#"{"path":"#));
    }

    #[test]
    fn parses_usage_only_chunk_and_maps_cached_tokens() {
        let payload = parse_stream_chunk(
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":6}}}"#,
        )
        .expect("valid usage chunk");

        assert!(payload.choices.is_empty());
        assert_eq!(
            payload.usage.expect("usage").into_token_usage(),
            TokenUsage {
                input_tokens: 10,
                output_tokens: 4,
                cached_input_tokens: 6,
            }
        );
    }

    #[test]
    fn usage_defaults_missing_cached_tokens_to_zero() {
        let usage: WireUsage =
            serde_json::from_value(json!({"prompt_tokens": 7, "completion_tokens": 3}))
                .expect("usage");

        assert_eq!(
            usage.into_token_usage(),
            TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
                cached_input_tokens: 0,
            }
        );
    }

    #[test]
    fn maps_finish_reasons_to_core_stop_reasons() {
        let cases = [
            ("stop", StopReason::EndTurn),
            ("tool_calls", StopReason::ToolUse),
            ("function_call", StopReason::ToolUse),
            ("length", StopReason::MaxTokens),
            ("content_filter", StopReason::Error),
            ("something_else", StopReason::Error),
        ];

        for (wire, expected) in cases {
            assert_eq!(map_finish_reason(wire), expected, "finish_reason={wire}");
        }
    }

    #[test]
    fn parses_mid_stream_error_object_and_rejects_invalid_json() {
        let payload = parse_stream_chunk(r#"{"error":{"message":"overloaded"}}"#)
            .expect("error chunk deserializes");
        assert_eq!(
            payload.error.as_ref().and_then(|error| error.message()),
            Some("overloaded")
        );

        let error = parse_stream_chunk("not-json").expect_err("invalid JSON must fail");
        assert!(matches!(
            error,
            harness_core::ProviderError::InvalidResponse(_)
        ));
    }
}

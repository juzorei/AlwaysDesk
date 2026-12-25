//! OpenAI-compatible chat completions client with function/tool calling.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub const DEFAULT_MODEL: &str = "qwen2.5:7b";
pub const DEFAULT_API_KEY_ENV: &str = "ALWAYSDESK_API_KEY";
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_ERROR_SNIPPET_CHARS: usize = 500;

#[derive(Debug, Clone)]
pub struct ModelConfig {
    pub base_url: String,
    pub model: String,
    pub api_key_env: String,
    pub timeout_secs: u64,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            model: DEFAULT_MODEL.to_string(),
            api_key_env: DEFAULT_API_KEY_ENV.to_string(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelResponse {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub finish_reason: Option<String>,
}

/// Usage may be billable even when the provider did not return a usable choice.
#[derive(Debug)]
pub(crate) struct ReportedUsage {
    pub tokens_in: i64,
    pub tokens_out: i64,
}

impl std::fmt::Display for ReportedUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "provider reported {} input and {} output tokens",
            self.tokens_in, self.tokens_out
        )
    }
}

fn with_reported_usage(error: anyhow::Error, value: &Value) -> anyhow::Error {
    let tokens_in = extract_usage(value, "prompt_tokens");
    let tokens_out = extract_usage(value, "completion_tokens");
    if tokens_in.is_none() && tokens_out.is_none() {
        return error;
    }
    error.context(ReportedUsage {
        tokens_in: tokens_in.unwrap_or_default(),
        tokens_out: tokens_out.unwrap_or_default(),
    })
}

pub struct ModelClient {
    config: ModelConfig,
    client: reqwest::Client,
    api_key: Option<String>,
}

impl ModelClient {
    pub fn new(config: ModelConfig) -> Result<Self> {
        let api_key = env_non_empty(&config.api_key_env);
        let client = reqwest::Client::builder()
            .user_agent(concat!("alwaysdesk/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(config.timeout_secs.max(1)))
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self {
            config,
            client,
            api_key,
        })
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }

    pub fn base_url(&self) -> &str {
        &self.config.base_url
    }

    pub async fn complete(&self, messages: &[Value], tools: &Value) -> Result<ModelResponse> {
        let url = chat_completions_url(&self.config.base_url);
        let payload = build_chat_payload(&self.config.model, messages, tools);
        let mut request = self.client.post(&url).json(&payload);
        if let Some(api_key) = &self.api_key {
            request = request.bearer_auth(api_key);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("model request to {url} failed"))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let value = serde_json::from_str::<Value>(&body);
        if !status.is_success() {
            let error = anyhow!(
                "model API error {status}: {}",
                snippet(&body, MAX_ERROR_SNIPPET_CHARS)
            );
            return Err(match value {
                Ok(value) => with_reported_usage(error, &value),
                Err(_) => error,
            });
        }
        let value = value.context("model API returned invalid JSON")?;
        parse_model_response(&value, messages, tools)
            .map_err(|error| with_reported_usage(error, &value))
    }
}

pub fn chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

pub fn build_chat_payload(model: &str, messages: &[Value], tools: &Value) -> Value {
    let mut payload = json!({
        "model": model,
        "messages": messages,
        "stream": false,
    });
    if tools.as_array().is_some_and(|tools| !tools.is_empty()) {
        payload["tools"] = tools.clone();
    }
    payload
}

pub fn parse_model_response(
    value: &Value,
    request_messages: &[Value],
    tools: &Value,
) -> Result<ModelResponse> {
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| anyhow!("model response did not contain choices[0]"))?;
    let message = choice
        .get("message")
        .ok_or_else(|| anyhow!("model response did not contain choices[0].message"))?;
    let content = extract_content(message.get("content"));
    let tool_calls = extract_tool_calls(message.get("tool_calls"))?;
    if content.as_deref().is_none_or(str::is_empty) && tool_calls.is_empty() {
        // Some servers put plain text in `text` instead of `message.content`.
        if let Some(text) = message.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Ok(ModelResponse {
                    content: Some(text.trim().to_string()),
                    tool_calls: Vec::new(),
                    tokens_in: extract_usage(value, "prompt_tokens")
                        .unwrap_or_else(|| estimate_request_tokens(request_messages, tools)),
                    tokens_out: extract_usage(value, "completion_tokens")
                        .unwrap_or_else(|| estimate_tokens(text)),
                    finish_reason: choice
                        .get("finish_reason")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
        }
        bail!("model response contained neither text content nor tool calls");
    }
    let tokens_in = extract_usage(value, "prompt_tokens")
        .unwrap_or_else(|| estimate_request_tokens(request_messages, tools));
    let tokens_out = extract_usage(value, "completion_tokens").unwrap_or_else(|| {
        let mut chars: i64 = content.as_deref().unwrap_or("").len() as i64;
        for call in &tool_calls {
            chars += (call.name.len() + call.arguments.len()) as i64;
        }
        (chars / 4).max(if chars > 0 { 1 } else { 0 })
    });
    Ok(ModelResponse {
        content,
        tool_calls,
        tokens_in,
        tokens_out,
        finish_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn extract_content(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                } else if let Some(text) = part.get("content").and_then(Value::as_str) {
                    out.push_str(text);
                }
            }
            let trimmed = out.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn extract_tool_calls(value: Option<&Value>) -> Result<Vec<ToolCall>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let array = value
        .as_array()
        .ok_or_else(|| anyhow!("message.tool_calls must be an array"))?;
    let mut calls = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("call_{}", index + 1));
        let function = item.get("function").unwrap_or(item);
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| anyhow!("tool call {index} is missing function.name"))?;
        let arguments = match function.get("arguments") {
            None | Some(Value::Null) => "{}".to_string(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => serde_json::to_string(other)?,
        };
        calls.push(ToolCall {
            id,
            name: name.to_string(),
            arguments,
        });
    }
    Ok(calls)
}

fn extract_usage(value: &Value, key: &str) -> Option<i64> {
    value
        .get("usage")
        .and_then(|usage| usage.get(key))
        .and_then(Value::as_i64)
        .filter(|tokens| *tokens >= 0)
}

fn estimate_request_tokens(messages: &[Value], tools: &Value) -> i64 {
    let mut size = serde_json::to_string(messages)
        .map(|text| text.len())
        .unwrap_or(0) as i64;
    size += serde_json::to_string(tools)
        .map(|text| text.len())
        .unwrap_or(0) as i64;
    (size / 4).max(if size > 0 { 1 } else { 0 })
}

fn estimate_tokens(text: &str) -> i64 {
    let chars = text.len() as i64;
    (chars / 4).max(if chars > 0 { 1 } else { 0 })
}

fn snippet(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).collect()
}

fn env_non_empty(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_endpoint_and_payload() {
        assert_eq!(
            chat_completions_url("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.example.com/v1/"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1/chat/completions"
        );
        let messages = vec![json!({"role": "user", "content": "hi"})];
        let tools = json!([]);
        let payload = build_chat_payload("test-model", &messages, &tools);
        assert_eq!(payload["model"], "test-model");
        assert_eq!(payload["messages"][0]["content"], "hi");
        assert_eq!(payload["stream"], false);
        assert!(payload.get("tools").is_none());
        let tools = json!([{"type": "function", "function": {"name": "list_tasks"}}]);
        let payload = build_chat_payload("test-model", &messages, &tools);
        assert_eq!(payload["tools"][0]["function"]["name"], "list_tasks");
    }

    #[test]
    fn parses_text_response_and_usage() {
        let value = json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Hello there"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 12, "completion_tokens": 5}
        });
        let response = parse_model_response(&value, &[], &json!([])).unwrap();
        assert_eq!(response.content.as_deref(), Some("Hello there"));
        assert!(response.tool_calls.is_empty());
        assert_eq!(response.tokens_in, 12);
        assert_eq!(response.tokens_out, 5);
        assert_eq!(response.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn parses_tool_call_responses_and_object_arguments() {
        let value = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_abc",
                            "type": "function",
                            "function": {"name": "remember", "arguments": "{\"content\":\"x\"}"}
                        },
                        {
                            "type": "function",
                            "function": {"name": "list_tasks", "arguments": {}}
                        }
                    ]
                }
            }]
        });
        let response = parse_model_response(&value, &[], &json!([])).unwrap();
        assert!(response.content.is_none());
        assert_eq!(response.tool_calls.len(), 2);
        assert_eq!(response.tool_calls[0].id, "call_abc");
        assert_eq!(response.tool_calls[0].name, "remember");
        assert_eq!(response.tool_calls[0].arguments, "{\"content\":\"x\"}");
        assert_eq!(response.tool_calls[1].id, "call_2");
        assert_eq!(response.tool_calls[1].arguments, "{}");
        assert!(response.tokens_in >= 0);
    }

    #[test]
    fn parses_content_parts_and_rejects_empty_responses() {
        let value = json!({
            "choices": [{
                "message": {"content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}
            }]
        });
        let response = parse_model_response(&value, &[], &json!([])).unwrap();
        assert_eq!(response.content.as_deref(), Some("ab"));

        let empty = json!({"choices": [{"message": {"role": "assistant", "content": null}}]});
        assert!(parse_model_response(&empty, &[], &json!([])).is_err());
        let missing = json!({"choices": []});
        assert!(parse_model_response(&missing, &[], &json!([])).is_err());
    }

    #[test]
    fn build_omits_api_key_when_env_missing() {
        let config = ModelConfig {
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "test".into(),
            api_key_env: "ALWAYSDESK_TEST_SURELY_UNSET_KEY".into(),
            timeout_secs: 1,
        };
        let client = ModelClient::new(config).unwrap();
        assert_eq!(client.model(), "test");
        assert!(client.api_key.is_none());
    }
}

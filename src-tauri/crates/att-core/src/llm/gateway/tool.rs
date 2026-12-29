//! 工具协议使用完整回合。模型可在同一回合先输出说明，再发出多个调用。
//! 等到结束原因明确后才分发，避免把中间说明写入最终正文，或执行被截断的参数。

use super::{open, request_body, ChatMessage, ChatOptions, Endpoint, Protocol};
use crate::llm::errors::{classify_transport, redact_secrets, LlmError, CODE_OUTPUT_TRUNCATED, CODE_PROVIDER};
use crate::llm::tools::Tool;
use serde_json::{json, Value};
use std::time::Duration;

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

pub enum Turn {
    Text(String),
    Calls(Vec<Call>),
}

pub struct Session {
    endpoint: Endpoint,
    options: ChatOptions,
    url: String,
    body: Value,
}

impl Session {
    pub fn new(
        endpoint: Endpoint,
        model: &str,
        messages: &[ChatMessage],
        tools: &[Tool],
        options: ChatOptions,
    ) -> Self {
        let (url, mut body) = request_body(&endpoint, model, messages, &options, false);
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|tool| match endpoint.spec.protocol {
                    Protocol::OpenAiCompat => json!({
                        "type":"function",
                        "function":{"name": tool.name, "description":tool.description, "parameters":tool.parameters}
                    }),
                    Protocol::Anthropic => json!({
                        "name":tool.name, "description":tool.description, "input_schema":tool.parameters
                    }),
                })
                .collect(),
        );
        Self { endpoint, options, url, body }
    }

    pub fn redact(&self, text: &str) -> String {
        redact_secrets(text, &self.endpoint.secrets())
    }

    /// 只重试当轮模型请求，历史工具结果保留在请求体内，不重放工具。
    pub async fn next(&mut self) -> Result<Turn, LlmError> {
        let mut attempt = 0;
        let response = loop {
            match self.request().await {
                Err(error) if attempt < self.options.retries && error.retryable() => {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                }
                result => break result?,
            }
        };
        if !response["error"].is_null() {
            return Err(malformed());
        }
        let (assistant, turn) = match self.endpoint.spec.protocol {
            Protocol::OpenAiCompat => parse_openai(&response)?,
            Protocol::Anthropic => parse_anthropic(&response)?,
        };
        if let Turn::Calls(calls) = &turn {
            // 参数可能进入业务层的追问或操作提示，遇到回显密钥的参数直接拒绝，避免改写后误执行。
            let key = &self.endpoint.api_key;
            if key.len() >= 3 && calls.iter().any(|c| c.arguments.to_string().contains(key)) {
                return Err(malformed());
            }
            self.messages().push(assistant);
        }
        Ok(turn)
    }

    async fn request(&mut self) -> Result<Value, LlmError> {
        let mut response =
            open(&self.endpoint, &self.url, &mut self.body, self.options.timeout).await.map_err(|error| {
                if matches!(error.status, Some(400 | 422)) && super::rejects_param(&error.message, "tool") {
                    LlmError::plain("tools_unsupported", "模型拒绝工具调用，请选择支持工具的模型或关闭智能体模式")
                } else {
                    error
                }
            })?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| classify_transport(&e, &self.endpoint.secrets()))? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(LlmError::plain(CODE_PROVIDER, "模型单轮工具响应过大，请缩短输入后重试"));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| malformed())
    }

    fn messages(&mut self) -> &mut Vec<Value> {
        self.body["messages"].as_array_mut().expect("网关构造的 messages 为数组")
    }

    pub fn submit(&mut self, results: Vec<(String, String)>) {
        match self.endpoint.spec.protocol {
            Protocol::OpenAiCompat => self.messages().extend(
                results.into_iter().map(|(id, content)| json!({"role":"tool", "tool_call_id":id, "content":content})),
            ),
            // 同一轮所有结果必须合在紧跟 assistant 的一条 user 消息内。
            Protocol::Anthropic => {
                let blocks: Vec<_> = results
                    .into_iter()
                    .map(|(id, content)| json!({"type":"tool_result", "tool_use_id":id, "content":content}))
                    .collect();
                self.messages().push(json!({"role":"user", "content":blocks}));
            }
        }
    }
}

fn malformed() -> LlmError {
    LlmError::plain(CODE_PROVIDER, "模型工具响应无效或不完整，请确认模型支持工具调用")
}

fn truncated() -> LlmError {
    LlmError::plain(CODE_OUTPUT_TRUNCATED, "工具调用或正文被截断，请在模型设置中调大 Max Tokens")
}

fn field(value: &Value) -> Result<String, LlmError> {
    value.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned).ok_or_else(malformed)
}

fn parse_openai(response: &Value) -> Result<(Value, Turn), LlmError> {
    let choice = &response["choices"][0];
    let message = &choice["message"];
    let calls = &message["tool_calls"];
    if choice["finish_reason"] == "length" {
        return Err(truncated());
    }
    if (!message["role"].is_null() && message["role"] != "assistant") || !message["function_call"].is_null() {
        return Err(malformed());
    }
    match choice["finish_reason"].as_str() {
        Some("stop") if calls.is_null() || calls.as_array().is_some_and(Vec::is_empty) => {
            Ok((Value::Null, Turn::Text(field(&message["content"])?)))
        }
        Some("tool_calls") => {
            let mut batch = Vec::new();
            for call in calls.as_array().filter(|a| !a.is_empty()).ok_or_else(malformed)? {
                if call["type"] != "function" {
                    return Err(malformed());
                }
                let function = &call["function"];
                batch.push(Call {
                    id: field(&call["id"])?,
                    name: field(&function["name"])?,
                    arguments: serde_json::from_str(function["arguments"].as_str().ok_or_else(malformed)?)
                        .map_err(|_| malformed())?,
                });
            }
            // 兼容端点可能要求回传 reasoning_content、签名等上下文，不能只留下调用参数。
            let mut assistant = message.clone();
            assistant["role"] = json!("assistant");
            Ok((assistant, Turn::Calls(batch)))
        }
        _ => Err(malformed()),
    }
}

fn parse_anthropic(response: &Value) -> Result<(Value, Turn), LlmError> {
    if matches!(response["stop_reason"].as_str(), Some("max_tokens" | "model_context_window_exceeded")) {
        return Err(truncated());
    }
    if !response["role"].is_null() && response["role"] != "assistant" {
        return Err(malformed());
    }
    let mut text = String::new();
    let mut batch = Vec::new();
    for block in response["content"].as_array().ok_or_else(malformed)? {
        match block["type"].as_str() {
            Some("text") => text.push_str(block["text"].as_str().ok_or_else(malformed)?),
            Some("tool_use") => batch.push(Call {
                id: field(&block["id"])?,
                name: field(&block["name"])?,
                arguments: block["input"].clone(),
            }),
            Some("thinking" | "redacted_thinking") => (),
            _ => return Err(malformed()),
        }
    }
    match response["stop_reason"].as_str() {
        Some("end_turn" | "stop_sequence") if batch.is_empty() => Ok((Value::Null, Turn::Text(text))),
        Some("tool_use") if !batch.is_empty() => {
            let assistant = json!({"role":"assistant", "content":response["content"]});
            Ok((assistant, Turn::Calls(batch)))
        }
        _ => Err(malformed()),
    }
}

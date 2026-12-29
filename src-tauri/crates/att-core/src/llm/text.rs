//! 翻译与助手的无状态流式文本任务。首个有效增量后禁止重试，不把残稿当作完成。
use crate::llm::errors::{
    LlmError, CODE_INPUT_TOO_LONG, CODE_OUTPUT_TRUNCATED, CODE_PROVIDER, CODE_UNSUPPORTED_PROVIDER,
};
use crate::llm::gateway::{self, ChatOptions, Endpoint, StreamBudget};
use crate::llm::store::RuntimeTarget;
use crate::llm::{registry, timeouts};
use std::time::Duration;

pub(crate) async fn stream(
    target: &RuntimeTarget,
    stage: &str,
    chars: usize,
    messages: &[gateway::ChatMessage],
    mut on_delta: impl FnMut(&str),
) -> Result<(), LlmError> {
    let spec = registry::get(&target.profile.provider).ok_or_else(|| {
        LlmError::plain(CODE_UNSUPPORTED_PROVIDER, format!("未知服务商：{}", target.profile.provider))
    })?;
    let endpoint =
        Endpoint::resolve(spec, target.profile.api_base.as_deref(), &target.api_key, &target.profile.extra_headers)?;
    let params = &target.model.params;
    let budget = timeouts::derive(params.timeout_s, chars);
    let options = ChatOptions {
        max_tokens: params.max_tokens,
        temperature: Some(params.temperature),
        timeout: budget.request,
        retries: 0,
        reasoning_effort: params.reasoning_effort.clone(),
    };
    let stream_budget = StreamBudget { first_token: budget.first_token, chunk_idle: budget.chunk_idle };
    let model = target.model.model.as_str();
    tracing::info!(model, stage, chars, "文本生成：开始请求");

    let retries = params.retries.max(0) as u32;
    let mut attempt = 0;
    loop {
        let mut filter = ThinkFilter::default();
        let mut shown = false;
        let result = gateway::chat_stream(&endpoint, model, messages, &options, stream_budget, |delta| {
            let visible = filter.push(delta);
            if !visible.is_empty() {
                shown |= !visible.trim().is_empty();
                on_delta(&visible);
            }
        })
        .await;
        let error = match result {
            Ok(result) => {
                let rest = filter.finish();
                if !rest.is_empty() {
                    shown = true;
                    on_delta(&rest);
                }
                if result.truncated() {
                    truncated_error(shown, params.max_tokens)
                } else if !shown {
                    LlmError::new(CODE_PROVIDER, "模型没有返回正文")
                } else {
                    return Ok(());
                }
            }
            Err(error) if !shown && error.retryable() && attempt < retries => {
                attempt += 1;
                tracing::warn!(model, stage, error_code = error.code, attempt, "文本生成：请求失败，重试");
                tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                continue;
            }
            Err(error) => context_overflow(error),
        };
        // 上游报错可能回显请求内容：日志只留错误码和状态码，完整原因只给界面
        tracing::warn!(model, stage, error_code = error.code, status = ?error.status, "文本生成：请求失败");
        return Err(error);
    }
}

/// 达到 Max Tokens：内容不完整，必须让用户看到，不当成完整结果。
fn truncated_error(shown: bool, max_tokens: i64) -> LlmError {
    if !shown {
        return LlmError::new(CODE_OUTPUT_TRUNCATED, format!("模型的思考占满了 max_tokens={max_tokens}，正文为空"));
    }
    LlmError::plain(
        CODE_OUTPUT_TRUNCATED,
        format!(
            "内容不完整：输出达到 Max Tokens 上限（{max_tokens}）。请缩小选区，或在 设置 → LLM 服务 里调大 Max Tokens"
        ),
    )
}

/// 上游说超出上下文长度：换成可照做的提示，并保留原因。
fn context_overflow(error: LlmError) -> LlmError {
    const MARKERS: [&str; 6] = [
        "context length",
        "context_length",
        "maximum context",
        "prompt is too long",
        "too many tokens",
        "reduce the length",
    ];
    let lowered = error.message.to_lowercase();
    if !MARKERS.iter().any(|marker| lowered.contains(marker)) {
        return error;
    }
    LlmError {
        code: CODE_INPUT_TOO_LONG,
        status: error.status,
        user_message: format!("选中的内容超出模型可处理的范围，请缩小选区（{}）", error.message),
        message: error.message,
    }
}

/// 去掉流开头的 `<think>…</think>`（部分本地模型把思考写进正文）。正文里再出现的不动。
#[derive(Default)]
struct ThinkFilter {
    held: String,
    state: ThinkState,
}

#[derive(Default, PartialEq)]
enum ThinkState {
    /// 还分不清开头是不是思考块
    #[default]
    Probing,
    Thinking,
    /// 思考块刚结束：吃掉紧跟着的空行
    Trimming,
    Passing,
}

impl ThinkFilter {
    const OPEN: &'static str = "<think>";
    const CLOSE: &'static str = "</think>";

    fn push(&mut self, delta: &str) -> String {
        if self.state == ThinkState::Passing {
            return delta.to_string();
        }
        self.held.push_str(delta);
        if self.state == ThinkState::Probing {
            let head = self.held.trim_start();
            if head.starts_with(Self::OPEN) {
                self.state = ThinkState::Thinking;
            } else if !Self::OPEN.starts_with(head) {
                self.state = ThinkState::Passing;
                return std::mem::take(&mut self.held);
            } else {
                return String::new();
            }
        }
        if self.state == ThinkState::Thinking {
            let Some(end) = self.held.find(Self::CLOSE) else { return String::new() };
            self.held.drain(..end + Self::CLOSE.len());
            self.state = ThinkState::Trimming;
        }
        let visible = self.held.trim_start().to_string();
        if !visible.is_empty() {
            self.state = ThinkState::Passing;
            self.held.clear();
        }
        visible
    }

    /// 流正常结束：还没判明的开头就是正文；没闭合的思考块不当正文。
    fn finish(self) -> String {
        if self.state == ThinkState::Probing {
            self.held.trim_start().to_string()
        } else {
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 思考块过滤_跨增量_正文里的不动() {
        let feed = |parts: &[&str]| {
            let mut filter = ThinkFilter::default();
            let mut out: String = parts.iter().map(|part| filter.push(part)).collect();
            out.push_str(&filter.finish());
            out
        };
        assert_eq!(feed(&["  ", "  name"]), "    name");
        assert_eq!(feed(&["<th", "ink>想", "</thi", "nk>\n", "\n译文"]), "译文");
        assert_eq!(feed(&["译", "文 <think>保留</think>"]), "译文 <think>保留</think>");
        assert_eq!(feed(&["<", "T> 泛型"]), "<T> 泛型");
        assert_eq!(feed(&["<think>没说完"]), "", "没闭合的思考块不当正文");
        assert_eq!(feed(&["<th"]), "<th", "流结束时还没判明的按正文算");
    }
}

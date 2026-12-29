//! 划词翻译：译文、学习解读、追问的一次流式请求。
//!
//! 会话状态（原文、译文、对话）由悬浮窗页面持有，每次请求带上所需上下文，这里不落盘、不缓存；
//! 日志只记字数、模型和错误码，不记原文、译文、追问，也不记可能回显内容的上游报错原文。

mod prompt;

use crate::llm::errors::{LlmError, CODE_INPUT_TOO_LONG, CODE_MODEL_NOT_FOUND, CODE_NO_MODEL};
use crate::llm::store::RuntimeTarget;
use crate::llm::text;
use crate::state::CoreState;
use serde::Deserialize;

/// 可选语言：(语种码, 中文名)。源语言另有 `auto`。
pub const LANGUAGES: [(&str, &str); 9] = [
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁体中文"),
    ("en", "英语"),
    ("ja", "日语"),
    ("ko", "韩语"),
    ("fr", "法语"),
    ("de", "德语"),
    ("es", "西班牙语"),
    ("ru", "俄语"),
];

pub fn language_name(code: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|(candidate, _)| *candidate == code).map(|(_, name)| *name)
}

/// 单次选中文字的上限（字符数）：超过时直接请用户缩小选区，不截断。
pub const MAX_SOURCE_CHARS: usize = 16_000;
/// 追问时整段上下文（原文、译文、解读、历史对话、问题）的上限。
pub const MAX_CHAT_CHARS: usize = 48_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    #[default]
    Translate,
    Explain,
    Chat,
}

impl Stage {
    fn label(self) -> &'static str {
        match self {
            Stage::Translate => "译文",
            Stage::Explain => "解读",
            Stage::Chat => "追问",
        }
    }
}

/// 已经完成的一轮追问。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Turn {
    pub question: String,
    pub answer: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Request {
    pub stage: Stage,
    /// 选中的原文
    pub text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub explain_lang: String,
    /// 解读、追问阶段的上下文
    pub translation: String,
    pub explanation: String,
    pub history: Vec<Turn>,
    pub question: String,
    /// None / 空串 = 设置里的翻译模型，再没有就用默认模型
    pub model_id: Option<String>,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            stage: Stage::Translate,
            text: String::new(),
            source_lang: "auto".into(),
            target_lang: "zh-CN".into(),
            explain_lang: "zh-CN".into(),
            translation: String::new(),
            explanation: String::new(),
            history: Vec::new(),
            question: String::new(),
            model_id: None,
        }
    }
}

impl Request {
    /// 参数检查：越界一律报错，不截断、不替用户改。
    pub fn validate(&self) -> Result<(), LlmError> {
        let invalid = |message: String| Err(LlmError::plain(CODE_INPUT_TOO_LONG, message));
        if self.text.trim().is_empty() {
            return invalid("没有要翻译的文字".into());
        }
        if self.source_lang != "auto" && language_name(&self.source_lang).is_none() {
            return invalid(format!("不支持的源语言：{}", self.source_lang));
        }
        for code in [&self.target_lang, &self.explain_lang] {
            if language_name(code).is_none() {
                return invalid(format!("不支持的语言：{code}"));
            }
        }
        let source = self.text.chars().count();
        if source > MAX_SOURCE_CHARS {
            return invalid(format!("选中的文字有 {source} 字，超过单次上限 {MAX_SOURCE_CHARS} 字，请缩小选区"));
        }
        if self.stage == Stage::Chat {
            if self.question.trim().is_empty() {
                return invalid("追问不能为空".into());
            }
            if self.context_chars() > MAX_CHAT_CHARS {
                return invalid("本轮对话太长，请重新翻译后再追问".into());
            }
        }
        Ok(())
    }

    /// 这次请求会发给模型的内容字数（不含提示词）。
    fn context_chars(&self) -> usize {
        let count = |text: &str| text.chars().count();
        let base = count(&self.text);
        match self.stage {
            Stage::Translate => base,
            Stage::Explain => base + count(&self.translation),
            Stage::Chat => {
                base + count(&self.translation)
                    + count(&self.explanation)
                    + count(&self.question)
                    + self.history.iter().map(|turn| count(&turn.question) + count(&turn.answer)).sum::<usize>()
            }
        }
    }
}

/// 选定本次用的模型：请求指定 → 设置里的翻译模型 → 默认模型。
/// 指定的模型已被删除时明确报错，不悄悄换成别的模型（内容会发给另一家服务商）。
pub fn resolve_model(core: &CoreState, requested: Option<&str>) -> Result<RuntimeTarget, LlmError> {
    if core.llm.default_model_id().is_none() {
        return Err(LlmError::plain(CODE_NO_MODEL, "请先配置 LLM 服务"));
    }
    let configured = core.read_settings(|settings| settings.translate_model_id.clone());
    let id = requested.map(str::trim).filter(|id| !id.is_empty()).map(str::to_string).or(configured);
    if let Some(id) = id.as_deref() {
        if core.llm.get_model(id).is_none() {
            return Err(LlmError::plain(CODE_MODEL_NOT_FOUND, "选定的翻译模型已被删除，请重新选择模型"));
        }
    }
    core.llm.resolve_runtime(id.as_deref())
}

/// 执行一次流式请求，正文增量经 `on_delta` 送出（已去掉开头的思考块）。
///
/// 首个增量之前遇到网络、限流、上游故障才重试；已经有内容之后出错直接报错，由界面保留已有内容并给出重试。
pub async fn run(core: &CoreState, request: &Request, on_delta: impl FnMut(&str)) -> Result<(), LlmError> {
    request.validate()?;
    let target = resolve_model(core, request.model_id.as_deref())?;
    text::stream(&target, request.stage.label(), request.context_chars(), &prompt::build_messages(request), on_delta)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::errors::CODE_OUTPUT_TRUNCATED;
    use crate::llm::store::{ModelItemCreate, ModelParams, ProfileCreate};
    use crate::llm::testing::{stub_routes, StubRoute};
    use std::collections::BTreeMap;
    use tokio::sync::mpsc::UnboundedReceiver;

    struct Fixture {
        core: CoreState,
        root: std::path::PathBuf,
        models: Vec<String>,
        requests: UnboundedReceiver<String>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    async fn fixture(routes: Vec<StubRoute>, models: &[&str]) -> Fixture {
        let (base, requests) = stub_routes(routes).await;
        let root = std::env::temp_dir().join(format!("att-translate-{}", uuid::Uuid::new_v4()));
        let core = CoreState::init(&root.join("data"), crate::Platform::Macos).unwrap();
        let mut ids = Vec::new();
        if !models.is_empty() {
            let profile = core
                .llm
                .create_profile(ProfileCreate {
                    provider: "custom".into(),
                    name: "桩".into(),
                    api_key: "sk-stub-key-0001".into(),
                    api_base: Some(format!("{base}/v1")),
                    extra_headers: BTreeMap::new(),
                    extra_query: BTreeMap::new(),
                })
                .unwrap();
            for model in models {
                let (created, _) = core
                    .llm
                    .create_models(vec![ModelItemCreate {
                        profile_id: profile.id.clone(),
                        model: (*model).into(),
                        display_name: String::new(),
                        params: Some(ModelParams { retries: 1, ..Default::default() }),
                        set_default: false,
                    }])
                    .unwrap();
                ids.push(created[0].id.clone());
            }
        }
        Fixture { core, root, models: ids, requests }
    }

    fn sse(events: &[&str]) -> StubRoute {
        StubRoute::sse("POST /v1/chat/completions", events)
    }

    fn translate(text: &str) -> Request {
        Request { text: text.into(), ..Default::default() }
    }

    async fn collect(core: &CoreState, request: &Request) -> (String, Result<(), LlmError>) {
        let mut text = String::new();
        let result = run(core, request, |delta| text.push_str(delta)).await;
        (text, result)
    }

    #[tokio::test]
    async fn 译文_流式送出_用设置里的翻译模型_不受优化预设影响() {
        let mut fx = fixture(
            vec![sse(&[
                r#"{"choices":[{"delta":{"content":"<think>先想"}}]}"#,
                r#"{"choices":[{"delta":{"content":"一下</think>\n\n反向"}}]}"#,
                r#"{"choices":[{"delta":{"content":"传播"},"finish_reason":"stop"}]}"#,
            ])],
            &["default-model", "translate-model"],
        )
        .await;
        let model = fx.models[1].clone();
        fx.core.update_settings(|s| s.translate_model_id = Some(model)).unwrap();
        let (text, result) = collect(&fx.core, &translate("Backpropagation")).await;
        result.unwrap();
        assert_eq!(text, "反向传播", "思考块不进正文");
        let sent = fx.requests.recv().await.unwrap();
        assert!(sent.contains(r#""model":"translate-model""#), "{sent}");
        assert!(sent.contains("你是词典") && !sent.contains("语音转写文本的整理器"));

        // 悬浮窗里临时换的模型优先，默认模型不变
        let request = Request { model_id: Some(fx.models[0].clone()), ..translate("Backpropagation") };
        collect(&fx.core, &request).await.1.unwrap();
        assert!(fx.requests.recv().await.unwrap().contains(r#""model":"default-model""#));
        assert_eq!(fx.core.llm.default_model_id().as_ref(), Some(&fx.models[0]));
    }

    #[tokio::test]
    async fn 没有模型_模型已删除_都明确报错() {
        let fx = fixture(vec![], &[]).await;
        let error = collect(&fx.core, &translate("hi")).await.1.unwrap_err();
        assert_eq!((error.code, error.user_message.as_str()), (CODE_NO_MODEL, "请先配置 LLM 服务"));

        let fx = fixture(vec![], &["m"]).await;
        fx.core.update_settings(|s| s.translate_model_id = Some("mdl-gone".into())).unwrap();
        let error = collect(&fx.core, &translate("hi")).await.1.unwrap_err();
        assert_eq!(error.code, CODE_MODEL_NOT_FOUND);
        assert!(error.user_message.contains("已被删除"), "{}", error.user_message);
    }

    #[tokio::test]
    async fn 输出被截断_保留已出内容并报不完整() {
        let fx = fixture(
            vec![sse(&[
                r#"{"choices":[{"delta":{"content":"前半段"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#,
            ])],
            &["m"],
        )
        .await;
        let (text, result) = collect(&fx.core, &translate("A long passage.")).await;
        assert_eq!(text, "前半段");
        let error = result.unwrap_err();
        assert_eq!(error.code, CODE_OUTPUT_TRUNCATED);
        assert!(error.user_message.contains("内容不完整") && error.user_message.contains("缩小选区"));
    }

    #[tokio::test]
    async fn 超长选区不请求上游_上游说超上下文时提示缩小选区() {
        let mut fx = fixture(
            vec![StubRoute::json(
                "POST /v1/chat/completions",
                400,
                r#"{"error":{"message":"This model's maximum context length is 8192 tokens"}}"#,
            )],
            &["m"],
        )
        .await;
        let error = collect(&fx.core, &translate(&"a".repeat(MAX_SOURCE_CHARS + 1))).await.1.unwrap_err();
        assert_eq!(error.code, CODE_INPUT_TOO_LONG);
        assert!(error.user_message.contains("16001 字") && error.user_message.contains("请缩小选区"));
        assert!(fx.requests.try_recv().is_err(), "不截断、不发送");

        let error = collect(&fx.core, &translate("hello world.")).await.1.unwrap_err();
        assert_eq!(error.code, CODE_INPUT_TOO_LONG);
        assert!(error.user_message.contains("请缩小选区") && error.user_message.contains("8192"));
    }

    #[tokio::test]
    async fn 首个增量前的暂时故障按模型设置重试_鉴权失败不重试且脱敏() {
        let mut fx =
            fixture(vec![StubRoute::json("POST /v1/chat/completions", 503, r#"{"error":{"message":"busy"}}"#)], &["m"])
                .await;
        assert!(collect(&fx.core, &translate("hi")).await.1.is_err());
        assert!(fx.requests.recv().await.is_some() && fx.requests.recv().await.is_some(), "重试一次");
        assert!(fx.requests.try_recv().is_err());

        let mut fx = fixture(
            vec![StubRoute::json(
                "POST /v1/chat/completions",
                401,
                r#"{"error":{"message":"bad api key: sk-stub-key-0001"}}"#,
            )],
            &["m"],
        )
        .await;
        let error = collect(&fx.core, &translate("hi")).await.1.unwrap_err();
        assert!(!error.user_message.contains("sk-stub-key-0001"), "{}", error.user_message);
        assert!(fx.requests.recv().await.is_some());
        assert!(fx.requests.try_recv().is_err(), "确定性失败不重试");
    }

    #[test]
    fn 参数检查_语言与追问() {
        assert!(translate("  ").validate().is_err());
        assert!(Request { target_lang: "xx".into(), ..translate("a") }.validate().is_err());
        assert!(Request { source_lang: "en".into(), ..translate("a") }.validate().is_ok());
        assert!(Request { stage: Stage::Chat, ..translate("a") }.validate().is_err(), "追问不能为空");
        let long = Turn { question: "q".into(), answer: "a".repeat(MAX_CHAT_CHARS) };
        let chat = Request { stage: Stage::Chat, question: "?".into(), history: vec![long], ..translate("a") };
        assert!(chat.validate().unwrap_err().user_message.contains("对话太长"));
    }
}

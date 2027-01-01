//! 阿里云百炼 Qwen 4 实时语音识别（`qwen-audio-4-asr-streaming`）。
//!
//! 协议见百炼文档「Qwen-Audio-ASR-Streaming」的 WebSocket 接入、客户端事件、服务端事件三页：
//! 握手带 `Authorization`，发 `run-task` 并等到 `task-started` 后推二进制 PCM，
//! 收音结束发 `finish-task`，继续收结果直到 `task-finished`。
//!
//! 结果按 `sentence_id` 分句：同一句的中间稿反复覆盖，`sentence_end` 为定稿；定稿可能附带下一句的预览
//! `stash`，只用于字幕，不进最终文本。每句带毫秒时间戳，断线重连时从最后一个连续定稿的句末续传。

use super::doubao::{ConfirmedPrefix, FinishOutcome, Partial, PartialCallback, SttError};
use super::sauc::ErrorKind;
use futures_util::stream::{SplitSink, StreamExt};
use futures_util::SinkExt;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// provider 标识，与设置 `asr_provider` 取值一致。
pub const PROVIDER: &str = "qwen4_asr";
pub const LABEL: &str = "百炼 Qwen 4";
pub const MODEL: &str = "qwen-audio-4-asr-streaming";
/// 提供该模型的地域；API Key 与业务空间都按地域区分，不能混用。
pub const REGIONS: [&str; 3] = [DEFAULT_REGION, "ap-southeast-1", "eu-central-1"];
/// 华北 2（北京）
pub const DEFAULT_REGION: &str = "cn-beijing";

const SAMPLE_RATE: usize = 16_000;
/// 每个二进制帧 100ms，与官方示例一致。
const CHUNK_SAMPLES: usize = SAMPLE_RATE / 10;
/// 握手加上等 `task-started` 的总时限。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// 写失败后等读任务收完剩余事件的上限。
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
/// 实时录音发出 `finish-task` 后等待 `task-finished` 的上限。
pub const FINISH_TIMEOUT: Duration = Duration::from_secs(6);

pub const INCOMPLETE_WARNING: &str = "识别可能不完整：未收到服务端的结束确认";

/// `language_hints` 支持的语种（百炼客户端事件文档）；不在表内的按自动检测处理。
const LANGUAGE_HINTS: [&str; 30] = [
    "zh", "en", "ja", "ko", "vi", "th", "id", "ms", "tl", "hi", "ar", "fr", "de", "es", "pt", "ru", "it", "nl", "sv",
    "da", "fi", "no", "el", "pl", "cs", "hu", "ro", "bg", "hr", "sk",
];

/// 接入配置（密钥为运行期解密后的明文，只活在内存里）。
#[derive(Clone)]
pub struct Qwen4Config {
    pub api_key: String,
    pub workspace_id: String,
    pub region: String,
    /// 测试用：直接指定接入点。正常为 `None`，由地域与业务空间拼出。
    pub endpoint_override: Option<String>,
}

impl std::fmt::Debug for Qwen4Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 不输出密钥
        f.debug_struct("Qwen4Config")
            .field("api_key_set", &!self.api_key.is_empty())
            .field("workspace_id", &self.workspace_id)
            .field("region", &self.region)
            .finish()
    }
}

impl Qwen4Config {
    /// 校验接入配置；缺失时给出可执行的中文提示。
    pub fn ensure(&self) -> Result<(), SttError> {
        if self.api_key.trim().is_empty() {
            return Err(SttError::new(ErrorKind::Auth, "未配置百炼 API Key，请在「设置 → 识别引擎」中填写", ""));
        }
        self.endpoint().map(|_| ())
    }

    /// 服务地址。业务空间 ID 会成为域名的一部分，先限定字符，避免密钥被发往别的主机。
    pub fn endpoint(&self) -> Result<String, SttError> {
        if let Some(endpoint) = &self.endpoint_override {
            return Ok(endpoint.clone());
        }
        let workspace = self.workspace_id.trim();
        if workspace.is_empty() {
            return Err(SttError::new(ErrorKind::Protocol, "未配置百炼业务空间 ID，请在「设置 → 识别引擎」中填写", ""));
        }
        if !is_workspace_id(workspace) {
            return Err(SttError::new(
                ErrorKind::Protocol,
                "百炼业务空间 ID 只能包含字母、数字和连字符",
                "在百炼控制台的业务空间管理里复制",
            ));
        }
        if !REGIONS.contains(&self.region.as_str()) {
            return Err(SttError::new(ErrorKind::Protocol, format!("不支持的百炼地域：{}", self.region), ""));
        }
        Ok(format!("wss://{workspace}.{}.maas.aliyuncs.com/api-ws/v1/inference", self.region))
    }
}

/// 能否作为域名里的一段：字母、数字、连字符，首尾不是连字符。
pub fn is_workspace_id(value: &str) -> bool {
    (1..=63).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

fn language_hint(language: &str) -> Option<String> {
    let base = language.trim().to_ascii_lowercase();
    let base = base.split(['-', '_']).next().unwrap_or_default();
    // 菲律宾语：设置里用 fil，百炼用 tl
    let code = if base == "fil" { "tl" } else { base };
    LANGUAGE_HINTS.contains(&code).then(|| code.to_string())
}

fn run_task(task_id: &str, language: &str) -> Value {
    let mut parameters = json!({
        "format": "pcm",
        "sample_rate": SAMPLE_RATE,
        // 默认只回每句的定稿，边说边出字要显式打开
        "intermediate_result_enabled": true,
        // 长时间停顿时保持连接，否则持续静音会被服务端断开
        "heartbeat": true,
    });
    if let Some(hint) = language_hint(language) {
        parameters["language_hints"] = json!([hint]);
    }
    json!({
        "header": { "action": "run-task", "task_id": task_id, "streaming": "duplex" },
        "payload": {
            "task_group": "audio", "task": "asr", "function": "recognition",
            "model": MODEL, "parameters": parameters, "input": {},
        },
    })
}

fn finish_task(task_id: &str) -> Value {
    json!({
        "header": { "action": "finish-task", "task_id": task_id, "streaming": "duplex" },
        "payload": { "input": {} },
    })
}

// ==================== 事件合并 ====================

#[derive(Debug, Clone, Default)]
struct Sentence {
    text: String,
    begin_ms: i64,
    end_ms: Option<i64>,
    done: bool,
}

#[derive(Default)]
struct TranscriptState {
    sentences: BTreeMap<i64, Sentence>,
    /// 下一句的预览（句号，文字）：只上字幕
    stash: Option<(i64, String)>,
    sent_samples: usize,
    started: bool,
    /// 已发出 `finish-task`
    finishing: bool,
    /// 收到 `task-finished`
    finished: bool,
    closed: bool,
    close_code: Option<u16>,
    error: Option<SttError>,
    audio_duration_ms: i64,
    /// 收到的服务端事件数（含心跳）
    events: u64,
    /// 最近一次收到对端任何消息（含 Pong）的墙上时刻
    last_inbound_at: Option<SystemTime>,
}

impl TranscriptState {
    fn apply(&mut self, event: &Value, api_key: &str) {
        self.events += 1;
        match event["header"]["event"].as_str().unwrap_or_default() {
            "task-started" => self.started = true,
            "result-generated" => self.apply_result(&event["payload"]),
            "task-finished" => {
                self.apply_usage(&event["payload"]);
                self.stash = None;
                self.finished = true;
            }
            "task-failed" => {
                let header = &event["header"];
                self.error = Some(classify_task_error(
                    header["error_code"].as_str().unwrap_or_default(),
                    header["error_message"].as_str().unwrap_or_default(),
                    api_key,
                ));
            }
            _ => {}
        }
    }

    fn apply_usage(&mut self, payload: &Value) {
        // 用量是整场累计值，取最新的，不能相加
        if let Some(seconds) = payload["usage"]["duration"].as_i64() {
            self.audio_duration_ms = self.audio_duration_ms.max(seconds * 1000);
        }
    }

    fn apply_result(&mut self, payload: &Value) {
        self.apply_usage(payload);
        let sentence = &payload["output"]["sentence"];
        if sentence["heartbeat"].as_bool() == Some(true) {
            return;
        }
        let Some(id) = sentence["sentence_id"].as_i64() else { return };
        let done = sentence["sentence_end"].as_bool() == Some(true);
        // 定稿之后迟到的中间稿不能把它改回去
        if done || !self.sentences.get(&id).is_some_and(|known| known.done) {
            self.sentences.insert(
                id,
                Sentence {
                    text: sentence["text"].as_str().unwrap_or_default().to_string(),
                    begin_ms: sentence["begin_time"].as_i64().unwrap_or_default(),
                    end_ms: sentence["end_time"].as_i64(),
                    done,
                },
            );
        }
        if let Some(stash) = sentence.get("stash").filter(|stash| stash.is_object()) {
            let text = stash["text"].as_str().unwrap_or_default();
            self.stash =
                stash["sentence_id"].as_i64().filter(|_| !text.trim().is_empty()).map(|id| (id, text.to_string()));
        }
        // 预览的那一句已经有了自己的结果
        self.stash = self.stash.take().filter(|(id, _)| !self.sentences.contains_key(id));
    }

    /// 整场当前文字（含预览），以及末尾还没定稿的字数。
    fn partial(&self) -> Partial {
        let preview = self.stash.iter().map(|(_, text)| (text.as_str(), false));
        let parts: Vec<(&str, bool)> =
            self.sentences.values().map(|sentence| (sentence.text.as_str(), sentence.done)).chain(preview).collect();
        let settled = parts.iter().take_while(|(_, done)| *done).count();
        let join = |parts: &[(&str, bool)]| {
            parts.iter().fold(String::new(), |text, (part, _)| super::join_text(&text, part)).trim().to_string()
        };
        let text = join(&parts);
        let pending_chars = text.chars().count().saturating_sub(join(&parts[..settled]).chars().count());
        Partial { text, pending_chars }
    }

    /// 从第一句起连续定稿、时间戳有效且没有越过已发音频的部分。
    fn confirmed_prefix(&self) -> Option<ConfirmedPrefix> {
        let (mut text, mut end, mut samples) = (String::new(), 0, 0);
        for (expected, (id, sentence)) in (1..).zip(&self.sentences) {
            let Some(end_ms) = sentence.end_ms.filter(|end_ms| {
                *id == expected && sentence.done && sentence.begin_ms >= end && *end_ms > sentence.begin_ms
            }) else {
                break;
            };
            let Some(position) =
                usize::try_from(end_ms).ok().map(|ms| ms * (SAMPLE_RATE / 1000)).filter(|n| *n <= self.sent_samples)
            else {
                break;
            };
            text = super::join_text(&text, &sentence.text);
            (end, samples) = (end_ms, position);
        }
        let text = text.trim().to_string();
        (!text.is_empty()).then_some(ConfirmedPrefix { text, samples })
    }

    /// 服务端按协议结束了任务，而我们还没说完。
    fn ended_by_server(&self) -> bool {
        self.error.is_none() && !self.finishing && (self.finished || (self.closed && self.close_code == Some(1000)))
    }

    fn interruption(&self) -> Option<SttError> {
        if let Some(error) = &self.error {
            return Some(error.clone());
        }
        if self.finished {
            return Some(SttError::new(ErrorKind::Network, "百炼提前结束了识别任务", "重新开始录音"));
        }
        self.closed.then(|| {
            let code = self.close_code.map(|code| format!("（关闭码 {code}）")).unwrap_or_default();
            SttError::new(ErrorKind::Network, format!("与百炼的连接中断{code}"), "检查网络后重试")
        })
    }
}

/// `task-failed` 的错误码 → 分类。错误文案来自上游，可能回显密钥，先脱敏。
fn classify_task_error(code: &str, message: &str, api_key: &str) -> SttError {
    let detail = crate::llm::errors::redact_secrets(
        &[code, message].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("："),
        &[api_key],
    );
    let lowered = format!("{code} {message}").to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lowered.contains(word));
    if has(&["apikey", "api key", "api-key", "accessdenied", "access denied", "unauthorized", "workspace"]) {
        return SttError::new(
            ErrorKind::Auth,
            format!("百炼鉴权失败（{detail}）"),
            "检查 API Key、业务空间 ID 与地域是否对应",
        );
    }
    if has(&["arrearage", "throttling", "quota", "rate limit", "ratelimit"]) {
        return SttError::new(
            ErrorKind::Quota,
            format!("百炼欠费或超出限额（{detail}）"),
            "到百炼控制台检查账户与限流",
        );
    }
    if has(&["timeout", "timed out"]) {
        return SttError::new(ErrorKind::Network, format!("百炼识别超时（{detail}）"), "重新开始录音");
    }
    if has(&["internal", "serviceunavailable", "service unavailable", "server_error"]) {
        return SttError::new(ErrorKind::Server, format!("百炼服务异常（{detail}）"), "稍后重试");
    }
    SttError::new(ErrorKind::Protocol, format!("百炼识别失败（{detail}）"), "")
}

fn classify_handshake(status: u16) -> SttError {
    match status {
        401 => SttError::new(
            ErrorKind::Auth,
            "百炼鉴权失败：API Key 无效（401）",
            "在设置中重新填写，并确认 Key 属于所选地域",
        ),
        403 => SttError::new(
            ErrorKind::Auth,
            "百炼鉴权失败：API Key 无权访问该业务空间（403）",
            "检查 API Key、业务空间 ID 与地域是否对应",
        ),
        404 => SttError::new(ErrorKind::Protocol, "百炼服务地址不存在（404）", "检查业务空间 ID 与地域"),
        429 => SttError::new(ErrorKind::Quota, "百炼请求过于频繁（429）", "稍后重试"),
        500..=599 => SttError::new(ErrorKind::Server, format!("百炼服务异常（{status}）"), "稍后重试"),
        _ => SttError::new(ErrorKind::Network, format!("连接百炼失败（{status}）"), "稍后重试"),
    }
}

// ==================== 会话 ====================

struct Shared {
    state: Mutex<TranscriptState>,
    notify: Notify,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, TranscriptState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// 等到条件成立；超时返回 `false`。
    async fn wait(&self, deadline: tokio::time::Instant, ready: impl Fn(&TranscriptState) -> bool) -> bool {
        loop {
            // 先登记通知再检查状态，避免事件恰好在两者之间到达
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if ready(&self.lock()) {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return false;
            }
        }
    }
}

/// 收尾会消耗会话，保留只读进度以便在收尾失败时取回最后一个断点。
pub struct SessionProgress(Arc<Shared>);

impl SessionProgress {
    pub fn confirmed_prefix(&self) -> Option<ConfirmedPrefix> {
        self.0.lock().confirmed_prefix()
    }
}

pub struct Qwen4Session {
    writer: SplitSink<WsStream, Message>,
    shared: Arc<Shared>,
    reader: tokio::task::JoinHandle<()>,
    buffer: Vec<i16>,
    task_id: String,
}

impl Qwen4Session {
    /// 握手、发 `run-task`，等到 `task-started` 才返回：此前推音频会被服务端拒绝。
    pub async fn connect(
        config: &Qwen4Config,
        language: &str,
        on_partial: Option<PartialCallback>,
    ) -> Result<Self, SttError> {
        config.ensure()?;
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        let timed_out = || SttError::new(ErrorKind::Network, "连接百炼超时（10 秒）", "检查网络后重试");
        let stream = match tokio::time::timeout_at(deadline, handshake(config)).await {
            Ok(result) => result?,
            Err(_) => return Err(timed_out()),
        };
        let (writer, read) = stream.split();
        let shared = Arc::new(Shared {
            state: Mutex::new(TranscriptState { last_inbound_at: Some(SystemTime::now()), ..Default::default() }),
            notify: Notify::new(),
        });
        let reader = tokio::spawn(read_events(read, shared.clone(), on_partial, config.api_key.trim().to_string()));
        let task_id = uuid::Uuid::new_v4().to_string();
        let mut session = Self { writer, shared, reader, buffer: Vec::new(), task_id };
        let request = run_task(&session.task_id, language).to_string();
        session.send(Message::text(request), "识别请求").await?;
        let shared = session.shared.clone();
        if !shared.wait(deadline, |state| state.started || state.interruption().is_some()).await {
            return Err(timed_out());
        }
        session.check_alive()?;
        tracing::info!(task_id = %session.task_id, region = %config.region, "百炼 Qwen 4 识别任务已启动");
        Ok(session)
    }

    /// 出错、断开或任务已结束时不能再推流。
    pub fn check_alive(&self) -> Result<(), SttError> {
        self.shared.lock().interruption().map_or(Ok(()), Err)
    }

    pub fn ended_by_server(&self) -> bool {
        self.shared.lock().ended_by_server()
    }

    pub fn current_text(&self) -> String {
        self.shared.lock().partial().text
    }

    pub fn progress(&self) -> SessionProgress {
        SessionProgress(self.shared.clone())
    }

    /// 距上次收到对端任何消息过了多久（墙上时钟，计入系统睡眠）。
    pub fn idle_for(&self) -> Duration {
        let last = self.shared.lock().last_inbound_at;
        last.and_then(|at| at.elapsed().ok()).unwrap_or_default()
    }

    pub async fn ping(&mut self) -> Result<(), SttError> {
        self.check_alive()?;
        self.send(Message::Ping(Vec::new().into()), "心跳").await
    }

    /// 追加 16k 单声道 PCM：满 100ms 发一帧，余下的留在缓冲里。
    pub async fn push(&mut self, pcm: &[i16]) -> Result<(), SttError> {
        self.check_alive()?;
        self.buffer.extend_from_slice(pcm);
        while self.buffer.len() >= CHUNK_SAMPLES {
            let chunk: Vec<i16> = self.buffer.drain(..CHUNK_SAMPLES).collect();
            self.send_audio(&chunk).await?;
        }
        Ok(())
    }

    async fn send_audio(&mut self, pcm: &[i16]) -> Result<(), SttError> {
        // 读任务可能在 send 返回前就拿到结果，先登记本帧允许确认的上界
        self.shared.lock().sent_samples += pcm.len();
        let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        self.send(Message::binary(bytes), "音频").await
    }

    async fn send(&mut self, message: Message, name: &str) -> Result<(), SttError> {
        let reason = match tokio::time::timeout(WRITE_TIMEOUT, self.writer.send(message)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => {
                // 服务端先发结果或失败原因再断开时，写失败可能抢在读任务之前：等它把剩下的事件收完
                let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;
                self.shared.wait(deadline, |state| state.closed || state.error.is_some()).await;
                format!("向百炼发送{name}失败（{error}）")
            }
            Err(_) => format!("向百炼发送{name}超时"),
        };
        self.check_alive()?;
        Err(SttError::new(ErrorKind::Network, reason, "重新开始录音"))
    }

    /// 发完尾音频和 `finish-task`，等 `task-finished`。只有它能确认末句已经返回。
    pub async fn finish(mut self, timeout: Duration) -> Result<FinishOutcome, SttError> {
        self.check_alive()?;
        let tail = std::mem::take(&mut self.buffer);
        if !tail.is_empty() {
            self.send_audio(&tail).await?;
        }
        let baseline = {
            let mut state = self.shared.lock();
            state.finishing = true;
            state.events
        };
        let request = finish_task(&self.task_id).to_string();
        self.send(Message::text(request), "结束请求").await?;
        let deadline = tokio::time::Instant::now() + timeout;
        if !self.shared.wait(deadline, |state| state.finished || state.interruption().is_some()).await {
            tracing::warn!(task_id = %self.task_id, "百炼收尾超时，按已收结果返回");
        }
        let outcome = {
            let state = self.shared.lock();
            if let Some(error) = &state.error {
                return Err(error.clone());
            }
            FinishOutcome {
                text: state.partial().text,
                audio_duration_ms: state.audio_duration_ms,
                complete: state.finished,
                tail_lost: !state.finished && (state.closed || state.events == baseline),
                warning: (!state.finished).then(|| INCOMPLETE_WARNING.to_string()),
            }
        };
        self.close().await;
        Ok(outcome)
    }

    /// 用户主动取消：不算失败。
    pub async fn cancel(mut self) {
        self.close().await;
    }

    async fn close(&mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(2), self.writer.send(Message::Close(None))).await;
        self.reader.abort();
    }
}

/// 会话被中途丢弃时停掉读任务，旧连接迟到的结果不会再更新字幕。
impl Drop for Qwen4Session {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

async fn handshake(config: &Qwen4Config) -> Result<WsStream, SttError> {
    let mut request = config.endpoint()?.into_client_request().map_err(|error| {
        SttError::new(ErrorKind::Protocol, format!("百炼服务地址无效（{error}）"), "检查业务空间 ID 与地域")
    })?;
    let mut authorization = HeaderValue::from_str(&format!("Bearer {}", config.api_key.trim()))
        .map_err(|_| SttError::new(ErrorKind::Auth, "百炼 API Key 含非法字符", "在设置中重新填写"))?;
    authorization.set_sensitive(true);
    request.headers_mut().insert("Authorization", authorization);
    // 关掉 Nagle：音频是 100ms 一个的小包，攒包只会让它晚到
    match tokio_tungstenite::connect_async_with_config(request, None, true).await {
        Ok((stream, _)) => Ok(stream),
        Err(WsError::Http(response)) => {
            let status = response.status().as_u16();
            tracing::error!(status, "百炼握手失败");
            Err(classify_handshake(status))
        }
        Err(error) => Err(SttError::new(ErrorKind::Network, format!("无法连接百炼（{error}）"), "检查网络后重试")),
    }
}

async fn read_events(
    mut read: futures_util::stream::SplitStream<WsStream>,
    shared: Arc<Shared>,
    on_partial: Option<PartialCallback>,
    api_key: String,
) {
    while let Some(message) = read.next().await {
        let partial = {
            let mut state = shared.lock();
            if message.is_ok() {
                state.last_inbound_at = Some(SystemTime::now());
            }
            match message {
                Ok(Message::Text(text)) => match serde_json::from_str::<Value>(&text) {
                    Ok(event) => {
                        let before = state.partial();
                        state.apply(&event, &api_key);
                        let after = state.partial();
                        (after != before).then_some(after)
                    }
                    Err(error) => {
                        state.error = Some(SttError::new(
                            ErrorKind::Protocol,
                            format!("百炼返回了无法解析的事件（{error}）"),
                            "",
                        ));
                        None
                    }
                },
                Ok(Message::Close(frame)) => {
                    state.close_code = frame.map(|frame| u16::from(frame.code));
                    break;
                }
                Ok(_) => None,
                Err(error) => {
                    tracing::debug!("百炼连接读取结束: {error}");
                    break;
                }
            }
        };
        shared.notify.notify_waiters();
        if let (Some(partial), Some(callback)) = (partial, &on_partial) {
            callback(partial);
        }
    }
    shared.lock().closed = true;
    shared.notify.notify_waiters();
}

/// 整段识别（单段、多段录音与重新识别共用）。中途断线时，已经识别出的文字连同原因一起返回。
pub async fn transcribe_pcm(
    config: &Qwen4Config,
    language: &str,
    samples: &[i16],
) -> Result<super::BatchTranscript, SttError> {
    if samples.is_empty() {
        return Err(SttError::new(ErrorKind::Input, "音频为空，无法转写", ""));
    }
    let mut session = Qwen4Session::connect(config, language, None).await?;
    let shared = session.shared.clone();
    // 批量推流比实时快得多，服务端需要更长时间吐完结果
    let timeout = FINISH_TIMEOUT + Duration::from_secs((samples.len() / SAMPLE_RATE / 2) as u64);
    let result = match session.push(samples).await {
        Ok(()) => session.finish(timeout).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(outcome) => Ok(super::BatchTranscript { text: outcome.text, warning: outcome.warning }),
        Err(error) => {
            let text = shared.lock().partial().text;
            if text.is_empty() {
                return Err(error);
            }
            Ok(super::BatchTranscript { text, warning: Some(error.to_string()) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(endpoint: Option<String>) -> Qwen4Config {
        Qwen4Config {
            api_key: "sk-test-key-123456".into(),
            workspace_id: "ws-abc123".into(),
            region: DEFAULT_REGION.into(),
            endpoint_override: endpoint,
        }
    }

    fn result(id: i64, text: &str, span: (i64, Option<i64>), done: bool) -> Value {
        json!({
            "header": { "event": "result-generated" },
            "payload": { "output": { "sentence": {
                "sentence_id": id, "text": text, "begin_time": span.0, "end_time": span.1, "sentence_end": done,
            } } },
        })
    }

    fn event(name: &str) -> Value {
        json!({ "header": { "event": name }, "payload": {} })
    }

    fn state(events: &[Value]) -> TranscriptState {
        let mut state = TranscriptState { sent_samples: SAMPLE_RATE * 60, ..Default::default() };
        for event in events {
            state.apply(event, "sk-test-key-123456");
        }
        state
    }

    #[test]
    fn 服务地址按地域和业务空间拼出_非法空间不放行() {
        assert_eq!(
            config(None).endpoint().unwrap(),
            "wss://ws-abc123.cn-beijing.maas.aliyuncs.com/api-ws/v1/inference"
        );
        let singapore = Qwen4Config { region: "ap-southeast-1".into(), ..config(None) };
        assert!(singapore.endpoint().unwrap().contains(".ap-southeast-1.maas.aliyuncs.com/"));
        for bad in ["", "evil.com/", "a.b", "a@b", "-a", "空间"] {
            assert!(Qwen4Config { workspace_id: bad.into(), ..config(None) }.ensure().is_err(), "{bad}");
        }
        assert!(Qwen4Config { region: "us-east-1".into(), ..config(None) }.ensure().is_err());
        let error = Qwen4Config { api_key: " ".into(), ..config(None) }.ensure().unwrap_err();
        assert!(error.to_string().contains("API Key"));
        assert!(!format!("{:?}", config(None)).contains("sk-test"));
    }

    #[test]
    fn 识别请求带目标模型_中间结果和语种提示() {
        let request = run_task("t1", "zh-CN");
        assert_eq!(request["payload"]["model"], "qwen-audio-4-asr-streaming");
        let parameters = &request["payload"]["parameters"];
        assert_eq!(parameters["intermediate_result_enabled"], true);
        assert_eq!(parameters["heartbeat"], true);
        assert_eq!(parameters["format"], "pcm");
        assert_eq!(parameters["language_hints"], json!(["zh"]));
        for auto in ["auto", "", "yue"] {
            assert!(run_task("t1", auto)["payload"]["parameters"].get("language_hints").is_none(), "{auto}");
        }
        assert_eq!(language_hint("fil").as_deref(), Some("tl"));
    }

    #[test]
    fn 两句话_中间稿覆盖_定稿按句号合并且不重复() {
        let mut state = state(&[result(1, "今天", (100, None), false), result(1, "今天开会", (100, None), false)]);
        assert_eq!(state.partial(), Partial { text: "今天开会".into(), pending_chars: 4 });
        state.apply(&result(1, "今天开会。", (100, Some(1500)), true), "");
        assert_eq!(state.partial(), Partial { text: "今天开会。".into(), pending_chars: 0 });
        state.apply(&result(2, "改到", (2000, None), false), "");
        assert_eq!(state.partial(), Partial { text: "今天开会。改到".into(), pending_chars: 2 });
        // 重复的定稿与迟到的中间稿都不改变结果
        state.apply(&result(1, "今天开会。", (100, Some(1500)), true), "");
        state.apply(&result(1, "今天", (100, None), false), "");
        state.apply(&result(2, "改到三点。", (2000, Some(3000)), true), "");
        state.apply(&event("task-finished"), "");
        assert_eq!(state.partial(), Partial { text: "今天开会。改到三点。".into(), pending_chars: 0 });
    }

    #[test]
    fn 下一句预览只上字幕_不进最终文本() {
        let mut first = result(1, "第一句。", (0, Some(900)), true);
        first["payload"]["output"]["sentence"]["stash"] = json!({ "sentence_id": 2, "text": "第二" });
        let mut state = state(&[first.clone()]);
        assert_eq!(state.partial(), Partial { text: "第一句。第二".into(), pending_chars: 2 });
        state.apply(&result(2, "第二句", (1000, None), false), "");
        assert_eq!(state.partial().text, "第一句。第二句");

        let finished = self::state(&[first, event("task-finished")]);
        assert_eq!(finished.partial().text, "第一句。");
    }

    #[test]
    fn 心跳不影响文字_英文句间补空格_用量取累计值() {
        let mut heartbeat = result(0, "噪声", (0, None), false);
        heartbeat["payload"]["output"]["sentence"]["heartbeat"] = json!(true);
        let mut second = result(2, "Then ship.", (1000, Some(2000)), true);
        second["payload"]["usage"] = json!({ "duration": 2 });
        let state = state(&[result(1, "Use Rust.", (0, Some(900)), true), heartbeat, second]);
        assert_eq!(state.partial().text, "Use Rust. Then ship.");
        assert_eq!(state.audio_duration_ms, 2000);
    }

    #[test]
    fn 断点只认从头连续的定稿_且不越过已发音频() {
        let first = result(1, "一。", (0, Some(1000)), true);
        let prefix = |events: &[Value]| state(events).confirmed_prefix();
        let only_first = Some(ConfirmedPrefix { text: "一。".into(), samples: 16_000 });
        assert_eq!(prefix(&[first.clone(), result(2, "二", (1200, None), false)]), only_first);
        assert_eq!(prefix(&[first.clone(), result(3, "三。", (1200, Some(2000)), true)]), only_first, "缺第 2 句");
        assert_eq!(prefix(&[first.clone(), result(2, "二。", (1200, Some(61_000)), true)]), only_first);
        assert_eq!(
            prefix(&[first, result(2, "二。", (1200, Some(2000)), true)]),
            Some(ConfirmedPrefix { text: "一。二。".into(), samples: 32_000 })
        );
        assert_eq!(prefix(&[result(1, "一", (0, None), false)]), None);
    }

    #[test]
    fn 上游错误分类_不泄露密钥() {
        let kind = |code: &str, message: &str| classify_task_error(code, message, "sk-test-key-123456").info.kind;
        assert_eq!(kind("InvalidApiKey", "Invalid API-key provided."), ErrorKind::Auth);
        assert_eq!(kind("Model.AccessDenied", ""), ErrorKind::Auth);
        assert_eq!(kind("Throttling.RateQuota", ""), ErrorKind::Quota);
        assert_eq!(kind("InternalError", ""), ErrorKind::Server);
        assert_eq!(kind("CLIENT_ERROR", "request timeout after 23 seconds"), ErrorKind::Network);
        assert_eq!(kind("UNSUPPORTED_FORMAT", "UNSUPPORTED_FORMAT"), ErrorKind::Protocol);
        let error = classify_task_error("InvalidApiKey", "bad key sk-test-key-123456", "sk-test-key-123456");
        assert!(!error.to_string().contains("sk-test-key"), "{error}");
        assert_eq!(classify_handshake(401).info.kind, ErrorKind::Auth);
        assert!(classify_handshake(503).info.kind.is_transient());
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Stub {
        /// 正常：推流时出中间稿，`finish-task` 之后才给末句定稿
        Alive,
        /// 收到结束请求后断开
        DropOnFinish,
        /// 出过一句之后断开
        DropMidway,
        Reject,
        Unauthorized,
    }

    /// 百炼桩：返回接入点与收到的（文本事件，PCM 字节数）。
    async fn stub(mode: Stub) -> (String, Arc<Mutex<(Vec<Value>, usize)>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new((Vec::new(), 0)));
        let log = received.clone();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            if mode == Stub::Unauthorized {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let _ = stream.read(&mut [0u8; 4096]).await;
                let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n").await;
                return;
            }
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(message)) = ws.next().await {
                let replies = match message {
                    Message::Text(text) => {
                        let request: Value = serde_json::from_str(&text).unwrap();
                        let action = request["header"]["action"].as_str().unwrap().to_string();
                        log.lock().unwrap().0.push(request);
                        match (action.as_str(), mode) {
                            ("run-task", Stub::Reject) => vec![json!({ "header": {
                                "event": "task-failed", "error_code": "InvalidApiKey",
                                "error_message": "key sk-test-key-123456 is invalid",
                            } })],
                            ("run-task", _) => vec![event("task-started")],
                            ("finish-task", Stub::DropOnFinish) => return,
                            _ => vec![result(2, "末句。", (1200, Some(1900)), true), event("task-finished")],
                        }
                    }
                    Message::Binary(data) => {
                        let first = {
                            let mut log = log.lock().unwrap();
                            log.1 += data.len();
                            log.1 == data.len()
                        };
                        if first {
                            vec![result(1, "首句", (0, None), false), result(1, "首句。", (0, Some(100)), true)]
                        } else if mode == Stub::DropMidway {
                            // 关闭后把对方还在发的读完，避免 RST 冲掉已发出的结果
                            let _ = ws.close(None).await;
                            while let Some(Ok(_)) = ws.next().await {}
                            return;
                        } else {
                            vec![result(2, "末", (1200, None), false)]
                        }
                    }
                    _ => continue,
                };
                for reply in replies {
                    ws.send(Message::text(reply.to_string())).await.unwrap();
                }
            }
        });
        (format!("ws://{address}"), received)
    }

    #[tokio::test]
    async fn 停录收尾_等到任务结束才返回_末句不丢() {
        let (endpoint, received) = stub(Stub::Alive).await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let callback: PartialCallback = Arc::new(move |partial: Partial| sink.lock().unwrap().push(partial.text));
        let mut session = Qwen4Session::connect(&config(Some(endpoint)), "zh", Some(callback)).await.unwrap();
        // 不足一帧的尾巴也要在收尾时发出去
        session.push(&[1i16; CHUNK_SAMPLES * 2 + 7]).await.unwrap();
        let outcome = session.finish(Duration::from_secs(2)).await.unwrap();
        assert_eq!(outcome.text, "首句。末句。");
        assert!(outcome.complete && !outcome.tail_lost && outcome.warning.is_none());
        assert_eq!(seen.lock().unwrap()[0], "首句", "边说边出字");
        let received = received.lock().unwrap();
        assert_eq!(received.1, (CHUNK_SAMPLES * 2 + 7) * 2);
        assert_eq!(received.0[0]["header"]["task_id"], received.0[1]["header"]["task_id"]);
        assert_eq!(received.0[1]["header"]["action"], "finish-task");
    }

    #[tokio::test]
    async fn 收尾时断线_保留已有文字并标记不完整() {
        let (endpoint, _) = stub(Stub::DropOnFinish).await;
        let mut session = Qwen4Session::connect(&config(Some(endpoint)), "zh", None).await.unwrap();
        session.push(&[1i16; CHUNK_SAMPLES]).await.unwrap();
        let outcome = session.finish(Duration::from_secs(2)).await.unwrap();
        assert_eq!(outcome.text, "首句。");
        assert!(!outcome.complete && outcome.tail_lost);
        assert_eq!(outcome.warning.as_deref(), Some(INCOMPLETE_WARNING));
    }

    #[tokio::test]
    async fn 整段识别中途断线_带回已识别文字和原因() {
        let (endpoint, _) = stub(Stub::DropMidway).await;
        let transcript = transcribe_pcm(&config(Some(endpoint)), "zh", &vec![1i16; SAMPLE_RATE * 20]).await.unwrap();
        assert_eq!(transcript.text, "首句。");
        assert!(transcript.warning.is_some());
    }

    #[tokio::test]
    async fn 鉴权失败_握手与任务两处都给明确错误_不含密钥() {
        for mode in [Stub::Unauthorized, Stub::Reject] {
            let (endpoint, _) = stub(mode).await;
            let error = Qwen4Session::connect(&config(Some(endpoint)), "zh", None).await.err().unwrap();
            assert_eq!(error.info.kind, ErrorKind::Auth);
            assert!(error.to_string().contains("百炼鉴权失败"), "{error}");
            assert!(!error.to_string().contains("sk-test-key"), "{error}");
        }
    }
}

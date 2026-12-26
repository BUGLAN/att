//! 本地文件转写（移植自 Python `app/services/file_transcription_service.py`）。
//!
//! - POST /api/transcribe：缓存命中秒回；短请求等待后台任务完成并返回 200，长文件、开启 LLM 校对或请求 `async_job` → 202 任务号；
//! - 后台任务可取消（`cancel_job`）：解码、分块识别、校对窗口之间检查取消令牌，取消后状态为 `cancelled`、
//!   不再写缓存并释放单并发闸门；识别阶段的 `progress` 为 `{stage: "asr", done_seconds, total_seconds}`，
//!   校对阶段为 `{window_done, window_total}`；
//! - 错误码契约：404 文件不存在 / 415 无法解码 / 413 超时长上限 / 409 引擎或校对不可用 /
//!   503 引擎忙（Retry-After）/ 500 其他；
//! - 转写完成存进记录集：无音频的文本记录，`source_file` 是原文件名；记录 id 记在缓存引擎桶的 `record_id`，
//!   同一文件同一引擎只建一条（记录还在就只更新校对稿，被删了才重建），响应里带 `record_id`；
//! - 缓存 `data/transcribe_file_cache.json`（与 Python 同格式：sha256 → engines → 引擎桶 → 校对变体）；
//!   识别不完整的结果带 `warnings`，随响应和记录（`asr_warnings`）保留，但再次转写不命中它；
//! - 引擎：豆包（官方流式、网页匿名、输入法虚拟设备）、DeepSeek、微信输入法；本地 Whisper、
//!   Qwen3-ASR、SenseVoice（sherpa-onnx ONNX）走 [`crate::stt::transcribe_local`]，分段时间戳原样返回。

pub mod media;
pub mod proofread;

use crate::state::CoreState;
use crate::storage::json_store;
use futures_util::FutureExt;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::OwnedMutexGuard;

const ASYNC_THRESHOLD_SECONDS: f64 = 1800.0;
const BUSY_RETRY_AFTER_SECONDS: u64 = 30;
const CACHE_SIZE: usize = 200;
/// 豆包单会话时长上限（超长分段，保守 30 分钟，与 Python 默认一致）
const DOUBAO_SESSION_SECONDS: usize = 1800;
/// 任务结束（完成 / 失败 / 取消）后结果保留多久，从进入终态时起算
const JOB_KEEP_SECONDS: f64 = 30.0 * 60.0;
const JOB_MAX_ENTRIES: usize = 100;
const PROOFREAD_VARIANTS_PER_ENGINE: usize = 8;
const SAMPLE_RATE: usize = 16_000;

#[derive(Debug, Clone)]
pub struct TranscribeError {
    pub status: u16,
    pub message: String,
    pub retry_after: Option<u64>,
}

impl TranscribeError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), retry_after: None }
    }

    fn busy(message: &str) -> Self {
        Self { status: 503, message: message.into(), retry_after: Some(BUSY_RETRY_AFTER_SECONDS) }
    }

    /// 任务被用户取消（只出现在后台任务内部，不作为 HTTP 响应返回）。
    fn cancelled() -> Self {
        Self::new(499, crate::stt::TRANSCRIBE_CANCELLED)
    }
}

/// 后台转写任务的取消令牌：取消接口置位；引擎在分块之间查 [`Self::is_cancelled`]，
/// 解码、在线识别、校对这些异步等待处用 [`Self::cancelled`] 直接打断。
#[derive(Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl CancelToken {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// 等到被取消为止（已取消时立即返回）。
    pub async fn cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        // 先登记等待再查标志：避免查完标志、登记之前恰好发生的取消被漏掉
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }

    /// 跑一个异步步骤，取消时立即放弃它（drop 掉 future：ffmpeg 子进程随之结束、在线连接随之关闭）。
    async fn run<T>(
        &self,
        work: impl std::future::Future<Output = Result<T, TranscribeError>>,
    ) -> Result<T, TranscribeError> {
        tokio::select! {
            // 先看取消：已取消时不再让工作跑一步
            biased;
            _ = self.cancelled() => Err(TranscribeError::cancelled()),
            outcome = work => outcome,
        }
    }
}

type ProgressReporter = Arc<dyn Fn(f64) + Send + Sync>;
type SharedTotalSeconds = Arc<Mutex<f64>>;
type AsrProgressReporter = (ProgressReporter, SharedTotalSeconds);

/// 识别阶段的钩子：取消令牌 + 进度上报（已识别到的音频秒数）。同步请求用 [`AsrHook::none`]。
#[derive(Clone)]
struct AsrHook {
    token: CancelToken,
    report: ProgressReporter,
    total_seconds: SharedTotalSeconds,
}

impl AsrHook {
    #[cfg(test)]
    fn none() -> Self {
        Self { token: CancelToken::default(), report: Arc::new(|_| {}), total_seconds: Arc::new(Mutex::new(0.0)) }
    }

    fn set_total_seconds(&self, duration: f64) {
        *self.total_seconds.lock().unwrap_or_else(|error| error.into_inner()) = duration.max(0.0);
    }

    /// 上报进度并返回是否继续（分块回调用）。
    fn tick(&self, done_seconds: f64) -> bool {
        (self.report)(done_seconds);
        !self.token.is_cancelled()
    }
}

impl From<media::MediaError> for TranscribeError {
    fn from(error: media::MediaError) -> Self {
        match error {
            media::MediaError::ToolMissing(_) => Self::new(500, error.to_string()),
            media::MediaError::Undecodable(message) => Self::new(415, message),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TranscribeRequest {
    pub path: String,
    pub language: String,
    pub want_segments: bool,
    pub engine: String,
    pub proofread: bool,
    pub proofread_model_id: Option<String>,
    pub proofread_options: Option<Value>,
    /// 要求一律走后台任务（缓存命中仍秒回）：前端需要进度与取消时打开
    pub async_job: bool,
}

fn requires_async_job(request: &TranscribeRequest, duration: Option<f64>) -> bool {
    request.async_job
        || request.proofread
        || duration.is_none()
        || duration.is_some_and(|duration| duration > ASYNC_THRESHOLD_SECONDS)
}

fn decoded_duration_seconds(samples: usize) -> f64 {
    samples as f64 / SAMPLE_RATE as f64
}

pub enum Outcome {
    /// 同步结果（含缓存命中）
    Result(Value),
    /// 已受理的异步任务号（202）
    Job(String),
}

struct Job {
    status: &'static str,
    stage: &'static str,
    progress: Option<Value>,
    result: Option<Value>,
    error: String,
    error_status: u16,
    /// 进入终态（done / failed / cancelled）的时间；运行中为 None。结果保留期从这里起算
    finished_at: Option<f64>,
    heartbeat_at: f64,
    cancel: CancelToken,
    completion: Arc<tokio::sync::Notify>,
}

impl Job {
    fn snapshot(&self) -> Value {
        json!({
            "status": self.status,
            "stage": self.stage,
            "progress": self.progress,
            "result": self.result,
            "error": self.error,
            "heartbeat_at": self.heartbeat_at,
            "cancel_requested": self.status == "running" && self.cancel.is_cancelled(),
        })
    }
}

/// 任务表的时钟（Unix 秒）：默认是系统时间，测试换成可拨动的时间来验证保留期。
struct JobClock(Box<dyn Fn() -> f64 + Send + Sync>);

impl Default for JobClock {
    fn default() -> Self {
        Self(Box::new(now_secs))
    }
}

#[derive(Default)]
pub struct FileTranscriber {
    jobs: Mutex<HashMap<String, Job>>,
    clock: JobClock,
    /// 单并发闸门（引擎/上游配额有限；忙碌时 503）。
    ///
    /// 受理异步任务时必须把 guard 交给后台任务持有，不能在 `start_job` 返回时释放；
    /// 否则并发请求会重复通过受理，随后真正执行时才以「引擎忙」失败。
    busy: Arc<tokio::sync::Mutex<()>>,
    /// 缓存（懒加载）；None = 尚未读盘
    cache: Mutex<Option<Map<String, Value>>>,
}

fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn variant_key(model_id: Option<&str>) -> String {
    format!("{}@{}", model_id.unwrap_or("default"), proofread::PROMPT_VERSION)
}

/// 缓存引擎桶的键：`引擎|模型|实际识别语言`。
///
/// 同一文件换识别语言或换本地模型再转，必须重新识别，不能命中旧桶。模型取设置里所选的本地模型
/// （在线引擎为空）；语言按引擎实际生效的值（忽略语言参数的引擎恒为 `auto`）。
/// 旧版只按引擎名分桶，那些键不会再被查到，视为未命中重新识别（缓存文件格式不变）。
fn cache_bucket(core: &CoreState, engine: &str, language: &str) -> String {
    use crate::stt::local::LocalKind;

    let settings = core.settings();
    let model = match crate::stt::local_kind(engine) {
        Some(LocalKind::Whisper) => settings.whisper_model,
        Some(LocalKind::Qwen) => settings.qwen_asr_model,
        Some(LocalKind::SenseVoice) => settings.sense_voice_model,
        None => String::new(),
    };
    let language = crate::stt::effective_language(engine, language);
    format!("{engine}|{}|{}", model.trim(), language.trim())
}

/// 识别结果是否完整：带 `warnings`（缺段、没收到末包）的不算，相同文件再转要重新识别。
fn bucket_is_complete(bucket: &Value) -> bool {
    bucket.get("warnings").and_then(Value::as_array).is_none_or(|warnings| warnings.is_empty())
}

/// 校对变体是否完整：有窗口保留了原文（`fallback_batches` 非空）的不算，命中时要重新校对。
fn variant_is_complete(variant: &Value) -> bool {
    variant.get("fallback_batches").and_then(Value::as_array).is_none_or(|batches| batches.is_empty())
}

/// 引擎解析：显式 > auto（本地优先，其次豆包、DeepSeek、豆包网页）；本地模型/推理库缺失、在线凭据缺失 → 409。
///
/// 本地引擎只做**文件是否就位**的探测，不触发模型加载（加载发生在真正转写时）。
fn resolve_engine(core: &CoreState, requested: &str) -> Result<&'static str, TranscribeError> {
    use crate::stt::local::LocalKind;

    let whisper = core.local_models.status(core, LocalKind::Whisper);
    let qwen = core.local_models.status(core, LocalKind::Qwen);
    let sense_voice = core.local_models.status(core, LocalKind::SenseVoice);
    let doubao_ready = crate::stt::doubao_config(core).ensure().is_ok();
    let doubao_web_ready = crate::stt::doubao_web_config(core).ensure().is_ok();
    let doubao_ime_ready = crate::stt::doubao_ime_config(core).ensure().is_ok();
    let deepseek_ready = crate::stt::deepseek_config(core).ensure().is_ok();
    let wetype_ready = crate::stt::Engine::online_for_provider(core, "wetype_asr").is_ok();
    // 只给一句结论 + 去哪下载：完整目录与文件要求仍放在设置页折叠详情里
    let unavailable = |kind: LocalKind, status: &crate::stt::local::LocalStatus| {
        let summary = status.error.clone().unwrap_or_else(|| format!("{}不可用", kind.label()));
        TranscribeError::new(409, format!("{summary}，可在「设置 → 识别引擎」下载模型"))
    };

    match requested.trim().to_lowercase().as_str() {
        // auto = 本地优先（配置指向本地引擎就用它，否则回落本地 Whisper / Qwen / SenseVoice），
        // 最后才用在线引擎：豆包 → DeepSeek → 豆包网页（后者无需凭据）
        "auto" | "" => {
            if let Some(kind) = crate::stt::local_kind(&core.settings().asr_provider) {
                let ready = match kind {
                    LocalKind::Whisper => whisper.available,
                    LocalKind::Qwen => qwen.available,
                    LocalKind::SenseVoice => sense_voice.available,
                };
                if ready {
                    return Ok(kind.provider());
                }
            }
            if whisper.available {
                Ok("whisper")
            } else if qwen.available {
                Ok("qwen_asr")
            } else if sense_voice.available {
                Ok("sense_voice")
            } else if doubao_ready {
                Ok("doubao_asr")
            } else if deepseek_ready {
                Ok("deepseek_asr")
            } else if doubao_web_ready {
                Ok("doubao_web_asr")
            } else if doubao_ime_ready {
                Ok("doubao_ime_asr")
            } else if wetype_ready {
                Ok("wetype_asr")
            } else {
                Err(TranscribeError::new(
                    409,
                    "当前没有可用的转写引擎：本地模型未就位，豆包、DeepSeek 凭据未配置，豆包网页不可用，也未检测到微信输入法",
                ))
            }
        }
        "whisper" if whisper.available => Ok("whisper"),
        "whisper" => Err(unavailable(LocalKind::Whisper, &whisper)),
        "qwen_asr" if qwen.available => Ok("qwen_asr"),
        "qwen_asr" => Err(unavailable(LocalKind::Qwen, &qwen)),
        "sense_voice" if sense_voice.available => Ok("sense_voice"),
        "sense_voice" => Err(unavailable(LocalKind::SenseVoice, &sense_voice)),
        "doubao_asr" if doubao_ready => Ok("doubao_asr"),
        "doubao_asr" => Err(TranscribeError::new(409, "豆包语音未配置 Access Token，请在「设置 → 识别引擎」中填写")),
        "doubao_web_asr" if doubao_web_ready => Ok("doubao_web_asr"),
        "doubao_web_asr" => Err(TranscribeError::new(409, "豆包网页语音当前不可用，请稍后重试")),
        "doubao_ime_asr" if doubao_ime_ready => Ok("doubao_ime_asr"),
        "doubao_ime_asr" => Err(TranscribeError::new(409, "豆包输入法语音当前不可用，请稍后重试")),
        "deepseek_asr" if deepseek_ready => Ok("deepseek_asr"),
        "deepseek_asr" => {
            Err(TranscribeError::new(409, "DeepSeek 语音识别未配置 API Key，请在「设置 → 识别引擎」中填写"))
        }
        "wetype_asr" => {
            #[cfg(windows)]
            {
                if wetype_ready {
                    Ok("wetype_asr")
                } else {
                    Err(TranscribeError::new(
                        409,
                        crate::stt::wetype_config(core).ensure().err().unwrap_or_else(|| "请先启动微信输入法".into()),
                    ))
                }
            }
            #[cfg(not(windows))]
            {
                Err(TranscribeError::new(409, "微信输入法语音仅支持 Windows"))
            }
        }
        other => Err(TranscribeError::new(
            422,
            format!(
                "不支持的 engine：{other}（可选 auto/whisper/qwen_asr/sense_voice/doubao_asr/doubao_web_asr/doubao_ime_asr/deepseek_asr/wetype_asr）"
            ),
        )),
    }
}

/// 路径校验：绝对路径 → canonicalize → 文件存在 → 扩展名可识别。
///
/// 数据面以 `X-ATT-Token` 作为唯一授权（路由层在进入这里之前已经校验）：令牌有效即可转写
/// 任意可读的本地音视频文件，不再要求文件在界面里登记过或位于配置的目录内。界面里的
/// 文件白名单只用于防误操作，不参与这里的判断。
fn validate_path(raw: &str) -> Result<PathBuf, TranscribeError> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() {
        return Err(TranscribeError::new(404, "缺少文件路径"));
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(TranscribeError::new(404, format!("必须是本地绝对路径：{raw}")));
    }
    // canonicalize 同时消掉 `..` 与符号链接；不存在 / 无权限都按「文件不存在」返回
    let path = std::fs::canonicalize(&path)
        .map(crate::state::tidy)
        .map_err(|_| TranscribeError::new(404, format!("文件不存在：{raw}")))?;
    if !path.is_file() {
        return Err(TranscribeError::new(404, format!("文件不存在：{raw}")));
    }
    if !media::is_supported_extension(&path) {
        let suffix =
            path.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}")).unwrap_or_else(|| "无后缀".into());
        return Err(TranscribeError::new(415, format!("无法解码：不支持的文件类型「{suffix}」")));
    }
    Ok(path)
}

async fn content_hash(path: &Path) -> Result<String, TranscribeError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        use std::io::Read;
        let mut file = std::fs::File::open(&path)?;
        let mut digest = Sha256::new();
        let mut buffer = vec![0u8; 1 << 20];
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            digest.update(&buffer[..n]);
        }
        Ok(crate::clipboard::hex(&digest.finalize()))
    })
    .await
    .map_err(|e| TranscribeError::new(500, e.to_string()))?
    .map_err(|e| TranscribeError::new(404, format!("读取文件失败：{e}")))
}

/// 按接口契约整形响应：text 恒返回，segments 仅在需要时返回；校对变体命中时换成校对版。
fn shape_payload(entry: &Value, want_segments: bool, cached: bool, variant: Option<&Value>) -> Value {
    let mut payload = json!({
        "text": entry.get("text").and_then(Value::as_str).unwrap_or(""),
        "duration_seconds": entry.get("duration_seconds").and_then(Value::as_f64).unwrap_or(0.0),
        "engine": entry.get("engine").and_then(Value::as_str).unwrap_or(""),
        "cached": cached,
    });
    if let Some(billing) = entry.get("billing").filter(|b| b.is_object()) {
        payload["billing"] = billing.clone();
    }
    for key in ["raw_text", "proofread", "warnings"] {
        if let Some(value) = entry.get(key) {
            payload[key] = value.clone();
        }
    }
    let mut segments = entry.get("segments").cloned().unwrap_or_else(|| json!([]));
    if let Some(variant) = variant {
        payload["raw_text"] = payload["text"].clone();
        if let Some(text) = variant.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            payload["text"] = json!(text);
        }
        if let Some(variant_segments) =
            variant.get("segments").filter(|s| s.as_array().map(|a| !a.is_empty()).unwrap_or(false))
        {
            segments = variant_segments.clone();
        }
        payload["proofread"] = json!({
            "applied": true,
            "llm_model": variant.get("model_label").and_then(Value::as_str).filter(|s| !s.is_empty())
                .or_else(|| variant.get("model_id").and_then(Value::as_str)).unwrap_or("default"),
            "windows": variant.get("windows").and_then(Value::as_i64).unwrap_or(0),
            "requests": variant.get("requests").and_then(Value::as_i64).unwrap_or(0),
            "total_tokens": variant.get("total_tokens").and_then(Value::as_u64).unwrap_or(0),
            "fallback_batches": variant.get("fallback_batches").cloned().unwrap_or_else(|| json!([])),
            "prompt_version": proofread::PROMPT_VERSION,
        });
    }
    if want_segments {
        payload["segments"] = segments;
    }
    payload
}

impl FileTranscriber {
    /// 是否有转写在跑（同步或异步任务持有并发闸门）：删除模型前据此拒绝。
    pub fn is_busy(&self) -> bool {
        self.busy.try_lock().is_err()
    }

    fn cache_path(core: &CoreState) -> PathBuf {
        core.data_dir.join("transcribe_file_cache.json")
    }

    fn with_cache<T>(&self, core: &CoreState, f: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let cache =
            guard.get_or_insert_with(|| match json_store::read_json_lenient::<Value>(&Self::cache_path(core)) {
                Value::Object(map) => map.into_iter().filter(|(_, v)| v.is_object()).collect(),
                _ => Map::new(),
            });
        f(cache)
    }

    fn save_cache(core: &CoreState, cache: &Map<String, Value>) {
        if let Err(error) = json_store::write_json_atomic(&Self::cache_path(core), cache) {
            tracing::warn!("转写缓存落盘失败: {error}");
        }
    }

    /// 按（内容哈希, 引擎桶键）查缓存；命中刷新最近使用时间，识别不完整的不算命中。桶键见 [`cache_bucket`]。
    fn cache_lookup(&self, core: &CoreState, hash: &str, bucket_key: &str) -> Option<Value> {
        self.with_cache(core, |cache| {
            let entry = cache.get_mut(hash)?.as_object_mut()?;
            let bucket = entry.get("engines")?.get(bucket_key).filter(|bucket| bucket_is_complete(bucket))?.clone();
            entry.insert("_last_used".into(), json!(now_secs()));
            Some(bucket)
        })
    }

    /// 写入引擎桶（覆盖旧结果，沿用它对应的记录 id）；按整文件条目做 LRU 淘汰（最近使用时间最旧的先淘汰）。
    fn cache_store(&self, core: &CoreState, hash: &str, bucket_key: &str, payload: &Value) {
        self.with_cache(core, |cache| {
            let entry = cache.entry(hash.to_string()).or_insert_with(|| json!({ "engines": {} }));
            if !entry.get("engines").map(Value::is_object).unwrap_or(false) {
                entry["engines"] = json!({});
            }
            let mut bucket = payload.clone();
            if let Some(object) = bucket.as_object_mut() {
                object.retain(|k, _| !k.starts_with('_'));
                object.insert("cached_at".into(), json!(now_secs()));
                if let Some(record_id) = entry["engines"][bucket_key].get("record_id").cloned() {
                    object.insert("record_id".into(), record_id);
                }
            }
            entry["engines"][bucket_key] = bucket;
            entry["_last_used"] = json!(now_secs());
            while cache.len() > CACHE_SIZE {
                let oldest =
                    cache.iter().min_by(|a, b| last_used(a.1).total_cmp(&last_used(b.1))).map(|(k, _)| k.clone());
                match oldest {
                    Some(key) => cache.remove(&key),
                    None => break,
                };
            }
            Self::save_cache(core, cache);
        });
    }

    /// 写入校对变体；每个引擎桶最多留 [`PROOFREAD_VARIANTS_PER_ENGINE`] 个，超出时淘汰写入最早的。
    fn store_proofread_variant(
        &self,
        core: &CoreState,
        hash: &str,
        bucket_key: &str,
        model_id: Option<&str>,
        result: &proofread::ProofreadResult,
    ) {
        self.with_cache(core, |cache| {
            let Some(bucket) =
                cache.get_mut(hash).and_then(|e| e.get_mut("engines")).and_then(|e| e.get_mut(bucket_key))
            else {
                return;
            };
            if !bucket.get("proofread").map(Value::is_object).unwrap_or(false) {
                bucket["proofread"] = json!({});
            }
            let variants = bucket["proofread"].as_object_mut().expect("刚确保为对象");
            let key = variant_key(model_id);
            variants.insert(
                key.clone(),
                json!({
                    "text": result.text,
                    "segments": result.segments,
                    "windows": result.windows,
                    "requests": result.requests,
                    "total_tokens": result.total_tokens,
                    "fallback_batches": result.fallback_batches,
                    "model_id": result.model_id,
                    "model_label": result.model_label,
                    "cached_at": now_secs(),
                }),
            );
            // Map 按键的字典序排列，不能取第一个键：按写入时间淘汰最旧的（旧数据没有 cached_at，最先淘汰），
            // 刚写入的这个不参与淘汰
            while variants.len() > PROOFREAD_VARIANTS_PER_ENGINE {
                let oldest = variants
                    .iter()
                    .filter(|(k, _)| **k != key)
                    .min_by(|a, b| cached_at(a.1).total_cmp(&cached_at(b.1)))
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(oldest) => variants.remove(&oldest),
                    None => break,
                };
            }
            Self::save_cache(core, cache);
        });
    }

    /// 缓存引擎桶里记着的记录 id（转写结果存进记录集时写入）。
    fn bucket_record_id(&self, core: &CoreState, hash: &str, bucket_key: &str) -> Option<String> {
        self.with_cache(core, |cache| {
            cache.get(hash)?.get("engines")?.get(bucket_key)?.get("record_id")?.as_str().map(str::to_string)
        })
    }

    fn set_bucket_record_id(&self, core: &CoreState, hash: &str, bucket_key: &str, record_id: &str) {
        self.with_cache(core, |cache| {
            let Some(bucket) =
                cache.get_mut(hash).and_then(|e| e.get_mut("engines")).and_then(|e| e.get_mut(bucket_key))
            else {
                return;
            };
            bucket["record_id"] = json!(record_id);
            Self::save_cache(core, cache);
        });
    }

    fn job_now(&self) -> f64 {
        (self.clock.0)()
    }

    pub fn get_job(&self, job_id: &str) -> Option<Value> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        prune(&mut jobs, self.job_now());
        jobs.get(job_id).map(Job::snapshot)
    }

    /// 取消后台任务：置位取消令牌并返回当前快照（`cancel_requested=true`）；任务在下一个检查点退出后
    /// 状态变为 `cancelled`、释放执行权。已结束的任务原样返回。不存在 → None。
    pub fn cancel_job(&self, job_id: &str) -> Option<Value> {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let job = jobs.get(job_id)?;
        if job.status == "running" && !job.cancel.is_cancelled() {
            tracing::info!("转写任务 {job_id} 收到取消请求（阶段 {}）", job.stage);
            job.cancel.cancel();
        }
        Some(job.snapshot())
    }

    fn update_job(&self, job_id: &str, f: impl FnOnce(&mut Job)) {
        if let Some(job) = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get_mut(job_id) {
            f(job);
        }
    }

    fn heartbeat_job(&self, job_id: &str) {
        let heartbeat_at = self.job_now();
        self.update_job(job_id, |job| {
            job.heartbeat_at = heartbeat_at;
            if let Some(progress) = job.progress.as_mut().and_then(Value::as_object_mut) {
                progress.insert("heartbeat_at".into(), json!(heartbeat_at));
            }
        });
    }

    fn set_job_progress(&self, job_id: &str, mut progress: Value) {
        let heartbeat_at = self.job_now();
        if let Some(object) = progress.as_object_mut() {
            object.insert("heartbeat_at".into(), json!(heartbeat_at));
        }
        self.update_job(job_id, |job| {
            job.heartbeat_at = heartbeat_at;
            job.progress = Some(progress);
        });
    }

    fn finish_job(&self, job_id: &str, f: impl FnOnce(&mut Job)) {
        let completion = {
            let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let Some(job) = jobs.get_mut(job_id) else { return };
            let finished_at = self.job_now();
            job.heartbeat_at = finished_at;
            job.finished_at = Some(finished_at);
            f(job);
            job.completion.clone()
        };
        completion.notify_waiters();
    }

    /// 取得本次执行权；返回的 owned guard 必须存活到引擎工作结束。
    fn try_acquire_busy(&self) -> Result<OwnedMutexGuard<()>, TranscribeError> {
        self.busy.clone().try_lock_owned().map_err(|_| TranscribeError::busy("转写引擎忙，请稍后重试"))
    }
}

/// 等待后台任务终态。调用方 future 被丢弃不会取消任务，执行许可仍由后台任务持有。
async fn wait_for_job(core: &Arc<CoreState>, job_id: &str) -> Result<Value, TranscribeError> {
    loop {
        let (status, result, error, error_status, completion) = {
            let mut jobs = core.transcriber.jobs.lock().unwrap_or_else(|e| e.into_inner());
            prune(&mut jobs, core.transcriber.job_now());
            let Some(job) = jobs.get(job_id) else {
                return Err(TranscribeError::new(404, "任务不存在或已过期"));
            };
            (job.status, job.result.clone(), job.error.clone(), job.error_status, job.completion.clone())
        };
        match status {
            "done" => return result.ok_or_else(|| TranscribeError::new(500, "转写任务完成但没有结果")),
            "failed" => return Err(TranscribeError::new(error_status, error)),
            "cancelled" => return Err(TranscribeError::cancelled()),
            _ => {}
        }
        let notified = completion.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        // `enable` 后再查一次，避免任务恰好在读取快照与登记等待之间结束。
        let finished = core
            .transcriber
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(job_id)
            .is_none_or(|job| matches!(job.status, "done" | "failed" | "cancelled"));
        if !finished {
            notified.await;
        }
    }
}

/// 校对变体的写入时间；旧数据没有该字段按 0 算（最先淘汰）。
fn cached_at(variant: &Value) -> f64 {
    variant.get("cached_at").and_then(Value::as_f64).unwrap_or(0.0)
}

fn last_used(entry: &Value) -> f64 {
    entry.get("_last_used").and_then(Value::as_f64).unwrap_or_else(|| {
        entry
            .get("engines")
            .and_then(Value::as_object)
            .map(|engines| {
                engines.values().filter_map(|b| b.get("cached_at").and_then(Value::as_f64)).fold(0.0, f64::max)
            })
            .unwrap_or(0.0)
    })
}

/// 清掉结束满 [`JOB_KEEP_SECONDS`] 的任务。运行中的任务不论跑了多久都保留。
fn prune(jobs: &mut HashMap<String, Job>, now: f64) {
    jobs.retain(|_, job| job.finished_at.is_none_or(|finished_at| now - finished_at < JOB_KEEP_SECONDS));
}

/// 处理一次 POST /api/transcribe。
pub async fn handle(core: Arc<CoreState>, request: TranscribeRequest) -> Result<Outcome, TranscribeError> {
    let engine = resolve_engine(&core, &request.engine)?;
    if request.proofread {
        if let Err(error) = core.llm.resolve_runtime(request.proofread_model_id.as_deref()) {
            return Err(TranscribeError::new(
                409,
                format!("LLM 校对不可用：{}。请先在设置页配置 LLM，或关闭校对", error.user_message),
            ));
        }
    }
    let path = validate_path(&request.path)?;
    let hash = content_hash(&path).await?;
    let transcriber = &core.transcriber;

    if let Some(cached) = transcriber.cache_lookup(&core, &hash, &cache_bucket(&core, engine, &request.language)) {
        let variant = request
            .proofread
            .then(|| {
                cached.get("proofread").and_then(|p| p.get(variant_key(request.proofread_model_id.as_deref()))).cloned()
            })
            .flatten()
            // 旧缓存里可能有部分窗口保留原文的变体：不复用，重新校对
            .filter(variant_is_complete);
        if !request.proofread || variant.is_some() {
            tracing::info!("文件转写缓存命中: {}（{engine}）", path.display());
            let payload = shape_payload(&cached, request.want_segments, true, variant.as_ref());
            return Ok(Outcome::Result(save_record(&core, &request, &path, &hash, engine, payload, false)));
        }
        // ASR 命中但校对变体缺失 → 走 202 只跑校对阶段
    }

    let duration = media::probe_duration(&path).await?;
    if duration.is_some_and(|duration| duration > media::MAX_DURATION_SECONDS as f64) {
        let duration = duration.unwrap_or_default();
        return Err(TranscribeError::new(
            413,
            format!(
                "音频时长约 {:.0} 分钟，超过上限 {:.0} 分钟",
                duration / 60.0,
                media::MAX_DURATION_SECONDS as f64 / 60.0
            ),
        ));
    }
    let return_job = requires_async_job(&request, duration);
    let job_id = start_job(core.clone(), request, path, hash, duration.unwrap_or_default(), engine)?;
    if return_job {
        return Ok(Outcome::Job(job_id));
    }
    wait_for_job(&core, &job_id).await.map(Outcome::Result)
}

/// 在调用方已持有执行许可时跑一次转写并写缓存；许可必须覆盖完整任务生命周期。
///
/// 被取消时返回 [`TranscribeError::cancelled`]、不写缓存；本地引擎要等正在推理的那一块结束才返回，
/// 这样调用方释放执行许可时引擎确实空闲了。
async fn run_transcription_locked(
    core: &Arc<CoreState>,
    path: &Path,
    language: &str,
    hash: &str,
    engine: &str,
    hook: &AsrHook,
) -> Result<Value, TranscribeError> {
    let samples = hook.token.run(async { Ok(media::decode_pcm16k(path).await?) }).await?;
    if samples.is_empty() {
        return Err(TranscribeError::new(415, "无法解码：没有音频数据"));
    }
    recognize_samples(core, samples, language, hash, engine, hook).await
}

/// 识别解码后的音频并写缓存（[`run_transcription_locked`] 的后半段）。
///
/// 不完整的结果（带 `warnings`）也写进缓存文件，只为记住对应的记录；查缓存时不算命中，见 [`bucket_is_complete`]。
async fn recognize_samples(
    core: &Arc<CoreState>,
    samples: Vec<i16>,
    language: &str,
    hash: &str,
    engine: &str,
    hook: &AsrHook,
) -> Result<Value, TranscribeError> {
    // ffprobe 的 duration 可能来自容器估算。解码后的样本数才是实际交给识别引擎的音频长度，
    // 记录、校对时间窗和前端进度都必须以它为准。
    let duration = decoded_duration_seconds(samples.len());
    hook.set_total_seconds(duration);
    hook.tick(0.0);
    let payload = match crate::stt::local_kind(engine) {
        // 本地引擎（Whisper / Qwen3-ASR）：分段时间戳原样进入 payload，供校对窗口与前端使用
        Some(kind) => {
            let chunk_hook = hook.clone();
            let on_chunk: crate::stt::ChunkProgress =
                Box::new(move |done, _total| chunk_hook.tick(done as f64 / SAMPLE_RATE as f64));
            let outcome =
                crate::stt::transcribe_local_with_progress(core.clone(), kind, language.to_string(), samples, on_chunk)
                    .await;
            if hook.token.is_cancelled() {
                return Err(TranscribeError::cancelled());
            }
            let (model_label, transcript) =
                outcome.map_err(|error| TranscribeError::new(500, format!("转写失败：{error}")))?;
            let segments = transcript
                .segments
                .iter()
                .map(|segment| json!({ "start": segment.start, "end": segment.end, "text": segment.text }))
                .collect::<Vec<_>>();
            json!({
                "text": transcript.text,
                "duration_seconds": if duration > 0.0 { duration } else { transcript.duration },
                "engine": model_label,
                "segments": segments,
            })
        }
        None => match engine {
            "deepseek_asr" => hook.token.run(run_deepseek(core, &samples, duration, hook)).await?,
            "doubao_web_asr" => hook.token.run(run_doubao_web(core, &samples, duration, hook)).await?,
            "doubao_ime_asr" => hook.token.run(run_doubao_ime(core, &samples, duration, hook)).await?,
            "wetype_asr" => hook.token.run(run_wetype(core, &samples, duration, hook)).await?,
            _ => hook.token.run(run_doubao(core, language, &samples, duration, engine, hook)).await?,
        },
    };
    if hook.token.is_cancelled() {
        return Err(TranscribeError::cancelled());
    }
    core.transcriber.cache_store(core, hash, &cache_bucket(core, engine, language), &payload);
    Ok(payload)
}

/// 豆包路径：按单会话上限分段推流，段偏移拼成时间戳。
async fn run_doubao(
    core: &CoreState,
    language: &str,
    samples: &[i16],
    duration: f64,
    engine: &str,
    hook: &AsrHook,
) -> Result<Value, TranscribeError> {
    let config = crate::stt::doubao_config(core);
    let session_samples = DOUBAO_SESSION_SECONDS * SAMPLE_RATE;
    let mut segments = Vec::new();
    let mut billing_ms = 0i64;
    let mut warnings = Vec::new();
    let total_chunks = samples.chunks(session_samples).len();
    for (index, chunk) in samples.chunks(session_samples).enumerate() {
        let offset = (index * session_samples) as f64 / SAMPLE_RATE as f64;
        // 进度按已推送的音频秒数算（推流比实时快，推完后还要等服务端吐完结果）
        let mut on_push = |pushed: usize| hook.tick(offset + pushed as f64 / SAMPLE_RATE as f64);
        let outcome = crate::stt::doubao::transcribe_pcm_with_progress(&config, language, "", chunk, &mut on_push)
            .await
            .map_err(|e| {
                if hook.token.is_cancelled() {
                    TranscribeError::cancelled()
                } else {
                    TranscribeError::new(500, format!("转写失败：{e}"))
                }
            })?;
        billing_ms += outcome.audio_duration_ms.max(0);
        if let Some(warning) = outcome.warning {
            warnings.push(format!("第 {}/{} 段{warning}", index + 1, total_chunks));
        }
        if !outcome.text.is_empty() {
            segments.push(json!({
                "start": offset,
                "end": offset + chunk.len() as f64 / SAMPLE_RATE as f64,
                "text": outcome.text,
            }));
        }
    }
    let text = segments.iter().filter_map(|s| s["text"].as_str()).collect::<Vec<_>>().join(" ");
    let mut payload = json!({
        "text": text,
        "duration_seconds": if duration > 0.0 { duration } else { samples.len() as f64 / SAMPLE_RATE as f64 },
        "engine": format!("{engine}:bigmodel"),
        "segments": segments,
    });
    if billing_ms > 0 {
        payload["billing"] =
            json!({ "audio_duration_seconds": (billing_ms as f64 / 1000.0 * 1000.0).round() / 1000.0 });
    }
    if !warnings.is_empty() {
        payload["warnings"] = json!(warnings);
    }
    Ok(payload)
}

/// DeepSeek 路径：接口单次最长 120 秒，按 115 秒切块顺序识别，段偏移拼成时间戳。
async fn run_deepseek(
    core: &CoreState,
    samples: &[i16],
    duration: f64,
    hook: &AsrHook,
) -> Result<Value, TranscribeError> {
    let config = crate::stt::deepseek_config(core);
    let mut on_chunk = |done: usize, _total: usize| hook.tick(done as f64 / SAMPLE_RATE as f64);
    let transcript =
        crate::stt::deepseek::transcribe_pcm_with_progress(&config, samples, &mut on_chunk).await.map_err(|error| {
            if hook.token.is_cancelled() {
                TranscribeError::cancelled()
            } else {
                TranscribeError::new(500, format!("转写失败：{error}"))
            }
        })?;
    let segments = transcript
        .segments
        .iter()
        .map(|segment| json!({ "start": segment.start, "end": segment.end, "text": segment.text }))
        .collect::<Vec<_>>();
    let mut payload = json!({
        "text": transcript.text,
        "duration_seconds": if duration > 0.0 { duration } else { samples.len() as f64 / SAMPLE_RATE as f64 },
        "engine": "deepseek-asr",
        "segments": segments,
    });
    if !transcript.warnings.is_empty() {
        payload["warnings"] = json!(transcript.warnings);
    }
    Ok(payload)
}

/// 豆包网页匿名路径：实时速率推流；引擎内部按 13 分钟会话上限自动分段。
async fn run_doubao_web(
    core: &CoreState,
    samples: &[i16],
    duration: f64,
    hook: &AsrHook,
) -> Result<Value, TranscribeError> {
    let config = crate::stt::doubao_web_config(core);
    let mut on_push = |pushed: usize| hook.tick(pushed as f64 / SAMPLE_RATE as f64);
    let text = crate::stt::doubao_web::transcribe_pcm_with_progress(&config, samples, &mut on_push).await.map_err(
        |error| {
            if hook.token.is_cancelled() {
                TranscribeError::cancelled()
            } else {
                TranscribeError::new(500, format!("转写失败：{error}"))
            }
        },
    )?;
    Ok(doubao_web_payload(text, duration, samples.len()))
}

fn doubao_web_payload(text: String, duration: f64, samples: usize) -> Value {
    let end = if duration > 0.0 { duration } else { samples as f64 / SAMPLE_RATE as f64 };
    // 校对链路从 segments 取文本；豆包网页不返回时间戳，但必须给一个覆盖整段的 segment，
    // 否则开启 LLM 校对时会误判成 asr_empty 并静默跳过。
    let segments = if text.trim().is_empty() {
        Vec::new()
    } else {
        vec![json!({ "start": 0.0, "end": end, "text": text.clone() })]
    };
    json!({
        "text": text,
        "duration_seconds": end,
        "engine": "doubao_web_asr",
        "segments": segments,
    })
}

/// 豆包输入法语音：整段发送；协议层按段返回中间稿/最终稿，客户端已按段累积成完整正文。
async fn run_doubao_ime(
    core: &CoreState,
    samples: &[i16],
    duration: f64,
    hook: &AsrHook,
) -> Result<Value, TranscribeError> {
    let config = crate::stt::doubao_ime_config(core);
    let mut on_push = |pushed: usize| hook.tick(pushed as f64 / SAMPLE_RATE as f64);
    let text = crate::stt::doubao_ime::transcribe_pcm_with_progress(&config, samples, &mut on_push).await.map_err(
        |error| {
            if hook.token.is_cancelled() {
                TranscribeError::cancelled()
            } else {
                TranscribeError::new(500, format!("转写失败：{error}"))
            }
        },
    )?;
    Ok(doubao_ime_payload(text, duration, samples.len()))
}

fn doubao_ime_payload(text: String, duration: f64, samples: usize) -> Value {
    let end = if duration > 0.0 { duration } else { samples as f64 / SAMPLE_RATE as f64 };
    let segments = if text.trim().is_empty() {
        Vec::new()
    } else {
        vec![json!({ "start": 0.0, "end": end, "text": text.clone() })]
    };
    json!({
        "text": text,
        "duration_seconds": end,
        "engine": "doubao_ime_asr",
        "segments": segments,
    })
}

/// 微信输入法语音：引擎按 60 秒分段依次识别，每段之后上报进度、检查取消；
/// 协议层只返回最终文字，segments 的起止就是分段边界，不伪造段内时间戳。
async fn run_wetype(
    core: &CoreState,
    samples: &[i16],
    duration: f64,
    hook: &AsrHook,
) -> Result<Value, TranscribeError> {
    #[cfg(windows)]
    {
        let config = crate::stt::wetype_config(core);
        let mut on_segment = |done: usize, _total: usize| hook.tick(done as f64 / SAMPLE_RATE as f64);
        let transcript = crate::stt::wetype::transcribe_pcm_with_progress(&config, samples, &mut on_segment)
            .await
            .map_err(|error| {
                if hook.token.is_cancelled() {
                    TranscribeError::cancelled()
                } else {
                    TranscribeError::new(500, format!("转写失败：{error}"))
                }
            })?;
        let segments = transcript
            .segments
            .iter()
            .filter(|segment| !segment.text.is_empty())
            .map(|segment| json!({ "start": segment.start, "end": segment.end, "text": segment.text }))
            .collect::<Vec<_>>();
        let text = transcript.text;
        Ok(json!({
            "text": text,
            "duration_seconds": if duration > 0.0 { duration } else { samples.len() as f64 / SAMPLE_RATE as f64 },
            "engine": "wetype_asr",
            "segments": segments,
        }))
    }
    #[cfg(not(windows))]
    {
        let _ = (core, samples, duration, hook);
        Err(TranscribeError::new(409, "微信输入法语音仅支持 Windows"))
    }
}

fn start_job(
    core: Arc<CoreState>,
    request: TranscribeRequest,
    path: PathBuf,
    hash: String,
    duration: f64,
    engine: &'static str,
) -> Result<String, TranscribeError> {
    let model_gate = if crate::stt::local_kind(engine).is_some() {
        Some(
            core.model_gate
                .clone()
                .try_read_owned()
                .map_err(|_| TranscribeError::busy("本地模型正在维护，请稍后重试"))?,
        )
    } else {
        None
    };
    // 受理即取得执行权；guard 随任务移动，直到 ASR / 校对全部结束才释放。
    let permit = core.transcriber.try_acquire_busy()?;
    let job_id = uuid::Uuid::new_v4().simple().to_string();
    let cancel = CancelToken::default();
    {
        let mut jobs = core.transcriber.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let started_at = core.transcriber.job_now();
        prune(&mut jobs, started_at);
        if jobs.len() >= JOB_MAX_ENTRIES {
            return Err(TranscribeError::busy("转写任务表已满，请稍后重试"));
        }
        jobs.insert(
            job_id.clone(),
            Job {
                status: "running",
                stage: "asr",
                progress: None,
                result: None,
                error: String::new(),
                error_status: 500,
                finished_at: None,
                heartbeat_at: started_at,
                cancel: cancel.clone(),
                completion: Arc::new(tokio::sync::Notify::new()),
            },
        );
    }
    tracing::info!("转写任务已受理 {job_id}（{engine}，校对={}，{duration:.0}s）", request.proofread);
    let id = job_id.clone();
    tokio::spawn(async move {
        // guard 随后台任务存活，覆盖 ASR 与校对；成功、失败或 panic 时才释放。
        let _model_gate = model_gate;
        let _permit = permit;
        execute_and_finish_job(
            core.clone(),
            id.clone(),
            cancel.clone(),
            execute_job(&core, &id, &request, &path, &hash, duration, engine, &cancel),
        )
        .await;
        drop(_permit);
    });
    Ok(job_id)
}

/// 任务体统一收口：捕获 panic、落终态并唤醒等待同步结果的请求。
async fn execute_and_finish_job(
    core: Arc<CoreState>,
    id: String,
    cancel: CancelToken,
    work: impl std::future::Future<Output = Result<Value, TranscribeError>>,
) {
    let outcome = std::panic::AssertUnwindSafe(work).catch_unwind().await;
    core.transcriber.finish_job(&id, |job| match outcome {
        Ok(Ok(result)) => {
            job.stage = "done";
            job.status = "done";
            job.result = Some(result);
        }
        Ok(Err(_)) if cancel.is_cancelled() => {
            tracing::info!("转写任务 {id} 已取消（阶段 {}）", job.stage);
            job.status = "cancelled";
            job.error = crate::stt::TRANSCRIBE_CANCELLED.to_string();
        }
        Ok(Err(error)) => {
            job.status = "failed";
            job.error_status = error.status;
            job.error = error.message;
        }
        Err(_) => {
            job.status = "failed";
            job.error_status = 500;
            job.error = "转写任务异常退出，请重试".into();
        }
    });
}

/// 识别进度写进任务表：`{stage: "asr", done_seconds, total_seconds}`（秒，保留一位小数）。
///
/// 豆包逐帧推流时每 200ms 音频回调一次，这里只在前进满 1 秒或到达末尾时才写，避免反复改任务表。
fn asr_progress_reporter(core: Arc<CoreState>, job_id: String, duration: f64) -> AsrProgressReporter {
    let total_seconds = Arc::new(Mutex::new((duration.max(0.0) * 10.0).round() / 10.0));
    let report_total = total_seconds.clone();
    let last = Mutex::new(f64::NEG_INFINITY);
    let report = Arc::new(move |done_seconds: f64| {
        let total_seconds = *report_total.lock().unwrap_or_else(|error| error.into_inner());
        let mut done = (done_seconds.max(0.0) * 10.0).round() / 10.0;
        if total_seconds > 0.0 {
            done = done.min(total_seconds);
        }
        {
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            let at_end = total_seconds > 0.0 && done >= total_seconds;
            if done - *last < 1.0 && !(at_end && done > *last) {
                return;
            }
            *last = done;
        }
        core.transcriber
            .set_job_progress(&job_id, json!({ "stage": "asr", "done_seconds": done, "total_seconds": total_seconds }));
    });
    (report, total_seconds)
}

/// 后台任务体：ASR（缓存命中可跳过）→（可选）校对；校对整体降级不算失败。
///
/// 取消发生在识别阶段时什么都不写；发生在校对阶段时，已完成的识别结果照常留在缓存里
/// （换个模型重新校对不必再识别一遍），校对变体不写。
#[allow(clippy::too_many_arguments)]
async fn execute_job(
    core: &Arc<CoreState>,
    job_id: &str,
    request: &TranscribeRequest,
    path: &Path,
    hash: &str,
    duration: f64,
    engine: &str,
    cancel: &CancelToken,
) -> Result<Value, TranscribeError> {
    let bucket_key = cache_bucket(core, engine, &request.language);
    let cached = core.transcriber.cache_lookup(core, hash, &bucket_key);
    let recognized = cached.is_none();
    let mut payload = match cached {
        Some(bucket) => bucket,
        None => {
            // 解码前先刷新一次心跳，避免长文件在拿到真实时长前被前端判成停滞。
            core.transcriber.heartbeat_job(job_id);
            let (report, total_seconds) = asr_progress_reporter(core.clone(), job_id.to_string(), duration);
            report(0.0);
            let hook = AsrHook { token: cancel.clone(), report, total_seconds };
            let payload = run_transcription_locked(core, path, &request.language, hash, engine, &hook).await?;
            core.transcriber.heartbeat_job(job_id);
            payload
        }
    };
    if cancel.is_cancelled() {
        return Err(TranscribeError::cancelled());
    }
    if request.proofread {
        core.transcriber.update_job(job_id, |job| {
            job.stage = "proofreading";
            job.progress = None;
        });
        let segments = payload.get("segments").and_then(Value::as_array).cloned().unwrap_or_default();
        let options = proofread::ProofreadOptions::from_request(request.proofread_options.as_ref());
        let texts: Vec<String> = segments
            .iter()
            .map(|segment| segment.get("text").and_then(Value::as_str).unwrap_or("").to_string())
            .collect();
        let window_total = proofread::split_windows(&texts, &options).len();
        core.transcriber.set_job_progress(job_id, json!({ "window_done": 0, "window_total": window_total }));
        let progress_core = core.clone();
        let progress_id = job_id.to_string();
        let result = cancel
            .run(async {
                proofread::run(core, request.proofread_model_id.as_deref(), options, segments, move |done, total| {
                    progress_core
                        .transcriber
                        .set_job_progress(&progress_id, json!({ "window_done": done, "window_total": total }));
                })
                .await
                .map_err(|e| TranscribeError::new(409, format!("LLM 校对不可用：{}", e.user_message)))
            })
            .await?;
        core.transcriber.heartbeat_job(job_id);
        payload["raw_text"] = payload.get("text").cloned().unwrap_or_else(|| json!(""));
        if result.applied {
            payload["text"] = json!(result.text);
            payload["segments"] = json!(result.segments);
            // 全部窗口都校对成功才写缓存变体：整体降级或部分窗口保留原文都不写，下次可重试校对
            if result.is_complete() {
                core.transcriber.store_proofread_variant(
                    core,
                    hash,
                    &bucket_key,
                    request.proofread_model_id.as_deref(),
                    &result,
                );
            }
        }
        payload["proofread"] = result.meta();
    }
    let payload = shape_payload(&payload, request.want_segments, false, None);
    Ok(save_record(core, request, path, hash, engine, payload, recognized))
}

/// 把转写结果存进记录集，并在响应里带上 `record_id`。
///
/// 无音频的文本记录：`raw_text` 是识别原文，校对成功时 `optimized_text` 是校对稿；`source_file` 是原文件名。
/// 同一文件同一引擎桶（引擎 + 模型 + 识别语言）只建一条：记录 id 记在缓存引擎桶里，记录还在时只在有新校对稿时更新它，被删了才重建。
/// `recognized` 表示这次重新识别过音频（不是取自缓存）：已有记录是上次没识别完整的，整条换成这次的结果；
/// 用户改过的不覆盖，另建一条。
/// 存记录失败只写日志，不影响转写结果。
fn save_record(
    core: &CoreState,
    request: &TranscribeRequest,
    path: &Path,
    hash: &str,
    engine: &str,
    mut payload: Value,
    recognized: bool,
) -> Value {
    use crate::records::{Record, RecordStatus};

    let text = payload.get("text").and_then(Value::as_str).unwrap_or("").to_string();
    let proofread_applied =
        payload.get("proofread").and_then(|p| p.get("applied")).and_then(Value::as_bool).unwrap_or(false);
    let proofread_tokens = if proofread_applied {
        payload.get("proofread").and_then(|p| p.get("total_tokens")).and_then(Value::as_u64).unwrap_or(0)
    } else {
        0
    };
    let proofread_was_cached = payload.get("cached").and_then(Value::as_bool).unwrap_or(false);
    let raw_text = match payload.get("raw_text").and_then(Value::as_str) {
        Some(raw) if proofread_applied => raw.to_string(),
        _ => text.clone(),
    };
    let optimized_text = proofread_applied.then(|| text.clone());
    let duration = payload.get("duration_seconds").and_then(Value::as_f64).unwrap_or(0.0);
    let status = if optimized_text.is_some() { RecordStatus::Optimized } else { RecordStatus::Transcribed };
    let asr_warnings: Vec<String> = payload
        .get("warnings")
        .and_then(Value::as_array)
        .map(|warnings| warnings.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();

    let bucket_key = cache_bucket(core, engine, &request.language);
    let existing = core
        .transcriber
        .bucket_record_id(core, hash, &bucket_key)
        .filter(|id| core.records.get(id).is_ok_and(|record| !(recognized && record.is_modified)));
    let record_id = match existing {
        Some(id) if recognized => {
            let outcome = core.records.patch(&id, |record| {
                record.raw_text = Some(raw_text.clone());
                record.optimized_text = optimized_text.clone();
                record.optimize_time = None;
                record.duration = duration;
                record.status = status;
                record.error = None;
                record.asr_warnings = asr_warnings.clone();
                if proofread_tokens > 0 {
                    record.optimize_tokens = Some(record.optimize_tokens.unwrap_or(0).saturating_add(proofread_tokens));
                }
            });
            if let Err(error) = outcome {
                tracing::warn!("更新文件转写记录 {id} 失败：{error}");
            }
            Some(id)
        }
        Some(id) => {
            // 已有记录：只在这次带来了新的校对稿时更新（用户改过的不覆盖）
            let stale = |record: &Record| {
                optimized_text
                    .as_deref()
                    .is_some_and(|optimized| !record.is_modified && record.optimized_text.as_deref() != Some(optimized))
            };
            let update_text = core.records.get(&id).is_ok_and(|record| stale(&record));
            let update_tokens = !proofread_was_cached && proofread_tokens > 0;
            if update_text || update_tokens {
                let outcome = core.records.patch(&id, |record| {
                    if update_text {
                        record.optimized_text = optimized_text.clone();
                        record.status = RecordStatus::Optimized;
                    }
                    if update_tokens {
                        record.optimize_tokens =
                            Some(record.optimize_tokens.unwrap_or(0).saturating_add(proofread_tokens));
                    }
                });
                if let Err(error) = outcome {
                    tracing::warn!("更新文件转写记录 {id} 失败：{error}");
                }
            }
            Some(id)
        }
        None => {
            let id = crate::records::new_record_id();
            let source_file = path.file_name().map(|name| name.to_string_lossy().into_owned());
            let record = Record {
                id: id.clone(),
                duration,
                status,
                raw_text: Some(raw_text),
                optimized_text,
                engine: Some(engine.to_string()),
                language: Some(crate::stt::effective_language(engine, &request.language)),
                source_file,
                optimize_tokens: (proofread_tokens > 0).then_some(proofread_tokens),
                asr_warnings,
                ..Default::default()
            };
            match core.records.insert(record) {
                Ok(()) => {
                    core.transcriber.set_bucket_record_id(core, hash, &bucket_key, &id);
                    tracing::info!("文件转写已存入记录集：{id}（{}）", path.display());
                    Some(id)
                }
                Err(error) => {
                    tracing::warn!("文件转写结果存入记录集失败：{error}");
                    None
                }
            }
        }
    };
    if let Some(id) = record_id {
        payload["record_id"] = json!(id);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn incomplete_doubao_stub() -> String {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let mut requested = false;
            while let Some(Ok(message)) = ws.next().await {
                if !matches!(message, Message::Binary(_)) {
                    continue;
                }
                if !requested {
                    requested = true;
                    let ack =
                        crate::stt::sauc::build_server_result_frame(&json!({ "result": { "text": "" } }), false, false);
                    let _ = ws.send(Message::binary(ack)).await;
                    continue;
                }
                let partial = crate::stt::sauc::build_server_result_frame(
                    &json!({ "result": { "text": "半截结果" } }),
                    false,
                    false,
                );
                let _ = ws.send(Message::binary(partial)).await;
                let _ = ws.send(Message::Close(Some(CloseFrame { code: CloseCode::Error, reason: "".into() }))).await;
                return;
            }
        });
        format!("ws://{address}")
    }

    #[test]
    fn 响应整形_校对变体覆盖正文() {
        let entry = json!({"text": "原文", "duration_seconds": 3.0, "engine": "doubao_asr:bigmodel",
            "segments": [{"start": 0.0, "end": 3.0, "text": "原文"}], "billing": {"audio_duration_seconds": 3.0},
            "warnings": ["第 2/2 段识别失败"]});
        let plain = shape_payload(&entry, false, true, None);
        assert_eq!(plain["cached"], true);
        assert_eq!(plain["warnings"][0], "第 2/2 段识别失败");
        assert!(plain.get("segments").is_none());
        let variant = json!({"text": "校对文", "segments": [{"start": 0.0, "end": 3.0, "text": "校对文"}], "windows": 1, "requests": 1, "model_label": "DS"});
        let shaped = shape_payload(&entry, true, true, Some(&variant));
        assert_eq!(shaped["text"], "校对文");
        assert_eq!(shaped["raw_text"], "原文");
        assert_eq!(shaped["proofread"]["llm_model"], "DS");
        assert_eq!(shaped["segments"][0]["text"], "校对文");
    }

    #[test]
    fn 时长未知强制走后台任务_解码样本数换算权威时长() {
        let request = TranscribeRequest {
            path: "a.webm".into(),
            language: "zh".into(),
            want_segments: false,
            engine: "doubao_asr".into(),
            proofread: false,
            proofread_model_id: None,
            proofread_options: None,
            async_job: false,
        };
        assert!(requires_async_job(&request, None), "没有 Duration 时必须后台解码并汇报真实进度");
        assert!(requires_async_job(&request, Some(ASYNC_THRESHOLD_SECONDS + 0.1)));
        assert!(!requires_async_job(&request, Some(30.0)));
        assert_eq!(decoded_duration_seconds(SAMPLE_RATE * 42), 42.0);
    }

    #[tokio::test]
    async fn 豆包未收到末包_警告进结果与记录_重试不命中缓存() {
        let dir = std::env::temp_dir().join(format!("att-ft-incomplete-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        let endpoint = incomplete_doubao_stub().await;
        core.apply_settings_update(&json!({
            "doubao_asr_api_key": "test-token",
            "doubao_asr_endpoint": endpoint,
        }))
        .unwrap();

        let payload =
            recognize_samples(&core, vec![0i16; 2_000], "zh", "incomplete-hash", "doubao_asr", &AsrHook::none())
                .await
                .unwrap();
        assert_eq!(payload["text"], "半截结果");
        assert!(payload["warnings"][0].as_str().unwrap().contains("识别可能不完整"));

        let bucket = cache_bucket(&core, "doubao_asr", "zh");
        assert!(core.transcriber.cache_lookup(&core, "incomplete-hash", &bucket).is_none(), "未收到末包的结果不能复用");

        let request = file_request("doubao_asr");
        let path = PathBuf::from("/media/a.mp3");
        let payload = shape_payload(&payload, true, false, None);
        let saved = save_record(&core, &request, &path, "incomplete-hash", "doubao_asr", payload, true);
        assert_eq!(saved["segments"].as_array().unwrap().len(), 1, "已有分段照常返回");
        let record = core.records.get(saved["record_id"].as_str().unwrap()).unwrap();
        assert_eq!(record.raw_text.as_deref(), Some("半截结果"));
        assert_eq!(json!(record.asr_warnings), saved["warnings"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn file_request(engine: &str) -> TranscribeRequest {
        TranscribeRequest {
            path: String::new(),
            language: "zh".into(),
            want_segments: true,
            engine: engine.into(),
            proofread: false,
            proofread_model_id: None,
            proofread_options: None,
            async_job: true,
        }
    }

    #[tokio::test]
    async fn deepseek_某一块失败_警告保留_重试重新识别并补全同一条记录() {
        use crate::llm::testing::{stub_routes, StubRoute};

        let dir = std::env::temp_dir().join(format!("att-ft-deepseek-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        // 两块：第二块的采样都是 "BB"，桩据此让它失败
        let mut samples = vec![0x4141i16; crate::stt::deepseek::MAX_CHUNK_SAMPLES];
        samples.extend(vec![0x4242i16; 2 * SAMPLE_RATE]);
        let request = file_request("deepseek_asr");
        let path = PathBuf::from("/media/访谈.mp3");
        let bucket = cache_bucket(&core, "deepseek_asr", "zh");
        let transcribe = async |routes: Vec<StubRoute>| {
            let (base, _requests) = stub_routes(routes).await;
            core.apply_settings_update(
                &json!({ "deepseek_asr_api_key": "sk-test", "deepseek_asr_endpoint": format!("{base}/v1/tools/asr") }),
            )
            .unwrap();
            let payload =
                recognize_samples(&core, samples.clone(), "zh", "h1", "deepseek_asr", &AsrHook::none()).await.unwrap();
            save_record(&core, &request, &path, "h1", "deepseek_asr", shape_payload(&payload, true, false, None), true)
        };
        let first_ok = || StubRoute::json("POST /v1/tools/asr", 200, r#"{"text":"前半段"}"#).when_body("AAAA");

        let broken = StubRoute::json("POST /v1/tools/asr", 400, "{}").when_body("BBBB");
        let partial = transcribe(vec![broken, first_ok()]).await;
        assert_eq!(partial["text"], "前半段");
        assert_eq!(partial["segments"].as_array().unwrap().len(), 1);
        assert!(partial["warnings"][0].as_str().unwrap().contains("第 2/2 段识别失败"), "{partial}");
        assert!(partial.get("proofread").is_none(), "识别警告不混进校对信息");
        let id = partial["record_id"].as_str().unwrap().to_string();
        assert_eq!(json!(core.records.get(&id).unwrap().asr_warnings), partial["warnings"]);
        assert!(core.transcriber.cache_lookup(&core, "h1", &bucket).is_none(), "缺段的结果不能当成功缓存复用");

        // 重试拿到完整结果：补全同一条记录、清掉警告，之后命中缓存
        let whole = StubRoute::json("POST /v1/tools/asr", 200, r#"{"text":"后半段"}"#).when_body("BBBB");
        let complete = transcribe(vec![whole, first_ok()]).await;
        assert_eq!(complete["text"], "前半段\n后半段");
        assert!(complete.get("warnings").is_none());
        assert_eq!(complete["record_id"], json!(id), "同一文件同一引擎只有一条记录");
        let record = core.records.get(&id).unwrap();
        assert_eq!(record.raw_text.as_deref(), Some("前半段\n后半段"));
        assert!(record.asr_warnings.is_empty());
        assert_eq!(core.records.list(None, 10, 0).len(), 1);
        let cached = core.transcriber.cache_lookup(&core, "h1", &bucket).expect("完整结果命中缓存");
        assert_eq!(cached["record_id"], json!(id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 重新识别不覆盖用户改过的记录_另存一条() {
        let dir = std::env::temp_dir().join(format!("att-ft-edited-{}", uuid::Uuid::new_v4()));
        let core = CoreState::init(&dir, crate::Platform::Macos).unwrap();
        let request = file_request("deepseek_asr");
        let path = PathBuf::from("/media/访谈.mp3");
        let bucket = cache_bucket(&core, "deepseek_asr", "zh");
        let save = |entry: Value| {
            core.transcriber.cache_store(&core, "h1", &bucket, &entry);
            let payload = save_record(
                &core,
                &request,
                &path,
                "h1",
                "deepseek_asr",
                shape_payload(&entry, true, false, None),
                true,
            );
            payload["record_id"].as_str().unwrap().to_string()
        };
        let edited = save(json!({ "text": "半截", "segments": [], "warnings": ["第 2/2 段识别失败"] }));
        core.records
            .patch(&edited, |record| {
                record.raw_text = Some("半截，手工补全".into());
                record.is_modified = true;
            })
            .unwrap();
        let fresh = save(json!({ "text": "完整正文", "segments": [] }));
        assert_ne!(fresh, edited);
        assert_eq!(core.records.get(&edited).unwrap().raw_text.as_deref(), Some("半截，手工补全"));
        assert_eq!(core.records.get(&fresh).unwrap().raw_text.as_deref(), Some("完整正文"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 旧缓存里缺段的结果不再命中_完整的照常命中() {
        let dir = std::env::temp_dir().join(format!("att-ft-old-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // 旧版本写下的缓存：DeepSeek 缺段结果带着 warnings 进了缓存
        std::fs::write(
            dir.join("transcribe_file_cache.json"),
            json!({
                "h1": { "engines": { "deepseek_asr||auto": { "text": "半截", "warnings": ["第 2/2 段识别失败"] } } },
                "h2": { "engines": { "deepseek_asr||auto": { "text": "完整" } } },
            })
            .to_string(),
        )
        .unwrap();
        let core = CoreState::init(&dir, crate::Platform::Macos).unwrap();
        let bucket = cache_bucket(&core, "deepseek_asr", "zh");
        assert!(core.transcriber.cache_lookup(&core, "h1", &bucket).is_none());
        assert_eq!(core.transcriber.cache_lookup(&core, "h2", &bucket).unwrap()["text"], "完整");

        // 旧记录没有 asr_warnings 字段：照常读，按识别完整处理
        let mut old = serde_json::to_value(crate::records::Record::default()).unwrap();
        old.as_object_mut().unwrap().remove("asr_warnings");
        assert!(serde_json::from_value::<crate::records::Record>(old).unwrap().asr_warnings.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn 伪装成_mp3_的播放列表在探测阶段返回415() {
        let dir = std::env::temp_dir().join(format!("att-ft-playlist-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        for (name, body) in
            [("a.mp3", "#EXTM3U\n#EXTINF:1,\nother.wav\n"), ("b.mp3", "ffconcat version 1.0\nfile other.wav\n")]
        {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            let request = TranscribeRequest {
                path: path.to_string_lossy().into_owned(),
                language: "zh".into(),
                want_segments: false,
                engine: "doubao_web_asr".into(),
                proofread: false,
                proofread_model_id: None,
                proofread_options: None,
                async_job: false,
            };
            let error = match handle(core.clone(), request).await {
                Err(error) => error,
                Ok(_) => panic!("播放列表输入必须被拒绝"),
            };
            assert_eq!(error.status, 415);
            assert!(error.message.contains("播放列表"), "{}", error.message);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 豆包网页响应_为校对提供覆盖整段的_segment() {
        let payload = doubao_web_payload("你好世界".into(), 3.5, 56_000);
        assert_eq!(payload["text"], "你好世界");
        assert_eq!(payload["engine"], "doubao_web_asr");
        assert_eq!(payload["segments"], json!([{ "start": 0.0, "end": 3.5, "text": "你好世界" }]));

        let empty = doubao_web_payload("  ".into(), 1.0, 16_000);
        assert_eq!(empty["segments"], json!([]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn 并发受理_执行许可只发给一个任务() {
        let dir = std::env::temp_dir().join(format!("att-ft-busy-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        let request = || TranscribeRequest {
            path: "unused.wav".into(),
            language: "zh".into(),
            want_segments: false,
            engine: "deepseek_asr".into(),
            proofread: false,
            proofread_model_id: None,
            proofread_options: None,
            async_job: false,
        };
        let path = PathBuf::from("unused.wav");

        // current_thread runtime 下不主动 yield，后台任务尚未开始，受理取得的 guard 仍在。
        let first =
            start_job(core.clone(), request(), path.clone(), "first-hash".into(), 3600.0, "deepseek_asr").unwrap();
        assert!(core.transcriber.is_busy(), "受理后台任务后必须能从外部观察到忙碌状态");
        let busy_job =
            start_job(core.clone(), request(), path.clone(), "second-hash".into(), 3600.0, "deepseek_asr").unwrap_err();
        assert_eq!(busy_job.status, 503);
        assert_eq!(busy_job.retry_after, Some(BUSY_RETRY_AFTER_SECONDS));

        // 让已受理任务真正执行：它应因文件不存在而失败，而不是因「引擎忙」失败。
        let job = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::task::yield_now().await;
                let job = core.transcriber.get_job(&first).unwrap();
                if job["status"] != "running" {
                    break job;
                }
            }
        })
        .await
        .expect("已受理任务应结束");
        assert_eq!(job["status"], "failed");
        assert!(!job["error"].as_str().unwrap_or("").contains("引擎忙"), "{}", job["error"]);
        assert!(!core.transcriber.is_busy(), "任务结束后必须恢复空闲");

        // 任务结束后许可释放，下一批请求可以继续受理。
        let third = start_job(core.clone(), request(), path, "third-hash".into(), 3600.0, "deepseek_asr").unwrap();
        assert!(!third.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn 同步等待future被丢弃_后台任务仍持锁直到真正结束() {
        let dir = std::env::temp_dir().join(format!("att-ft-drop-wait-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        let permit = core.transcriber.try_acquire_busy().unwrap();
        let cancel = CancelToken::default();
        core.transcriber.jobs.lock().unwrap().insert(
            "drop-wait-job".into(),
            Job {
                status: "running",
                stage: "asr",
                progress: None,
                result: None,
                error: String::new(),
                error_status: 500,
                finished_at: None,
                heartbeat_at: now_secs(),
                cancel: cancel.clone(),
                completion: Arc::new(tokio::sync::Notify::new()),
            },
        );
        let release = Arc::new(tokio::sync::Notify::new());
        tokio::spawn({
            let core = core.clone();
            let release = release.clone();
            async move {
                let _permit = permit;
                execute_and_finish_job(core, "drop-wait-job".into(), cancel, async move {
                    release.notified().await;
                    Err(TranscribeError::new(500, "测试任务结束"))
                })
                .await;
            }
        });
        tokio::task::yield_now().await;
        let dropped =
            tokio::time::timeout(std::time::Duration::from_millis(10), wait_for_job(&core, "drop-wait-job")).await;
        assert!(dropped.is_err());
        assert!(core.transcriber.is_busy(), "请求 future 被丢弃后任务仍应持有执行权");
        release.notify_one();

        let job = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::task::yield_now().await;
                let job = core.transcriber.get_job("drop-wait-job").unwrap();
                if job["status"] != "running" {
                    break job;
                }
            }
        })
        .await
        .expect("后台任务应自行结束");
        assert_eq!(job["status"], "failed");
        assert!(!core.transcriber.is_busy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 时间可拨动的 core：返回的时钟以秒为单位，测试直接改写它，不真的等待。
    fn core_with_clock(dir: &Path) -> (Arc<CoreState>, Arc<Mutex<f64>>) {
        let clock = Arc::new(Mutex::new(1_000_000.0));
        let mut core = CoreState::init(dir, crate::Platform::Macos).unwrap();
        let shared = clock.clone();
        core.transcriber.clock = JobClock(Box::new(move || *shared.lock().unwrap()));
        (Arc::new(core), clock)
    }

    fn insert_running_job(core: &CoreState, id: &str, cancel: CancelToken) {
        let now = core.transcriber.job_now();
        core.transcriber.jobs.lock().unwrap().insert(
            id.into(),
            Job {
                status: "running",
                stage: "asr",
                progress: None,
                result: None,
                error: String::new(),
                error_status: 500,
                finished_at: None,
                heartbeat_at: now,
                cancel,
                completion: Arc::new(tokio::sync::Notify::new()),
            },
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn 任务结果保留期_从进入终态时起算() {
        let dir = std::env::temp_dir().join(format!("att-ft-keep-{}", uuid::Uuid::new_v4()));
        let (core, clock) = core_with_clock(&dir);
        type Outcome = Result<Value, TranscribeError>;
        let cases: [(&str, bool, Outcome); 3] = [
            ("done", false, Ok(json!({ "text": "正文" }))),
            ("failed", false, Err(TranscribeError::new(500, "转写失败：上游断开"))),
            ("cancelled", true, Err(TranscribeError::cancelled())),
        ];
        for (status, cancelled, outcome) in cases {
            let cancel = CancelToken::default();
            insert_running_job(&core, status, cancel.clone());
            // 同步等待方在任务运行期间就挂着，结束后必须拿到结果而不是 404
            let waiter = tokio::spawn({
                let core = core.clone();
                async move { wait_for_job(&core, status).await }
            });
            tokio::task::yield_now().await;

            // 实际处理超过 30 分钟：运行中不清理
            *clock.lock().unwrap() += JOB_KEEP_SECONDS + 1.0;
            assert_eq!(core.transcriber.get_job(status).unwrap()["status"], "running");

            if cancelled {
                cancel.cancel();
            }
            execute_and_finish_job(core.clone(), status.into(), cancel, async move { outcome }).await;

            // 刚结束：异步查询、挂着的同步等待、结束后才来的同步等待都读得到
            let job = core.transcriber.get_job(status).expect("刚结束的任务必须可查");
            assert_eq!(job["status"], status);
            for waited in [waiter.await.unwrap(), wait_for_job(&core, status).await] {
                match status {
                    "done" => assert_eq!(waited.unwrap()["text"], "正文"),
                    "failed" => {
                        assert_eq!(job["error"], "转写失败：上游断开");
                        assert_eq!(waited.unwrap_err().message, "转写失败：上游断开");
                    }
                    _ => {
                        assert_eq!(job["error"], crate::stt::TRANSCRIBE_CANCELLED);
                        assert_eq!(waited.unwrap_err().status, 499);
                    }
                }
            }

            // 终态未满 30 分钟仍在，满 30 分钟后清理
            *clock.lock().unwrap() += JOB_KEEP_SECONDS - 1.0;
            assert!(core.transcriber.get_job(status).is_some());
            *clock.lock().unwrap() += 1.0;
            assert_eq!(wait_for_job(&core, status).await.unwrap_err().status, 404);
            assert!(core.transcriber.get_job(status).is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn 任务体panic_状态落为failed() {
        let dir = std::env::temp_dir().join(format!("att-ft-panic-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        let cancel = CancelToken::default();
        core.transcriber.jobs.lock().unwrap().insert(
            "panic-job".into(),
            Job {
                status: "running",
                stage: "asr",
                progress: None,
                result: None,
                error: String::new(),
                error_status: 500,
                finished_at: None,
                heartbeat_at: now_secs(),
                cancel: cancel.clone(),
                completion: Arc::new(tokio::sync::Notify::new()),
            },
        );

        execute_and_finish_job(core.clone(), "panic-job".into(), cancel, async {
            panic!("测试任务 panic");
        })
        .await;
        let job = core.transcriber.get_job("panic-job").unwrap();
        assert_eq!(job["status"], "failed");
        assert_eq!(job["error"], "转写任务异常退出，请重试");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn 取消令牌_等待方被唤醒_run_立即返回取消() {
        let token = CancelToken::default();
        let waiter = tokio::spawn({
            let token = token.clone();
            async move { token.cancelled().await }
        });
        tokio::task::yield_now().await;
        token.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter).await.expect("应被唤醒").unwrap();
        // 已取消时不再让工作跑
        let outcome = token.run(async { Ok::<_, TranscribeError>(1) }).await.unwrap_err();
        assert_eq!(outcome.status, 499);
        // 已取消后再等待立即返回
        tokio::time::timeout(std::time::Duration::from_millis(100), token.cancelled()).await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn 取消任务_状态为cancelled_不写缓存_释放执行权() {
        let dir = std::env::temp_dir().join(format!("att-ft-cancel-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        let request = || TranscribeRequest {
            path: "unused.wav".into(),
            language: "zh".into(),
            want_segments: false,
            engine: "deepseek_asr".into(),
            proofread: false,
            proofread_model_id: None,
            proofread_options: None,
            async_job: true,
        };
        let path = PathBuf::from("unused.wav");
        let job_id =
            start_job(core.clone(), request(), path.clone(), "cancel-hash".into(), 3600.0, "deepseek_asr").unwrap();

        let snapshot = core.transcriber.cancel_job(&job_id).unwrap();
        assert_eq!(snapshot["status"], "running");
        assert_eq!(snapshot["cancel_requested"], true);
        assert!(core.transcriber.cancel_job("nope").is_none());

        let job = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::task::yield_now().await;
                let job = core.transcriber.get_job(&job_id).unwrap();
                if job["status"] != "running" {
                    break job;
                }
            }
        })
        .await
        .expect("取消后任务应退出");
        assert_eq!(job["status"], "cancelled");
        assert_eq!(job["cancel_requested"], false);
        assert!(
            core.transcriber.cache_lookup(&core, "cancel-hash", &cache_bucket(&core, "deepseek_asr", "zh")).is_none(),
            "取消不写缓存"
        );

        // 再次取消已结束的任务：原样返回，不改状态
        assert_eq!(core.transcriber.cancel_job(&job_id).unwrap()["status"], "cancelled");
        // 执行权已释放，可以马上受理下一个
        assert!(start_job(core.clone(), request(), path, "next-hash".into(), 3600.0, "deepseek_asr").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 识别进度_按秒写入任务表() {
        let dir = std::env::temp_dir().join(format!("att-ft-progress-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        core.transcriber.jobs.lock().unwrap().insert(
            "job".into(),
            Job {
                status: "running",
                stage: "asr",
                progress: None,
                result: None,
                error: String::new(),
                error_status: 500,
                finished_at: None,
                heartbeat_at: now_secs(),
                cancel: CancelToken::default(),
                completion: Arc::new(tokio::sync::Notify::new()),
            },
        );
        let progress = || core.transcriber.get_job("job").unwrap()["progress"].clone();
        let (report, total_seconds) = asr_progress_reporter(core.clone(), "job".into(), 600.04);
        report(0.0);
        let initial = progress();
        assert_eq!(initial["stage"], "asr");
        assert_eq!(initial["done_seconds"], 0.0);
        assert_eq!(initial["total_seconds"], 600.0);
        assert!(initial["heartbeat_at"].as_f64().is_some());
        report(0.6);
        assert_eq!(progress()["done_seconds"], 0.0, "不满 1 秒不写");
        report(12.345);
        assert_eq!(progress()["done_seconds"], 12.3);
        report(700.0);
        assert_eq!(progress()["done_seconds"], 600.0, "不超过总时长");
        *total_seconds.lock().unwrap() = 7200.0;
        report(7100.0);
        assert_eq!(progress()["done_seconds"], 7100.0, "解码后可用样本时长覆盖估算值");
        assert_eq!(progress()["total_seconds"], 7200.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 转写结果存入记录集_同一文件同一引擎只建一条() {
        let dir = std::env::temp_dir().join(format!("att-ft-record-{}", uuid::Uuid::new_v4()));
        let core = CoreState::init(&dir, crate::Platform::Macos).unwrap();
        let request = TranscribeRequest {
            path: String::new(),
            language: "zh".into(),
            want_segments: false,
            engine: "whisper".into(),
            proofread: false,
            proofread_model_id: None,
            proofread_options: None,
            async_job: true,
        };
        let path = PathBuf::from("/media/周会 录音.mp4");
        let entry = json!({ "text": "原文", "duration_seconds": 61.5, "engine": "whisper:large-v3", "segments": [] });
        core.transcriber.cache_store(&core, "h1", &cache_bucket(&core, "whisper", "zh"), &entry);

        let first =
            save_record(&core, &request, &path, "h1", "whisper", shape_payload(&entry, false, false, None), false);
        let id = first["record_id"].as_str().unwrap().to_string();
        let record = core.records.get(&id).unwrap();
        assert_eq!(record.source_file.as_deref(), Some("周会 录音.mp4"), "只存文件名，不含目录");
        assert_eq!(record.raw_text.as_deref(), Some("原文"));
        assert_eq!(record.optimized_text, None);
        assert_eq!(record.status, crate::records::RecordStatus::Transcribed);
        assert_eq!(record.duration, 61.5);
        assert!(record.audio_path.is_empty(), "无音频的文本记录");
        assert_eq!(record.engine.as_deref(), Some("whisper"));

        // 缓存命中再转一次：不重复建
        let again =
            save_record(&core, &request, &path, "h1", "whisper", shape_payload(&entry, false, true, None), false);
        assert_eq!(again["record_id"], json!(id));
        assert_eq!(core.records.list(None, 10, 0).len(), 1);

        // 之后开了校对：同一条记录补上校对稿
        let variant = json!({ "text": "校对稿", "windows": 1, "requests": 1, "total_tokens": 18 });
        let proofread = shape_payload(&entry, false, false, Some(&variant));
        save_record(&core, &request, &path, "h1", "whisper", proofread, false);
        let record = core.records.get(&id).unwrap();
        assert_eq!(record.raw_text.as_deref(), Some("原文"));
        assert_eq!(record.optimized_text.as_deref(), Some("校对稿"));
        assert_eq!(record.optimize_tokens, Some(18));
        assert_eq!(record.status, crate::records::RecordStatus::Optimized);
        assert_eq!(core.records.list(None, 10, 0).len(), 1);

        // 缓存变体再次命中只复用结果，不把历史 token 重复记账。
        save_record(&core, &request, &path, "h1", "whisper", shape_payload(&entry, false, true, Some(&variant)), false);
        assert_eq!(core.records.get(&id).unwrap().optimize_tokens, Some(18));

        // 记录被删了：再转时重建
        core.records.delete(&id).unwrap();
        let rebuilt =
            save_record(&core, &request, &path, "h1", "whisper", shape_payload(&entry, false, true, None), false);
        assert_ne!(rebuilt["record_id"], json!(id));
        assert_eq!(core.records.list(None, 10, 0).len(), 1);
        // 换引擎是另一条
        core.transcriber.cache_store(&core, "h1", &cache_bucket(&core, "doubao_asr", "zh"), &entry);
        save_record(&core, &request, &path, "h1", "doubao_asr", shape_payload(&entry, false, false, None), false);
        assert_eq!(core.records.list(None, 10, 0).len(), 2);
        // 豆包网页与官方豆包必须使用独立缓存桶 / 记录，不能相互覆盖
        core.transcriber.cache_store(&core, "h1", &cache_bucket(&core, "doubao_web_asr", "zh"), &entry);
        let web = save_record(
            &core,
            &request,
            &path,
            "h1",
            "doubao_web_asr",
            shape_payload(&entry, false, false, None),
            false,
        );
        assert_eq!(core.records.list(None, 10, 0).len(), 3);
        assert_ne!(web["record_id"], json!(id));
        assert!(core.transcriber.cache_lookup(&core, "h1", &cache_bucket(&core, "doubao_asr", "zh")).is_some());
        assert!(core.transcriber.cache_lookup(&core, "h1", &cache_bucket(&core, "doubao_web_asr", "zh")).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 缓存桶键_换识别语言或本地模型不命中旧桶() {
        let dir = std::env::temp_dir().join(format!("att-ft-bucket-{}", uuid::Uuid::new_v4()));
        let core = CoreState::init(&dir, crate::Platform::Macos).unwrap();
        let entry =
            json!({ "text": "中文原文", "duration_seconds": 3.0, "engine": "whisper:large-v3", "segments": [] });
        let zh = cache_bucket(&core, "whisper", "zh");
        assert_eq!(zh, "whisper|large-v3|zh");
        core.transcriber.cache_store(&core, "h1", &zh, &entry);
        assert!(core.transcriber.cache_lookup(&core, "h1", &zh).is_some());

        // 同一文件改成 language=en：桶键不同，会重新识别
        let en = cache_bucket(&core, "whisper", "en");
        assert_ne!(en, zh);
        assert!(core.transcriber.cache_lookup(&core, "h1", &en).is_none());

        // 换 whisper_model：同样不命中
        core.update_settings(|settings| settings.whisper_model = "small".into()).unwrap();
        let small = cache_bucket(&core, "whisper", "zh");
        assert_eq!(small, "whisper|small|zh");
        assert!(core.transcriber.cache_lookup(&core, "h1", &small).is_none());

        // 忽略语言参数的引擎（Qwen3-ASR）按 auto 分桶，换语言仍命中；换 qwen_asr_model 不命中
        let qwen = cache_bucket(&core, "qwen_asr", "zh");
        assert_eq!(qwen, cache_bucket(&core, "qwen_asr", "en"));
        core.update_settings(|settings| settings.qwen_asr_model = "Qwen/Qwen3-ASR-0.6B".into()).unwrap();
        assert_ne!(qwen, cache_bucket(&core, "qwen_asr", "zh"));

        // 旧版只按引擎名分桶的缓存：读得进来，但不会被新键命中
        core.transcriber.cache_store(&core, "h2", "whisper", &entry);
        assert!(core.transcriber.cache_lookup(&core, "h2", &cache_bucket(&core, "whisper", "zh")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 校对变体超出上限时淘汰最早写入的() {
        let dir = std::env::temp_dir().join(format!("att-ft-variants-{}", uuid::Uuid::new_v4()));
        let core = CoreState::init(&dir, crate::Platform::Macos).unwrap();
        let bucket = cache_bucket(&core, "whisper", "zh");
        core.transcriber.cache_store(&core, "h1", &bucket, &json!({ "text": "原文", "segments": [] }));
        let result = |label: &str| proofread::ProofreadResult {
            applied: true,
            text: format!("校对稿 {label}"),
            segments: Vec::new(),
            model_id: Some(label.to_string()),
            model_label: label.to_string(),
            windows: 1,
            requests: 1,
            total_tokens: 1,
            fallback_batches: Vec::new(),
            error: String::new(),
            reason: String::new(),
        };
        // 写入顺序与键的字典序相反：最早写入的 "z9" 字典序最大，最后写入的 "a0" 字典序最小
        let ids: Vec<String> =
            (0..=PROOFREAD_VARIANTS_PER_ENGINE).rev().map(|i| format!("{}{i}", (b'a' + i as u8) as char)).collect();
        for id in &ids {
            core.transcriber.store_proofread_variant(&core, "h1", &bucket, Some(id), &result(id));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let cached = core.transcriber.cache_lookup(&core, "h1", &bucket).unwrap();
        let variants = cached["proofread"].as_object().unwrap();
        assert_eq!(variants.len(), PROOFREAD_VARIANTS_PER_ENGINE);
        assert!(!variants.contains_key(&variant_key(Some(&ids[0]))), "淘汰的是最早写入的那个");
        for id in &ids[1..] {
            assert!(variants.contains_key(&variant_key(Some(id))), "{id} 不应被淘汰");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn 校对部分窗口失败_不写缓存变体_再次请求重新调用_llm() {
        use crate::llm::store::{ModelItemCreate, ProfileCreate};
        use crate::llm::testing::{stub_routes, StubRoute};
        use std::collections::BTreeMap;

        let good = StubRoute::json(
            "POST /v1/chat/completions",
            200,
            r#"{"choices":[{"message":{"content":"{\"0\":\"甲乙丙丁。\"}"},"finish_reason":"stop"}],"usage":{"total_tokens":7}}"#,
        )
        .when_body("甲乙丙丁");
        // 第二窗每次都回非 JSON：验证耗尽后保留原文
        let bad = StubRoute::json(
            "POST /v1/chat/completions",
            200,
            r#"{"choices":[{"message":{"content":"抱歉，我无法处理"},"finish_reason":"stop"}],"usage":{"total_tokens":3}}"#,
        )
        .when_body("戊己庚辛");
        let (base, mut requests) = stub_routes(vec![good, bad]).await;
        let dir = std::env::temp_dir().join(format!("att-ft-partial-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Macos).unwrap());
        let profile = core
            .llm
            .create_profile(ProfileCreate {
                provider: "custom".into(),
                name: "校对桩".into(),
                api_key: "sk-stub-key-0001".into(),
                api_base: Some(format!("{base}/v1")),
                extra_headers: BTreeMap::new(),
                extra_query: BTreeMap::new(),
            })
            .unwrap();
        core.llm
            .create_models(vec![ModelItemCreate {
                profile_id: profile.id,
                model: "m".into(),
                display_name: String::new(),
                params: None,
                set_default: true,
            }])
            .unwrap();

        let request = TranscribeRequest {
            path: "unused.wav".into(),
            language: "zh".into(),
            want_segments: false,
            engine: "whisper".into(),
            proofread: true,
            proofread_model_id: None,
            proofread_options: Some(json!({ "batch_segments": 1, "context_chars": 0 })),
            async_job: true,
        };
        let bucket = cache_bucket(&core, "whisper", "zh");
        // ASR 结果已在缓存里：只跑校对阶段
        core.transcriber.cache_store(
            &core,
            "h1",
            &bucket,
            &json!({
                "text": "甲乙丙丁。 戊己庚辛。",
                "duration_seconds": 4.0,
                "engine": "whisper:large-v3",
                "segments": [
                    { "start": 0.0, "end": 2.0, "text": "甲乙丙丁。" },
                    { "start": 2.0, "end": 4.0, "text": "戊己庚辛。" },
                ],
            }),
        );
        let path = PathBuf::from("unused.wav");
        let cancel = CancelToken::default();
        let drain = |requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>| {
            let mut count = 0;
            while requests.try_recv().is_ok() {
                count += 1;
            }
            count
        };

        let first = execute_job(&core, "job-1", &request, &path, "h1", 4.0, "whisper", &cancel).await.unwrap();
        assert_eq!(first["proofread"]["applied"], true);
        assert_eq!(first["proofread"]["partial"], true, "meta 标明部分窗口保留了原文");
        assert_eq!(first["proofread"]["fallback_batches"], json!([1]));
        let cached = core.transcriber.cache_lookup(&core, "h1", &bucket).unwrap();
        assert!(cached.get("proofread").is_none(), "部分失败的校对结果不能写进缓存变体");
        assert!(drain(&mut requests) > 0);

        let second = execute_job(&core, "job-2", &request, &path, "h1", 4.0, "whisper", &cancel).await.unwrap();
        assert_eq!(second["proofread"]["partial"], true);
        assert!(drain(&mut requests) > 0, "再次请求要重新调用 LLM");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 路径与扩展名校验() {
        let dir = std::env::temp_dir().join(format!("att-ft-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(validate_path("").unwrap_err().status, 404);
        assert_eq!(validate_path("relative.mp3").unwrap_err().status, 404);
        let text = dir.join("a.txt");
        std::fs::write(&text, b"x").unwrap();
        assert_eq!(validate_path(text.to_str().unwrap()).unwrap_err().status, 415);
        let audio = dir.join("a.MP3");
        std::fs::write(&audio, b"x").unwrap();
        // 数据面只认令牌：任意可读的音频文件都通过路径校验，不再要求界面登记
        let resolved = validate_path(audio.to_str().unwrap()).expect("任意可读音频都应通过路径校验");
        assert_eq!(resolved, std::fs::canonicalize(&audio).map(crate::state::tidy).unwrap());
        assert!(validate_path(&format!("\"{}\"", audio.display())).is_ok());
        let missing = dir.join("missing.mp3");
        assert_eq!(validate_path(missing.to_str().unwrap()).unwrap_err().status, 404);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 路径校验_canonicalize_消掉相对段() {
        let dir = std::env::temp_dir().join(format!("att-ft-canon-{}", uuid::Uuid::new_v4()));
        let media_dir = dir.join("media");
        std::fs::create_dir_all(&media_dir).unwrap();
        let audio = media_dir.join("a.mp3");
        std::fs::write(&audio, b"x").unwrap();

        let canonical = std::fs::canonicalize(&audio).map(crate::state::tidy).unwrap();
        // 带 `..` 的原始路径 canonicalize 后应得到同一个文件
        let indirect = media_dir.join("..").join("media").join("a.mp3");
        assert_eq!(validate_path(indirect.to_str().unwrap()).unwrap(), canonical);

        // 目录外的文件同样可转写（授权在令牌，不在目录）
        let outside = dir.join("outside.mp3");
        std::fs::write(&outside, b"x").unwrap();
        assert!(validate_path(outside.to_str().unwrap()).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 引擎解析_本地模型缺失只回一句结论() {
        let dir = std::env::temp_dir().join(format!("att-ft-engine-{}", uuid::Uuid::new_v4()));
        let core = CoreState::init(&dir, crate::Platform::Macos).unwrap();
        #[cfg(feature = "local-engines")]
        for (engine, summary) in [
            ("whisper", att_whisper::MODEL_MISSING),
            ("qwen_asr", att_qwen::MODEL_MISSING),
            ("sense_voice", att_qwen::SENSE_VOICE_MODEL_MISSING),
        ] {
            let error = resolve_engine(&core, engine).unwrap_err();
            assert_eq!(error.status, 409);
            assert!(error.message.starts_with(summary), "{}", error.message);
            assert!(!error.message.contains('\n'), "不带多行详情：{}", error.message);
            assert!(error.message.chars().count() < 60, "{}", error.message);
        }
        #[cfg(not(feature = "local-engines"))]
        for engine in ["whisper", "qwen_asr", "sense_voice"] {
            let error = resolve_engine(&core, engine).unwrap_err();
            assert_eq!(error.status, 409);
            assert!(error.message.contains(crate::stt::local::LOCAL_ENGINES_DISABLED), "{}", error.message);
        }
        assert_eq!(resolve_engine(&core, "doubao_asr").unwrap_err().status, 409, "新数据目录没有豆包凭据");
        assert_eq!(resolve_engine(&core, "doubao_web_asr").unwrap(), "doubao_web_asr", "豆包网页无需凭据");
        assert_eq!(resolve_engine(&core, "chatgpt_asr").unwrap_err().status, 422, "文件转写不支持 ChatGPT 听写");
        assert_eq!(resolve_engine(&core, "deepseek_asr").unwrap_err().status, 409, "新数据目录没有 DeepSeek 凭据");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 引擎解析_auto_先回落豆包网页_配置_deepseek_后优先_deepseek() {
        let dir = std::env::temp_dir().join(format!("att-ft-auto-{}", uuid::Uuid::new_v4()));
        let core = CoreState::init(&dir, crate::Platform::Macos).unwrap();

        // 没有本地模型，也没有豆包 / DeepSeek 凭据：最后回落到无需凭据的豆包网页
        assert_eq!(resolve_engine(&core, "auto").unwrap(), "doubao_web_asr");
        assert_eq!(resolve_engine(&core, "").unwrap(), "doubao_web_asr");

        // 只配置 DeepSeek：auto 与省略 engine 都回落到它
        core.apply_settings_update(&json!({ "deepseek_asr_api_key": "sk-test" })).unwrap();
        assert_eq!(resolve_engine(&core, "auto").unwrap(), "deepseek_asr");
        assert_eq!(resolve_engine(&core, "").unwrap(), "deepseek_asr");
        assert_eq!(resolve_engine(&core, "deepseek_asr").unwrap(), "deepseek_asr");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "需要本机运行微信输入法、ffmpeg 与 ATT_TEST_WAV"]
    async fn 真机_微信输入法_文件转写全链路() {
        let path = std::env::var("ATT_TEST_WAV").expect("请设置 ATT_TEST_WAV");
        let dir = std::env::temp_dir().join(format!("att-ft-wetype-{}", uuid::Uuid::new_v4()));
        let core = Arc::new(CoreState::init(&dir, crate::Platform::Windows).unwrap());
        let request = TranscribeRequest {
            path,
            language: "zh".into(),
            want_segments: false,
            engine: "wetype_asr".into(),
            proofread: false,
            proofread_model_id: None,
            proofread_options: None,
            async_job: false,
        };
        let outcome = handle(core.clone(), request).await.unwrap();
        let Outcome::Result(payload) = outcome else { panic!("短音频应同步返回") };
        assert_eq!(payload["engine"], json!("wetype_asr"));
        assert!(!payload["text"].as_str().unwrap_or_default().trim().is_empty());
        let id = payload["record_id"].as_str().expect("应写入记录集");
        let record = core.records.get(id).unwrap();
        assert_eq!(record.engine.as_deref(), Some("wetype_asr"));
        assert_eq!(record.language.as_deref(), Some("auto"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

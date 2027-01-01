//! 录音 Actor 串行处理热键、界面命令和后台会话结果。采集、补发与落盘共用同一份采样。
//!
//! - 按住录音延迟处理松开，吸收修饰键闪断。收尾期间接着录时，按录音顺序合并各截结果。
//! - 豆包语音按连续定稿分句的时间戳补发音频。识别不完整时保留警告，不自动输出或改写选区。
//! - 自动输出以录音开始时的窗口为目标。新录音接管后，上一段优化只更新记录。
//! - 选区改写共用优化流程，语音指令与选区原文分开提交。

use crate::captured_audio::{capture_channel, CapturedAudio, Pcm};
use crate::desktop::FocusTarget;
use crate::translate::assistant::{self, capture_rewrite, Target as RewriteTarget};
use crate::typing::StreamTyping;
use att_core::llm::cleaning;
use att_core::llm::optimizer::{self, OptimizeEvent, OptimizeOutcome};
use att_core::records::{Record, RecordStatus};
use att_core::settings::hotkey::{HotkeyAction, ModSet};
use att_core::state::CoreState;
use att_core::stt::{self, deepseek, doubao, doubao_web, qwen4};
use att_hotkey::listener::CancelBinding;
use att_hotkey::KeyPhase;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, oneshot, watch};

/// 低于该时长视为误触，不建记录。
const MIN_DURATION_SECONDS: f64 = 0.3;
/// 识别结果为空时，超过该时长的录音仍保存成失败记录，便于换引擎重新识别。
const EMPTY_TRANSCRIPT_RECORD_SECONDS: f64 = 3.0;
/// 累计这么久的音频高于静音阈值才算「说过话」：按键的咔哒声、麦克风上电的爆音只有一两块（20ms/块），
/// 单块过阈值就算的话，敲一下热键也会被当成说话、进入「轉」。
const HEARD_MIN_VOICED: Duration = Duration::from_millis(100);
const SAMPLE_RATE: f64 = 16_000.0;
/// 音量事件节流（≈25Hz，足够驱动波形条）。
const LEVEL_EMIT_INTERVAL: Duration = Duration::from_millis(40);
/// 按住模式的松开缓冲：松开后继续收音这么久，期间重新按下就当没松开、继续本段录音。
/// 实测按住 ⌘⌥ 时系统偶尔报告 ⌘ 抬起约 200ms 又按回（⌥ 一直按着），立即停止的话一句话被截成两段。
/// 代价是正常松开后晚这么久才开始收尾（多收一小段尾音，不影响识别）。
const HOLD_RELEASE_GRACE: Duration = Duration::from_millis(250);
/// 识别出了字、录音里却几乎没有人声时的提示（悬浮窗「敗」旁与主窗口共用）。
const NO_VOICE_MESSAGE: &str = "没有听到声音，检查麦克风";
/// 同上情况在记录里的标记：写进 error 字段（记录格式不变，旧数据照常可读）。
const NO_VOICE_NOTE: &str = "没有听到人声，识别结果未优化、未输入";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Connecting,
    Recording,
    Finalizing,
    /// 转写已落库，LLM 自动优化进行中
    Optimizing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 真流式：边录边推，实时出字
    Streaming,
    /// 单段：录完整段后一次性识别
    Batch,
    /// 多段：静音切段，每段录完即送识别，实时拼接（整场仍落一条记录、一个音频）
    Multi,
}

impl Mode {
    fn as_str(&self) -> &'static str {
        match self {
            Mode::Streaming => "streaming",
            Mode::Batch => "single",
            Mode::Multi => "multi",
        }
    }
}

/// 录音会话内部 Esc 取消绑定当前应允许的修饰键；`None` 表示回到 Idle、绑定停用。
fn cancel_binding_modifiers(phase: Phase, held_modifiers: ModSet) -> Option<ModSet> {
    match phase {
        Phase::Idle => None,
        // 收尾（按住录音松开后经过松开缓冲才进来，修饰键已经全松开）与之后的优化都不再按着录音快捷键：
        // Esc 用无修饰键绑定，单按 Esc 就能取消，也不会吞掉带修饰键的系统快捷键。
        Phase::Finalizing | Phase::Optimizing => Some(ModSet::default()),
        Phase::Connecting | Phase::Recording => Some(held_modifiers),
    }
}

/// 录音启动失败后回到的相位：已有优化仍在进行时不能吞掉它的后续输出。
fn start_failure_phase(has_optimization: bool) -> Phase {
    if has_optimization {
        Phase::Optimizing
    } else {
        Phase::Idle
    }
}

/// 从独立计数器分配下一个非零会话号。
fn next_session_id(counter: &mut u64) -> u64 {
    *counter += 1;
    *counter
}

/// 识别为空是否要保存失败记录：短录音仍按误触/空操作处理。
fn should_record_empty_transcript(duration: f64) -> bool {
    duration > EMPTY_TRANSCRIPT_RECORD_SECONDS
}

/// 批量识别的请求形态：决定收尾预算怎么算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchPlan {
    /// 一次请求识别整段（ChatGPT 听写 / 豆包批量）。
    Single,
    /// DeepSeek：超过 115 秒按块串行请求，每块各受一次单块超时约束。
    DeepSeek { chunks: usize },
    /// 豆包网页：音频按实时速率推送，长录音再按 13 分钟游客会话分段。
    DoubaoWeb { sessions: usize },
}

/// 多段模式的预算参数：每个在途任务的最长运行时间，以及配置错误的兜底下限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MultiDrainPolicy {
    segment_timeout: Duration,
    fallback: Duration,
}

impl MultiDrainPolicy {
    fn for_engine(engine: &stt::Engine, fallback: Duration) -> Self {
        let segment_timeout = match engine {
            // 单段的 FINISH_TIMEOUT 会再按音频时长加时；分段最长 10 秒，这里覆盖建连、推流和末包。
            stt::Engine::Doubao(_) => {
                doubao::CONNECT_TIMEOUT
                    + doubao::FINISH_TIMEOUT
                    + Duration::from_secs_f64(att_core::audio::MAX_SEGMENT_SECONDS / 2.0)
                    + WATCHDOG_SLACK
            }
            stt::Engine::Qwen4(_) => {
                qwen4::CONNECT_TIMEOUT
                    + qwen4::FINISH_TIMEOUT
                    + Duration::from_secs_f64(att_core::audio::MAX_SEGMENT_SECONDS / 2.0)
                    + WATCHDOG_SLACK
            }
            stt::Engine::ChatGpt(config) => config.timeout,
            stt::Engine::DoubaoWeb(config) => {
                doubao_web::estimated_timeout(config, Duration::from_secs_f64(att_core::audio::MAX_SEGMENT_SECONDS))
                    + WATCHDOG_SLACK
            }
            stt::Engine::DoubaoIme(config) => config.timeout,
            // DeepSeek 在单个 10 秒分段内仍会按暂时性错误重试三次。
            stt::Engine::DeepSeek(config) => {
                config.timeout.saturating_mul(deepseek::MAX_ATTEMPTS_PER_CHUNK as u32) + Duration::from_secs(3)
            }
            #[cfg(windows)]
            stt::Engine::WeType(config) => config.timeout,
            // 本地推理没有上游请求超时；由运行时可配置值统一限制单段，避免模型卡死拖住整场录音。
            stt::Engine::Local(_) => fallback,
        };
        Self { segment_timeout: segment_timeout.max(Duration::from_secs(1)), fallback }
    }

    fn budget(self, pending_segments: usize) -> Duration {
        let rounds = pending_segments.div_ceil(MULTI_TRANSCRIBE_CONCURRENCY);
        let derived = self
            .segment_timeout
            .saturating_mul(u32::try_from(rounds).unwrap_or(u32::MAX))
            .saturating_add(MULTI_DRAIN_SCHEDULING_SLACK);
        derived.max(self.fallback)
    }
}

/// 解析多段收尾兜底：默认 120 秒，允许通过环境变量提高到最多 7 天；非法值继续使用默认值。
fn parse_multi_drain_fallback(value: Option<&str>) -> Duration {
    let seconds = value.and_then(|value| value.trim().parse::<u64>().ok()).filter(|seconds| *seconds > 0);
    seconds.map(|seconds| Duration::from_secs(seconds.min(7 * 24 * 60 * 60))).unwrap_or(MULTI_DRAIN_DEFAULT_FALLBACK)
}

fn multi_drain_fallback_timeout() -> Duration {
    parse_multi_drain_fallback(std::env::var("ATT_MULTI_DRAIN_FALLBACK_SECONDS").ok().as_deref())
}

/// 多段切段每次喂给切段器的采样数：20ms，与采集线程的出块节奏一致。
const SEGMENT_FEED_SAMPLES: usize = 320;
/// 多段模式同时在途的识别请求上限：长录音分段很多时，避免瞬间打满在线接口或争抢本地推理锁。
const MULTI_TRANSCRIBE_CONCURRENCY: usize = 2;
/// 多段收尾的默认保底时间。实际等待会按剩余段数、并发上限和单段超时继续放大；
/// 可用 `ATT_MULTI_DRAIN_FALLBACK_SECONDS` 覆盖。
const MULTI_DRAIN_DEFAULT_FALLBACK: Duration = Duration::from_secs(120);
/// 多段收尾调度的少量余量，确保最后一批正好在单段超时边界返回时仍有提交结果的窗口。
const MULTI_DRAIN_SCHEDULING_SLACK: Duration = Duration::from_secs(1);
/// 收尾看门狗在各引擎自身超时之外再留的余量：正常情况下永远轮不到它，只兜「卡死」。
const WATCHDOG_SLACK: Duration = Duration::from_secs(15);
/// 看门狗取消会话后再等这么久；会话任务仍无回应（卡死 / 已崩溃）就不再等它，直接收尾。
const WATCHDOG_GRACE: Duration = Duration::from_secs(3);

/// 会话任务的最终产出。
struct SessionOutcome {
    samples: Pcm,
    text: String,
    /// 识别失败原因（有部分文本时为降级成功）
    error: Option<String>,
    cancelled: bool,
}

/// 面板上的麦克风沿用当前会话，快捷键则并行保存按下时的目标和选区。
enum AssistantVoice {
    Panel,
    Shortcut(tokio::task::JoinHandle<Result<assistant::Target, String>>),
}

enum VoiceControl {
    Start,
    Stop,
    Cancel,
}

enum Cmd {
    Voice(VoiceControl, oneshot::Sender<Result<(), String>>),
    Start,
    Stop,
    Cancel,
    Hotkey(HotkeyAction, KeyPhase),
    /// 取词可能要等用户复制，不能阻塞录音 Actor。
    SelectionReady(u64, u64, Box<Result<Option<RewriteTarget>, String>>),
    /// 流式会话建连成功
    Connected(u64),
    /// 录音途中识别失败：立即停采集进入收尾（已收文本兜底建记录）
    Failed(u64),
    Done(u64, SessionOutcome),
    /// 自动优化结束（会话 id, 记录 id, 结果, 流式输入会话）
    Optimized(u64, String, OptimizeOutcome, Option<StreamTyping>),
    /// 收尾看门狗到点（会话 id, 是否为宽限后的强制收尾）
    FinalizeTimeout(u64, bool),
    /// 按住模式的松开缓冲到点（会话 id, 缓冲序号）：期间没重新按下才真正收尾
    ReleaseGrace(u64, u64),
    /// 豆包预热连接没了（预热序号, 握手后活了多久；建连失败为 0）：断开 / 无响应 / 建连失败
    WarmEnded(u64, Duration),
    /// 预热巡检：该有预热连接而没有时建一条，设置变了就关掉
    WarmTick,
}

/// 预热连接的交接：按下时会话任务从这里拿到握好手的连接（或建连失败的原因）。
type WarmReceiver = oneshot::Receiver<Result<doubao::DoubaoSession, doubao::SttError>>;
type WarmSender = oneshot::Sender<Result<doubao::DoubaoSession, doubao::SttError>>;

/// 豆包预热槽（只在 Actor 里读写）。连接本身由 [`keep_warm`] 任务拿着保活，这里只留认领它的口子。
struct WarmSlot {
    generation: u64,
    /// 握手时的参数：按下时参数变了就不能用
    key: doubao::WarmKey,
    /// 认领：把交接通道发给保活任务，它握好手就把连接送过去；这个口子被丢掉时保活任务关掉连接
    claim: oneshot::Sender<WarmSender>,
}

/// 预热巡检间隔：启动后第一条预热连接、改设置后的跟进、建连失败后的重试都靠它。
const WARM_TICK: Duration = Duration::from_secs(15);
/// 启动后多久做第一次巡检（避开启动高峰）。
const WARM_FIRST_TICK: Duration = Duration::from_secs(3);
/// 预热连接活过这么久才算「建成过」：之后断开立刻重建；没活到就断的按失败退避，免得对着坏网络反复握手。
const WARM_HEALTHY: Duration = Duration::from_secs(30);
/// 预热连续失败时的最长重试间隔。
const WARM_RETRY_MAX: Duration = Duration::from_secs(300);
/// 复用预热连接发出识别请求后，等服务端回执的上限（正常约 0.35 秒）；超过就当死连接、改为新建。
const WARM_ACK_TIMEOUT: Duration = Duration::from_millis(1500);
/// 等回执期间的轮询间隔（音频已经停了、没有别的事件唤醒循环时用）。
const WARM_ACK_POLL: Duration = Duration::from_millis(50);

/// 预热第 `failures` 次连续失败后隔多久再试：15s、30s、60s… 封顶 [`WARM_RETRY_MAX`]。
fn warm_backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(8);
    (WARM_TICK * 2u32.pow(doublings)).min(WARM_RETRY_MAX)
}

/// 预热连接的保活任务：握手 → 定时心跳 → 被认领时交出去。返回握手后活了多久；
/// `None` 表示连接已交出或槽已被丢弃（Actor 自己知道，不用回报）。
async fn keep_warm(config: doubao::DoubaoConfig, mut claim: oneshot::Receiver<WarmSender>) -> Option<Duration> {
    let started = Instant::now();
    let mut session = match doubao::DoubaoSession::open(&config).await {
        Ok(session) => session,
        Err(error) => {
            tracing::info!("豆包预热建连失败，按下时照常新建：{error}");
            // 已经有人在等这条连接：把失败告诉它，让它马上新建
            if let Ok(reply) = claim.try_recv() {
                let _ = reply.send(Err(error));
            }
            return Some(Duration::ZERO);
        }
    };
    tracing::info!(connect_id = %session.connect_id, "豆包预热连接已建好（{:?}）", started.elapsed());
    let mut heartbeat = tokio::time::interval(doubao::WARM_PING_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let reason = loop {
        tokio::select! {
            biased;
            claimed = &mut claim => {
                match claimed {
                    Ok(reply) => {
                        if let Err(Ok(session)) = reply.send(Ok(session)) {
                            // 会话任务已经不在了（刚按下就取消）
                            session.cancel().await;
                        }
                    }
                    Err(_) => {
                        tracing::debug!(connect_id = %session.connect_id, "豆包预热连接关闭（不再需要）");
                        session.cancel().await;
                    }
                }
                return None;
            }
            _ = session.wait_closed() => break "服务端断开".to_string(),
            _ = heartbeat.tick() => {
                if session.opened_at.elapsed() >= doubao::WARM_MAX_AGE {
                    break "到龄换新".to_string();
                }
                let idle = session.idle_for();
                if idle >= doubao::WARM_STALE {
                    break format!("{}s 没有任何来帧", idle.as_secs());
                }
                if let Err(error) = session.ping().await {
                    break error.to_string();
                }
            }
        }
    };
    let lived = session.opened_at.elapsed();
    tracing::info!(connect_id = %session.connect_id, "豆包预热连接结束（{reason}，已待命 {lived:?}）");
    session.cancel().await;
    Some(lived)
}

/// 一次优化从哪来：决定提示词、结果要不要强制输出、收尾文案。
#[derive(PartialEq)]
enum OptimizeSource {
    /// 录音转写后的自动优化（默认预设，输出跟随「自动复制并粘贴」）
    Recording,
    /// 快捷键优化选中文本（「选中文本优化」预设，总是输回原处替换选区）
    Selection(RewriteTarget),
    /// 语音指令改写选中文本（固定模板，总是输回原处替换选区）
    VoiceRewriteSelection { instruction: String, selection: RewriteTarget },
}

impl OptimizeSource {
    fn as_str(&self) -> &'static str {
        match self {
            OptimizeSource::Recording => "recording",
            OptimizeSource::Selection(_) => "selection",
            OptimizeSource::VoiceRewriteSelection { .. } => "voice_selection",
        }
    }

    /// 结果是否总是替换原选区（不看自动粘贴开关）。
    fn replaces_selection(&self) -> bool {
        matches!(self, OptimizeSource::Selection(_) | OptimizeSource::VoiceRewriteSelection { .. })
    }

    fn stream_input(&self, auto_copy: bool) -> bool {
        auto_copy && !self.replaces_selection()
    }
}

/// 进行中的自动优化（转写记录已落库）。
struct PendingOptimization {
    session_id: u64,
    mode: Mode,
    source: OptimizeSource,
    /// 开始录音时的前台窗口；优化输出只在它仍是前台时打进输入框
    focus_target: Option<FocusTarget>,
    record_id: String,
    raw_text: String,
    /// 已被新一段录音取代：结果只入库、不粘贴、不再驱动界面
    detached: Arc<AtomicBool>,
    /// 置位后流式输入立即停手（取消优化 / 被新录音取代）
    typing_halt: Arc<AtomicBool>,
}

struct Active {
    id: u64,
    mode: Mode,
    capture: Option<att_audio::CaptureHandle>,
    cancel: Option<oneshot::Sender<()>>,
    /// 本次录音由我们静音了系统输出，结束时需要恢复
    muted_by_us: bool,
    /// 听到过说话（电平高于静音阈值，或流式已出字）；松开时据此决定要不要进入转写
    heard: Arc<AtomicBool>,
    /// 仍在录音：松开 / 取消后置否。识别结果会在松开后继续到达（豆包末包、多段的尾段），
    /// 那时悬浮窗已进入「轉」，中间结果不能再把它推回「聽」
    live: Arc<AtomicBool>,
    /// 松开时判定为误触或整场没说话：会话任务被直接取消，按这里的原因安静结束（不进「轉」）
    quiet_end: Option<&'static str>,
    /// 收尾看门狗已触发：会话任务被强制取消，按「识别超时」收尾并保留已识别内容
    timed_out: bool,
    /// 用户点了取消：看门狗强制收尾时仍按取消处理（丢弃），不算识别超时
    user_cancelled: bool,
    /// 多段任务关闭音频后回报的实际收尾预算；看门狗据此与 `multi_task` 使用同一个截止时间
    multi_drain_budget: Option<watch::Receiver<Option<Duration>>>,
    /// 多段任务迟迟没有回报预算时的兜底，同时用于推导本地推理的单段上限
    multi_drain_policy: Option<MultiDrainPolicy>,
    /// 按住模式已松开、正处在松开缓冲里：(缓冲序号, 松开时刻)。重新按下时清掉，到点仍在才收尾
    pending_release: Option<(u64, Instant)>,
    /// 由「按住录音」键开始：只有这种会话在松开时收尾；点按录音 / 界面按钮开始的会话不理会松开
    held: bool,
    /// 本次录音是「语音改写选中文本」且已复制到的选中文字；转写完成后走固定模板
    voice_rewrite_selection: Option<RewriteTarget>,
    started: Instant,
    /// 停止录音的时刻（按住模式取真实松开那一刻）：记录里的「处理耗时」从这里算起，不含录音本身
    stopped_at: Option<Instant>,
    /// 本次用的识别引擎与语言（落库写进记录）
    asr: AsrInfo,
    /// 与会话任务共用的采集缓冲；会话任务无回应时看门狗据此保住录音。
    captured: CapturedAudio,
    /// 开始录音时的前台窗口：结果输出前核对，避免焦点切换后打进别的输入框
    focus_target: Option<FocusTarget>,
    /// 本地引擎录音会话持有的模型使用闸门，防止录音途中模型被删除。
    _model_gate: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
    /// 前面还在识别的几截（收尾中又按下录音键，见 [`EarlierPart`]），按先后排
    earlier: Vec<EarlierPart>,
    /// 本截已识别完、在等前面几截：凑齐后一起收尾
    outcome: Option<SessionOutcome>,
    live_text: Arc<LiveText>,
}

/// 收尾中又按下录音键时，前面那一截：仍在后台识别，和接着录的这截按先后拼成一段再落库、输出。
///
/// 收尾只有零点几秒，这时又按下多半是同一句话没说完（修饰键被系统误报抬起、手滑松了一下）。
/// 忽略这次按下会让用户按着键说的话全部白说；另开一段则会把前一段的输出转入后台、进不了输入框。
struct EarlierPart {
    id: u64,
    outcome: Option<SessionOutcome>,
    /// 这一截的文字：先是松开时屏上的识别稿，识别完换成定稿
    text: String,
    cancel: Option<oneshot::Sender<()>>,
    timed_out: bool,
    captured: CapturedAudio,
    _model_gate: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
}

/// 录音中实时显示的文字：接着录时，前面几截的文字垫在本截前面。
#[derive(Default)]
struct LiveText {
    /// (前面几截, 本截)
    parts: Mutex<(String, String)>,
}

impl LiveText {
    fn after(before: String) -> Self {
        Self { parts: Mutex::new((before, String::new())) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (String, String)> {
        self.parts.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn set_before(&self, before: String) {
        self.lock().0 = before;
    }

    /// 更新本截的文字，返回要显示的整段。
    fn show(&self, current: &str) -> String {
        let mut parts = self.lock();
        parts.1 = current.to_string();
        stt::join_text(&parts.0, &parts.1)
    }

    fn current(&self) -> String {
        self.lock().1.clone()
    }
}

/// 几截录音的结果按先后拼成一段；被取消的（误触、没说话）不计入。
fn merge_outcomes(parts: impl IntoIterator<Item = SessionOutcome>) -> SessionOutcome {
    let mut merged = SessionOutcome { samples: Pcm::default(), text: String::new(), error: None, cancelled: false };
    let mut errors: Vec<String> = Vec::new();
    for part in parts.into_iter().filter(|part| !part.cancelled) {
        merged.samples.append(part.samples);
        merged.text = stt::join_text(&merged.text, part.text.trim());
        errors.extend(part.error.filter(|error| !errors.contains(error)));
    }
    merged.error = (!errors.is_empty()).then(|| errors.join("；"));
    merged
}

/// 收尾中的会话能不能接着录。微信输入法同时只能有一场流式会话，前一截没完就开不了下一截。
fn can_continue(active: &Active) -> bool {
    active.voice_rewrite_selection.is_none() && !(active.mode == Mode::Streaming && active.asr.provider == "wetype_asr")
}

/// 收尾中的会话没有任何要保留的内容（已取消，或只是一次误触、没说话）：再按下等于全新的录音。
fn continued_from_nothing(active: &Active) -> bool {
    active.user_cancelled || (active.quiet_end.is_some() && active.earlier.is_empty())
}

/// 接着录时垫在前面的文字：前面几截 + 刚松开的这截屏上的识别稿。
fn continued_text(active: &Active) -> String {
    let before = earlier_text(&active.earlier);
    if active.quiet_end.is_some() {
        return before;
    }
    stt::join_text(&before, active.live_text.current().trim())
}

/// 收尾中的会话变成「前面几截」。已取消的整段都不要；误触、没说话的那截不用等它、也不计入。
fn into_earlier_parts(mut active: Active) -> Vec<EarlierPart> {
    if active.user_cancelled {
        return Vec::new();
    }
    let mut parts = std::mem::take(&mut active.earlier);
    if active.quiet_end.is_none() {
        parts.push(EarlierPart {
            id: active.id,
            outcome: active.outcome.map(|outcome| settle_timeout(outcome, active.timed_out)),
            text: active.live_text.current(),
            cancel: active.cancel,
            timed_out: active.timed_out,
            captured: active.captured,
            _model_gate: active._model_gate,
        });
    }
    parts
}

fn earlier_text(earlier: &[EarlierPart]) -> String {
    earlier.iter().fold(String::new(), |text, part| stt::join_text(&text, part.text.trim()))
}

/// 看门狗取消的不算用户取消：带回来的音频与文字照常保存，原因记为超时。
fn settle_timeout(mut outcome: SessionOutcome, timed_out: bool) -> SessionOutcome {
    if outcome.cancelled && timed_out {
        outcome.cancelled = false;
        outcome.error = Some("识别超时，未等到识别结果".to_string());
    }
    outcome
}

/// 识别引擎与语言：写进记录，换引擎重试、排查识别质量时对照。
#[derive(Debug, Clone)]
struct AsrInfo {
    /// provider 标识（与设置 `asr_provider` 取值一致）
    provider: &'static str,
    label: &'static str,
    language: String,
}

/// 录音热键在当前相位下该做什么（纯逻辑，见 [`record_hotkey_step`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordHotkeyStep {
    /// 开始新录音；`held` = 由按住录音键开始（松开时收尾）
    Start {
        held: bool,
    },
    /// 按住键按下：在松开缓冲里就接着录，否则当普通按下（开始 / 录音中的自动重复被吞）
    ResumeOrStart,
    Stop,
    /// 按住键松开：进松开缓冲，到点收尾
    Release,
    Ignore,
}

/// 语音改写按住录音的再次按下：松开缓冲仍在有效期内时继续本段，不能重新复制选区或摇提示。
fn voice_rewrite_can_resume(phase: Phase, held: bool, is_voice_rewrite: bool, released_at: Option<Instant>) -> bool {
    matches!(phase, Phase::Connecting | Phase::Recording)
        && held
        && is_voice_rewrite
        && released_at.is_some_and(|at| at.elapsed() <= HOLD_RELEASE_GRACE)
}

/// 两种录音快捷键的分派：
/// - 按住录音：按下开始、松开收尾；但点按开始的录音进行中按下它 = 结束（按任一录音键都能停）；
/// - 点按录音：录音中（不论哪种方式开始）按下结束，其余时候按下开始（收尾中是接着上一截录）；
/// - 按住键的松开只收尾按住开始的会话，其余松开一律忽略。
fn record_hotkey_step(action: HotkeyAction, key_phase: KeyPhase, phase: Phase, held: bool) -> RecordHotkeyStep {
    let recording = matches!(phase, Phase::Connecting | Phase::Recording);
    match (action, key_phase) {
        (HotkeyAction::Record, KeyPhase::Pressed) if recording && !held => RecordHotkeyStep::Stop,
        (HotkeyAction::Record, KeyPhase::Pressed) => RecordHotkeyStep::ResumeOrStart,
        (HotkeyAction::Record, KeyPhase::Released) if held => RecordHotkeyStep::Release,
        (HotkeyAction::RecordToggle, KeyPhase::Pressed) => match phase {
            Phase::Idle | Phase::Optimizing | Phase::Finalizing => RecordHotkeyStep::Start { held: false },
            Phase::Connecting | Phase::Recording => RecordHotkeyStep::Stop,
        },
        _ => RecordHotkeyStep::Ignore,
    }
}

/// 语音操作必须有明确结束信号且识别完整。中间稿即使有字也不能据此执行。
fn assistant_instruction<'a>(active: &Active, outcome: &'a SessionOutcome) -> Result<Option<&'a str>, &'static str> {
    if active.user_cancelled {
        return Ok(None);
    }
    if let Some(reason) = active.quiet_end {
        return Err(reason);
    }
    if active.timed_out {
        return Err("语音识别超时，未执行指令");
    }
    if outcome.cancelled || outcome.error.is_some() || active.stopped_at.is_none() {
        return Err("语音识别未完成，未执行指令");
    }
    let text = outcome.text.trim();
    if text.is_empty() || outcome.samples.len() as f64 / SAMPLE_RATE < MIN_DURATION_SECONDS {
        return Err("没有识别到语音指令");
    }
    if missing_voice(&outcome.samples.chunks_from(0)).is_some() {
        return Err(NO_VOICE_MESSAGE);
    }
    Ok(Some(text))
}

fn recording_state_uses_asr(state: &Value) -> bool {
    matches!(state.get("phase").and_then(Value::as_str), Some("connecting" | "recording" | "finalizing"))
}

#[derive(Clone)]
pub(crate) struct RecordingController {
    tx: mpsc::UnboundedSender<Cmd>,
    snapshot: Arc<Mutex<Value>>,
    voice_snapshot: Arc<Mutex<Value>>,
    cancel_binding: CancelBinding,
    core: Arc<CoreState>,
}

impl RecordingController {
    pub fn spawn(app: AppHandle, core: Arc<CoreState>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(Mutex::new(json!({ "phase": "idle" })));
        let voice_snapshot = Arc::new(Mutex::new(json!({ "phase": "idle", "message": "" })));
        let cancel_binding = CancelBinding::default();
        let controller_core = core.clone();
        let actor = Actor {
            app,
            core,
            tx: tx.clone(),
            phase: Phase::Idle,
            cancel_binding: cancel_binding.clone(),
            cancel_modifiers: ModSet::default(),
            active: None,
            optimizing: None,
            next_id: 0,
            next_optimization_id: 0,
            next_release: 0,
            warm: None,
            next_warm: 0,
            warm_failures: 0,
            warm_retry_at: None,
            snapshot: snapshot.clone(),
            voice_snapshot: voice_snapshot.clone(),
            voice: None,
        };
        tauri::async_runtime::spawn(actor.run(rx));
        let tick_tx = tx.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(WARM_FIRST_TICK).await;
            while tick_tx.send(Cmd::WarmTick).is_ok() {
                tokio::time::sleep(WARM_TICK).await;
            }
        });
        Self { tx, snapshot, voice_snapshot, cancel_binding, core: controller_core }
    }

    async fn assistant_voice(&self, control: VoiceControl) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        self.tx.send(Cmd::Voice(control, reply)).map_err(|_| "录音服务不可用")?;
        result.await.map_err(|_| "录音服务不可用")?
    }

    pub async fn start_assistant_voice(&self) -> Result<(), String> {
        self.assistant_voice(VoiceControl::Start).await
    }

    pub async fn stop_assistant_voice(&self) -> Result<(), String> {
        self.assistant_voice(VoiceControl::Stop).await
    }

    pub async fn cancel_assistant_voice(&self) -> Result<(), String> {
        self.assistant_voice(VoiceControl::Cancel).await
    }

    pub fn assistant_voice_state(&self) -> Value {
        self.voice_snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn start(&self) {
        if self.core.backup_maintenance_active() {
            return;
        }
        let _ = self.tx.send(Cmd::Start);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    pub fn cancel(&self) {
        let _ = self.tx.send(Cmd::Cancel);
    }

    pub fn hotkey(&self, action: HotkeyAction, phase: KeyPhase) {
        if self.core.backup_maintenance_active() {
            return;
        }
        let _ = self.tx.send(Cmd::Hotkey(action, phase));
    }

    /// 录音会话内部 Esc 取消绑定的开关（由 Actor 的相位变化推进）。
    pub fn cancel_binding(&self) -> CancelBinding {
        self.cancel_binding.clone()
    }

    /// 最近一次发出的状态（前端挂载时同步用）。
    pub fn state(&self) -> Value {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_else(|_| json!({ "phase": "idle" }))
    }

    /// 录音会话是否仍需要或正在使用 ASR（采集、收尾转写阶段）。
    ///
    /// LLM 自动优化阶段已经拿到转写正文，不再占用本地 ASR 模型，因此允许空闲回收。
    pub fn is_using_asr(&self) -> bool {
        self.core.is_recording_active()
    }
}

struct Actor {
    app: AppHandle,
    core: Arc<CoreState>,
    tx: mpsc::UnboundedSender<Cmd>,
    phase: Phase,
    cancel_binding: CancelBinding,
    /// 当前会话允许 Esc 带着的修饰键：按住录音时是录音快捷键的修饰键
    cancel_modifiers: ModSet,
    active: Option<Active>,
    optimizing: Option<PendingOptimization>,
    next_id: u64,
    /// 优化会话独立编号：优化选中文本不启动录音，不能借用录音会话号。
    next_optimization_id: u64,
    /// 松开缓冲序号：晚到的旧缓冲（已被重新按下作废）据此识别
    next_release: u64,
    /// 豆包流式预热连接（见模块说明）
    warm: Option<WarmSlot>,
    next_warm: u64,
    /// 预热连续失败次数与下次允许重试的时刻（退避，见 [`warm_backoff`]）
    warm_failures: u32,
    warm_retry_at: Option<Instant>,
    snapshot: Arc<Mutex<Value>>,
    voice_snapshot: Arc<Mutex<Value>>,
    voice: Option<AssistantVoice>,
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Cmd>) {
        while let Some(cmd) = rx.recv().await {
            match cmd {
                Cmd::Voice(control, reply) => {
                    let result = self.control_voice(control).await;
                    let _ = reply.send(result);
                }
                Cmd::Start => {
                    if self.voice.is_some() {
                        crate::floating::nudge(&self.app);
                    } else if !self.core.backup_maintenance_active() {
                        self.start(false).await;
                    }
                }
                Cmd::Stop => self.stop("正在完成转写"),
                Cmd::Cancel => self.cancel(),
                Cmd::Hotkey(action, key_phase) => {
                    if !self.core.backup_maintenance_active() {
                        self.on_hotkey(action, key_phase).await;
                    }
                }
                Cmd::SelectionReady(recording, optimization, selection) => {
                    if self.phase == Phase::Idle
                        && self.next_id == recording
                        && self.next_optimization_id == optimization
                        && !self.core.backup_maintenance_active()
                    {
                        match *selection {
                            Ok(Some(target)) if target.focused() => self.optimize_selection(target).await,
                            Err(message) => self.emit_state("error", json!({"message":message})),
                            _ => {}
                        }
                    }
                }
                Cmd::Connected(id) => {
                    if self.is_current(id) && self.phase == Phase::Connecting {
                        self.set_phase(Phase::Recording);
                        let message = self
                            .active
                            .as_ref()
                            .map(|active| streaming_message(active.asr.provider, false))
                            .unwrap_or("流式转写中");
                        self.emit_state("recording", json!({ "message": message }));
                    }
                }
                Cmd::Failed(id) => {
                    if self.is_current(id) && matches!(self.phase, Phase::Connecting | Phase::Recording) {
                        // 识别失败要让用户看到原因：不走「没说话安静结束」
                        self.stop_with("识别连接中断，正在保存已识别内容", false, None);
                    }
                }
                Cmd::Done(id, outcome) => {
                    self.on_part_done(id, outcome).await;
                    // 会话任务结束（含被取消的）说明刚用掉一条连接：马上备好下一条，不等巡检与退避
                    self.warm_retry_at = None;
                    self.maintain_warm();
                }
                Cmd::Optimized(id, record_id, outcome, typing) => {
                    self.on_optimized(id, record_id, outcome, typing).await
                }
                Cmd::FinalizeTimeout(id, hard) => self.on_finalize_timeout(id, hard).await,
                Cmd::ReleaseGrace(id, token) => self.on_release_grace(id, token),
                Cmd::WarmEnded(generation, lived) => {
                    if self.warm.as_ref().is_some_and(|slot| slot.generation == generation) {
                        self.warm = None;
                        if lived >= WARM_HEALTHY {
                            // 用了一阵才断（服务端回收、网络切换）：立刻重建
                            self.warm_failures = 0;
                            self.warm_retry_at = None;
                            self.maintain_warm();
                        } else {
                            self.warm_failures += 1;
                            self.warm_retry_at = Some(Instant::now() + warm_backoff(self.warm_failures));
                        }
                    }
                }
                Cmd::WarmTick => self.maintain_warm(),
            }
        }
    }

    /// 当前设置下该不该备着预热连接：流式 + 豆包 + 凭据齐全 + 按时长计费。该备时返回接入配置。
    fn warm_target(&self) -> Option<doubao::DoubaoConfig> {
        let settings = self.core.settings();
        // 只看设置、不走 Engine::resolve（它对本地引擎有预加载的副作用）
        if settings.recording_mode != "streaming" || settings.asr_provider != "doubao_asr" {
            return None;
        }
        let config = stt::doubao_config(&self.core);
        (config.ensure().is_ok() && doubao::warm_allowed(&config)).then_some(config)
    }

    /// 让预热槽跟上当前设置：不该有（或接入参数变了）就关掉，该有而没有就建一条。
    /// 流式录音进行中不建（那条连接正在用，结束时会再来一次）；连续失败后在退避期内不建。
    fn maintain_warm(&mut self) {
        let target = self.warm_target();
        if let Some(slot) = &self.warm {
            if target.as_ref().is_some_and(|config| doubao::WarmKey::new(config) == slot.key) {
                return;
            }
            self.drop_warm("设置已变");
        }
        let Some(config) = target else { return };
        if self.active.as_ref().is_some_and(|active| active.mode == Mode::Streaming) {
            return;
        }
        if self.warm_retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.next_warm += 1;
        let generation = self.next_warm;
        let (claim_tx, claim_rx) = oneshot::channel();
        self.warm = Some(WarmSlot { generation, key: doubao::WarmKey::new(&config), claim: claim_tx });
        let tx = self.tx.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(lived) = keep_warm(config, claim_rx).await {
                let _ = tx.send(Cmd::WarmEnded(generation, lived));
            }
        });
    }

    /// 关掉预热连接：丢掉认领口子，保活任务随之关闭连接（还在握手的握完就关）。
    fn drop_warm(&mut self, reason: &str) {
        if self.warm.take().is_some() {
            tracing::debug!("豆包预热连接不再保留（{reason}）");
        }
    }

    /// 按下流式录音时认领预热连接；接入参数变了（换了接入点 / 资源 / 凭据）就关掉。
    /// 返回的通道里稍后会收到握好手的连接：还在握手时由会话任务等它。
    fn take_warm(&mut self, config: &doubao::DoubaoConfig) -> Option<WarmReceiver> {
        let slot = self.warm.take()?;
        if slot.key != doubao::WarmKey::new(config) {
            tracing::debug!("豆包预热连接不再保留（接入参数已变）");
            return None;
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        // 保活任务刚好结束（连接断了，回报还在路上）时认领不到，照常新建
        slot.claim.send(reply_tx).ok()?;
        self.warm_failures = 0;
        Some(reply_rx)
    }

    /// 一截录音识别完。前面几截还没好就先存着，凑齐再一起收尾；用户已取消时不必等。
    async fn on_part_done(&mut self, id: u64, outcome: SessionOutcome) {
        let Some(active) = self.active.as_mut() else { return };
        if active.id == id {
            if !active.user_cancelled && active.earlier.iter().any(|part| part.outcome.is_none()) {
                active.outcome = Some(outcome);
                return;
            }
            return self.finish(outcome).await;
        }
        let Some(part) = active.earlier.iter_mut().find(|part| part.id == id) else { return };
        let outcome = settle_timeout(outcome, part.timed_out);
        part.text.clone_from(&outcome.text);
        part.outcome = Some(outcome);
        active.live_text.set_before(earlier_text(&active.earlier));
        if active.earlier.iter().all(|part| part.outcome.is_some()) {
            if let Some(own) = active.outcome.take() {
                self.finish(own).await;
            }
        }
    }

    fn is_current(&self, id: u64) -> bool {
        self.active.as_ref().map(|a| a.id == id).unwrap_or(false)
    }

    /// 相位唯一写入口：同步录音会话内部的 Esc 取消绑定。
    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.cancel_binding.set_modifiers(cancel_binding_modifiers(phase, self.cancel_modifiers));
    }

    /// 助手指令不进入听写页面、剪贴板或历史。快照不保存指令正文，重挂载不会重放。
    fn emit_voice(&self, panel: bool, phase: &str, message: &str, instruction: Option<&str>) {
        let mut payload = json!({ "phase": phase, "mode": "single", "message": message });
        self.core.set_recording_active(recording_state_uses_asr(&payload));
        match crate::floating::from_recording_state(&payload) {
            Some((state, show)) => crate::floating::update(&self.app, state, show),
            None => crate::floating::hide(&self.app),
        }
        if !panel {
            return;
        }
        *self.voice_snapshot.lock().unwrap_or_else(|e| e.into_inner()) =
            if phase == "done" { json!({ "phase": "idle", "message": "" }) } else { payload.clone() };
        if let Some(text) = instruction {
            payload["text"] = json!(text);
        }
        let _ = self.app.emit_to(crate::translate::panel::LABEL, "assistant:voice", payload);
    }

    async fn control_voice(&mut self, control: VoiceControl) -> Result<(), String> {
        match control {
            VoiceControl::Start => self.begin_assistant_voice(false).await,
            VoiceControl::Stop if matches!(self.voice, Some(AssistantVoice::Panel)) => {
                self.stop("正在识别指令");
                Ok(())
            }
            VoiceControl::Stop => Err("当前没有面板语音指令".into()),
            VoiceControl::Cancel => {
                if matches!(self.voice, Some(AssistantVoice::Panel)) {
                    self.cancel();
                }
                Ok(())
            }
        }
    }

    async fn begin_assistant_voice(&mut self, held: bool) -> Result<(), String> {
        if self.phase != Phase::Idle {
            crate::floating::nudge(&self.app);
            return Err("正在录音或处理中，请稍后再试".into());
        }
        if self.core.backup_maintenance_active() {
            return Err("备份或恢复期间无法录音".into());
        }
        if !self.core.read_settings(|s| s.assistant.enabled) {
            return Err("请先启用助手".into());
        }
        self.voice = Some(if held {
            let app = self.app.clone();
            AssistantVoice::Shortcut(tokio::task::spawn_blocking(move || assistant::capture_voice(&app)))
        } else {
            AssistantVoice::Panel
        });
        self.start(held).await;
        if !held && self.voice.is_none() {
            let state = self.voice_snapshot.lock().unwrap_or_else(|e| e.into_inner());
            return Err(state["message"].as_str().unwrap_or("录音无法开始").to_owned());
        }
        Ok(())
    }

    fn emit_state(&self, phase: &str, extra: Value) {
        if let Some(voice) = self.voice.as_ref() {
            return self.emit_voice(
                matches!(voice, AssistantVoice::Panel),
                phase,
                extra["message"].as_str().unwrap_or_default(),
                None,
            );
        }
        // 删除模型要拒绝正在录音的场景（建连、录音、收尾都算），由数据面读取
        self.core.set_recording_active(matches!(phase, "connecting" | "recording" | "finalizing"));
        let mode = self.active.as_ref().map(|a| a.mode.as_str()).unwrap_or("streaming");
        let mut payload = json!({ "phase": phase, "mode": mode });
        if let Some(provider) = self.active.as_ref().map(|active| active.asr.provider) {
            payload["provider"] = json!(provider);
        }
        if let Some(name) = self.preset_tag(phase) {
            payload["preset"] = json!(name);
        }
        if let (Some(target), Some(source)) = (payload.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
        if let Ok(mut snapshot) = self.snapshot.lock() {
            *snapshot = payload.clone();
        }
        match crate::floating::from_recording_state(&payload) {
            Some((state, show)) => crate::floating::update(&self.app, state, show),
            None => crate::floating::hide(&self.app),
        }
        // 托盘菜单顶部的「开始 / 停止录音」跟随相位切换
        crate::tray::refresh(&self.app);
        let _ = self.app.emit("recording:state", payload);
    }

    /// 悬浮窗上的预设名：只在这段录音转写后会用默认优化预设自动优化时给（录音 / 收尾 / 优化中）；
    /// 优化选中文本、语音改写用的不是默认预设，不显示。
    fn preset_tag(&self, phase: &str) -> Option<String> {
        let recording = match phase {
            "connecting" | "recording" | "finalizing" => {
                self.active.as_ref().is_some_and(|active| active.voice_rewrite_selection.is_none())
            }
            "optimizing" => self.optimizing.as_ref().is_some_and(|pending| pending.source == OptimizeSource::Recording),
            _ => false,
        };
        if !recording || !(self.core.settings().auto_optimize && optimizer::has_default_model(&self.core)) {
            return None;
        }
        self.core.default_preset().map(|preset| preset.name)
    }

    async fn on_hotkey(&mut self, action: HotkeyAction, key_phase: KeyPhase) {
        if action == HotkeyAction::AssistantVoice {
            match key_phase {
                KeyPhase::Pressed if matches!(self.voice, Some(AssistantVoice::Shortcut(_))) => {
                    self.resume_released();
                }
                KeyPhase::Pressed => {
                    let _ = self.begin_assistant_voice(true).await;
                }
                KeyPhase::Released if matches!(self.voice, Some(AssistantVoice::Shortcut(_))) => {
                    self.release_after_grace()
                }
                KeyPhase::Released => {}
            }
            return;
        }
        if self.voice.is_some() {
            // 只有本次语音指令自己的松开事件能收尾，禁用跨动作接着录。
            return;
        }
        if action == HotkeyAction::RewriteSelection {
            if key_phase == KeyPhase::Pressed {
                self.rewrite_selection();
            }
            return;
        }
        if action == HotkeyAction::VoiceRewriteSelection {
            match key_phase {
                KeyPhase::Pressed
                    if self.active.as_ref().is_some_and(|active| {
                        voice_rewrite_can_resume(
                            self.phase,
                            active.held,
                            active.voice_rewrite_selection.is_some(),
                            active.pending_release.map(|(_, released_at)| released_at),
                        )
                    }) =>
                {
                    self.resume_released();
                }
                KeyPhase::Pressed => self.begin_voice_rewrite().await,
                KeyPhase::Released
                    if self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.held && active.voice_rewrite_selection.is_some()) =>
                {
                    self.release_after_grace();
                }
                KeyPhase::Released => {}
            }
            return;
        }
        if self.active.as_ref().is_some_and(|active| active.voice_rewrite_selection.is_some()) {
            // 语音改写按住期间只认自己的松开；别的录音键不能把它当普通录音停掉
            return;
        }
        let held = self.active.as_ref().is_some_and(|a| a.held);
        let step = record_hotkey_step(action, key_phase, self.phase, held);
        tracing::debug!("录音热键 {action:?} {key_phase:?}，当前 {:?}（按住开始: {held}）→ {step:?}", self.phase);
        match step {
            RecordHotkeyStep::Start { held } => self.start(held).await,
            RecordHotkeyStep::ResumeOrStart => {
                if !self.resume_released() {
                    self.start(true).await;
                }
            }
            RecordHotkeyStep::Stop => self.stop("正在完成转写"),
            RecordHotkeyStep::Release => self.release_after_grace(),
            RecordHotkeyStep::Ignore => {}
        }
    }

    /// 按住模式松开：不立即收尾，先进松开缓冲（继续收音），到点仍没重新按下才 stop。
    fn release_after_grace(&mut self) {
        if !matches!(self.phase, Phase::Connecting | Phase::Recording) {
            return;
        }
        let Some(active) = self.active.as_mut() else { return };
        if active.pending_release.is_some() {
            return;
        }
        self.next_release += 1;
        let token = self.next_release;
        active.pending_release = Some((token, Instant::now()));
        let (tx, id) = (self.tx.clone(), active.id);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(HOLD_RELEASE_GRACE).await;
            let _ = tx.send(Cmd::ReleaseGrace(id, token));
        });
    }

    /// 松开缓冲里重新按下：当没松开过，继续本段录音。返回 false 表示不在缓冲里，按普通按下处理。
    fn resume_released(&mut self) -> bool {
        if !matches!(self.phase, Phase::Connecting | Phase::Recording) {
            return false;
        }
        let Some((_, released_at)) = self.active.as_mut().and_then(|a| a.pending_release.take()) else {
            return false;
        };
        tracing::info!("松开后 {}ms 内重新按下，继续本段录音", released_at.elapsed().as_millis());
        true
    }

    fn on_release_grace(&mut self, id: u64, token: u64) {
        let released_at = self
            .active
            .as_ref()
            .filter(|a| a.id == id)
            .and_then(|a| a.pending_release)
            .filter(|(pending, _)| *pending == token)
            .map(|(_, at)| at);
        if let Some(released_at) = released_at {
            self.stop_with("正在完成转写", true, Some(released_at));
        }
    }

    /// 优化选中文本：复制选区 → 建文本记录 → 进入与录音自动优化相同的 Optimizing 相位。
    fn rewrite_selection(&mut self) {
        if self.phase != Phase::Idle {
            // 录音 / 转写 / 优化中：不抢占当前会话，摇一下印章表示这下没生效
            tracing::info!("{:?} 中按下优化选中文本，忽略", self.phase);
            return crate::floating::nudge(&self.app);
        }
        if !att_hotkey::listener::suppresses_keys() {
            // 只读监听（启动时没有「辅助功能」权限）：快捷键的主键已经送进前台应用、替换掉了选区，再复制只会拿到错的内容
            return self.emit_state(
                "error",
                json!({ "message": "优化选中文本需要「辅助功能」权限：授权后请重启应用（否则快捷键会在前台应用里打出字符）" }),
            );
        }
        if !optimizer::has_default_model(&self.core) {
            return self
                .emit_state("error", json!({ "message": "优化选中文本需要 LLM 模型：请先在 设置 → LLM 服务 中添加" }));
        }
        let app = self.app.clone();
        let tx = self.tx.clone();
        let (recording, optimization) = (self.next_id, self.next_optimization_id);
        let keys = att_hotkey::listener::key_generation();
        let focus = crate::desktop::foreground_target();
        tokio::task::spawn_blocking(move || {
            if focus.is_none()
                || focus != crate::desktop::foreground_target()
                || keys != att_hotkey::listener::key_generation()
            {
                return;
            }
            let result = assistant::capture_optimization(&app);
            let _ = tx.send(Cmd::SelectionReady(recording, optimization, Box::new(result)));
        });
    }

    async fn optimize_selection(&mut self, target: RewriteTarget) {
        let text = target.text.clone();
        tracing::info!("优化选中文本（{} 字）", text.chars().count());
        let record = self
            .save_record(&Pcm::default(), 0.0, None, Record { raw_text: Some(text.clone()), ..Default::default() })
            .await;
        let Some(record_id) = record.get("id").and_then(Value::as_str).map(str::to_string) else {
            return self.emit_state("error", json!({ "message": "保存记录失败，未开始优化" }));
        };
        self.begin_optimization(Mode::Batch, record_id, text, record, OptimizeSource::Selection(target), None);
    }

    /// 语音改写选中文本：先复制选区（不等待用户松开按键），再开始按住录音。
    /// 松开后识别出的话作为改写要求；没有选区时只提示，不打开麦克风。
    async fn begin_voice_rewrite(&mut self) {
        if self.phase != Phase::Idle {
            tracing::info!("{:?} 中按下语音改写选中文本，忽略", self.phase);
            return crate::floating::nudge(&self.app);
        }
        if !att_hotkey::listener::suppresses_keys() {
            return self.emit_state(
                "error",
                json!({ "message": "语音改写选中文本需要「辅助功能」权限：授权后请重启应用（否则快捷键会在前台应用里打出字符）" }),
            );
        }
        if !optimizer::has_default_model(&self.core) {
            return self.emit_state(
                "error",
                json!({ "message": "语音改写选中文本需要 LLM 模型：请先在 设置 → LLM 服务 中添加" }),
            );
        }
        let app = self.app.clone();
        let selection = tokio::task::spawn_blocking(move || capture_rewrite(&app))
            .await
            .unwrap_or_else(|error| Err(error.to_string()));
        let target = match selection {
            Ok(Some(target)) => target,
            Ok(None) => {
                return self.emit_state("error", json!({ "message": "请先选中要改写的文字，再按住快捷键说出改写要求" }))
            }
            Err(message) => {
                tracing::warn!("读取选中文本失败: {message}");
                return self.emit_state("error", json!({ "message": message }));
            }
        };
        tracing::info!("语音改写选中文本（{} 字），开始收音", target.text.chars().count());
        self.start_with(true, Some(target)).await;
    }

    fn fail_start(&mut self, message: String) {
        if let Some(voice) = self.voice.take() {
            self.set_phase(Phase::Idle);
            return self.emit_voice(matches!(voice, AssistantVoice::Panel), "error", &message, None);
        }
        tracing::warn!("录音无法开始: {message}");
        if let Some(active) = self.active.as_ref().filter(|_| self.phase == Phase::Finalizing) {
            if !continued_from_nothing(active) {
                // 收尾中想接着录却没录成：前一截照常收尾，悬浮窗回到「轉」
                self.emit_state("finalizing", json!({ "message": message }));
                return crate::floating::nudge(&self.app);
            }
            // 前一截是误触 / 已取消，没有要等的结果：按新录音启动失败报错
            if active.muted_by_us {
                tauri::async_runtime::spawn(restore_output());
            }
        }
        // 流式优化中尝试开始新录音时，只有新录音真正打开麦克风后才让它转入后台。
        // 前置检查或打开麦克风失败时，上一段优化仍应继续正常输出。
        let phase = start_failure_phase(self.optimizing.is_some());
        self.set_phase(phase);
        self.active = None;
        self.emit_state("error", json!({ "message": message }));
    }

    /// 开始一段录音；`held` = 由「按住录音」键按下开始（松开时收尾）。
    async fn start(&mut self, held: bool) {
        self.start_with(held, None).await;
    }

    /// 录音统一入口；`voice_rewrite_selection` 有值时强制单段识别，并在转写后走语音改写模板。
    async fn start_with(&mut self, held: bool, voice_rewrite_selection: Option<RewriteTarget>) {
        if self.phase == Phase::Optimizing {
            // 流式：允许开始新录音；单段：优化期间保持「处理中」，吞掉。
            // 此时先不接管上一段优化，等新录音确认打开麦克风后再切到 Idle。
            match self.optimizing.as_ref() {
                Some(pending) if pending.mode == Mode::Streaming => {
                    tracing::info!("流式优化中准备开始新录音：先检查新录音能否启动");
                }
                _ => {
                    tracing::info!("单段优化中按下录音键，忽略");
                    return crate::floating::nudge(&self.app);
                }
            }
        }
        match self.phase {
            Phase::Idle => {}
            // 收尾中按下：接着上一截录（见 EarlierPart）。接不了时摇一下印章，表示这下没生效
            Phase::Finalizing => {
                if voice_rewrite_selection.is_some() || !self.active.as_ref().is_some_and(can_continue) {
                    tracing::info!("收尾中按下录音键，当前会话不能接着录，忽略");
                    return crate::floating::nudge(&self.app);
                }
                tracing::info!("收尾中按下录音键，接着录");
            }
            // 按住热键的自动重复
            _ => return,
        }
        let settings = self.core.settings();
        let voice_rewrite = voice_rewrite_selection.is_some();
        let model_gate = if stt::local_kind(&settings.asr_provider).is_some() {
            match self.core.model_gate.clone().try_read_owned() {
                Ok(guard) => Some(guard),
                Err(_) => {
                    return self.fail_start("本地模型正在维护，请稍后再开始录音".to_string());
                }
            }
        } else {
            None
        };
        let assistant_voice = self.voice.is_some();
        self.cancel_modifiers = if !held {
            ModSet::default()
        } else if assistant_voice {
            settings.binding_of(HotkeyAction::AssistantVoice).map(|b| b.modifiers).unwrap_or_default()
        } else {
            start_cancel_modifiers(&settings, voice_rewrite)
        };
        // 本地引擎不在这里等模型加载（只校验文件并在后台预加载），录音按下即开始，推理时再等加载完成
        let engine = match stt::Engine::resolve(&self.core) {
            Ok(engine) => engine,
            Err(message) => return self.fail_start(message),
        };
        let mode = if voice_rewrite || assistant_voice {
            // 改写要求是一句短话，等松开后一次性识别最稳，也避免流式中间结果影响提示词
            Mode::Batch
        } else {
            match settings.recording_mode.as_str() {
                "streaming" => Mode::Streaming,
                "multi" => Mode::Multi,
                _ => Mode::Batch,
            }
        };
        let streaming_config = match streaming_config_for(&engine, mode) {
            Ok(config) => config,
            Err(message) => return self.fail_start(message),
        };
        let language = settings.asr_language.clone();
        // 预热连接只给豆包流式用；别的录音不动它（设置真变了由巡检关掉）
        let warm = match streaming_config.as_ref() {
            Some(StreamingConfig::Doubao(config)) => self.take_warm(config),
            None => None,
            Some(StreamingConfig::DoubaoIme(_) | StreamingConfig::Qwen4(_)) => None,
            #[cfg(windows)]
            Some(StreamingConfig::WeType(_)) => None,
        };
        let asr = AsrInfo {
            provider: engine.provider(),
            label: engine.label(),
            language: att_core::stt::recorded_language(&settings, engine.provider(), &language),
        };
        let id = next_session_id(&mut self.next_id);
        // 输出目标：录音开始时的前台窗口。多段收尾 / 优化可能持续数秒，期间用户切走焦点，
        // 结果不能跟着打进新窗口（尤其别打进设置页或别的输入框）。
        let focus_target = crate::desktop::foreground_target();

        // 采集最先启动（按下即收数），建连与静音并行进行
        let (capture_writer, captured) = capture_channel();
        let level_app = self.app.clone();
        let mut last_level_emit = Instant::now() - LEVEL_EMIT_INTERVAL;
        // 与多段切段同一个阈值判定「有没有说话」（多段模式本就据此丢弃无声分片）
        let heard = Arc::new(AtomicBool::new(false));
        let heard_by_level = heard.clone();
        let silence_db = settings.silence_level as f64;
        let mut voiced_samples = 0usize;
        let on_chunk: att_audio::ChunkCallback = Box::new(move |pcm, level| {
            if !heard_by_level.load(Ordering::Relaxed) && att_core::audio::chunk_db(pcm) > silence_db {
                voiced_samples += pcm.len();
                if voiced_samples as f64 >= HEARD_MIN_VOICED.as_secs_f64() * SAMPLE_RATE {
                    heard_by_level.store(true, Ordering::Relaxed);
                }
            }
            capture_writer.append(pcm);
            if last_level_emit.elapsed() >= LEVEL_EMIT_INTERVAL {
                last_level_emit = Instant::now();
                let _ = level_app.emit("recording:level", json!({ "level": level }));
            }
        });
        let device = settings.audio_input_device.clone();
        let continued = self.active.as_ref().filter(|active| !continued_from_nothing(active));
        let before = continued.map(continued_text).unwrap_or_default();
        // 按下即亮「聽」：打开麦克风可能要几百毫秒（蓝牙耳机切换通话模式更久），别让用户干等没有反馈。
        // 打不开时 fail_start 推「敗」接上；之后的 connecting / recording 映射成同一状态，胶囊不会重播
        crate::floating::update(
            &self.app,
            json!({
                "phase": "recording", "mode": mode.as_str(), "text": before, "duration": 0,
                "continued": continued.is_some(),
            }),
            true,
        );
        let opened = tokio::task::spawn_blocking(move || att_audio::start_capture(device, on_chunk)).await;
        let capture = match opened {
            Ok(Ok(capture)) => capture,
            Ok(Err(message)) => return self.fail_start(message),
            Err(error) => return self.fail_start(format!("打开麦克风失败: {error}")),
        };

        if let Some(pending) = self.optimizing.as_ref().filter(|pending| pending.mode == Mode::Streaming) {
            tracing::info!("新录音麦克风已打开：上一段流式优化转入后台，停止往输入框输出");
            pending.detached.store(true, Ordering::SeqCst);
            // 新录音的文字要进新的输入框：上一段别再往里打
            pending.typing_halt.store(true, Ordering::SeqCst);
            self.set_phase(Phase::Idle);
        }

        // 收尾中接着录：前一截留在后台识别；输出目标与静音状态沿用它的
        let previous = self.active.take();
        let muted_by_us = previous.as_ref().is_some_and(|active| active.muted_by_us);
        let focus_target = match &previous {
            Some(active) if !continued_from_nothing(active) => active.focus_target,
            _ => focus_target,
        };
        let earlier = previous.map(into_earlier_parts).unwrap_or_default();
        let live_text = Arc::new(LiveText::after(earlier_text(&earlier)));

        let (cancel_tx, cancel_rx) = oneshot::channel();
        let live = Arc::new(AtomicBool::new(true));
        self.active = Some(Active {
            id,
            mode,
            capture: Some(capture),
            cancel: Some(cancel_tx),
            muted_by_us,
            heard: heard.clone(),
            live: live.clone(),
            quiet_end: None,
            timed_out: false,
            user_cancelled: false,
            multi_drain_budget: None,
            multi_drain_policy: None,
            pending_release: None,
            held,
            voice_rewrite_selection,
            started: Instant::now(),
            stopped_at: None,
            asr,
            captured: captured.clone(),
            focus_target,
            _model_gate: model_gate,
            earlier,
            outcome: None,
            live_text: live_text.clone(),
        });

        let tx = self.tx.clone();
        match mode {
            Mode::Streaming => {
                self.set_phase(Phase::Connecting);
                let message = streaming_message(engine.provider(), true);
                self.emit_state("connecting", json!({ "message": message }));
                if !before.is_empty() {
                    // 主窗口在 connecting 时会清空实时文字：把前一截的补回去
                    let _ = self.app.emit("recording:partial", json!({ "text": before }));
                }
                let app = self.app.clone();
                let config = streaming_config.expect("流式模式已校验为支持的引擎");
                tauri::async_runtime::spawn(streaming_task(
                    id, config, language, warm, captured, cancel_rx, heard, live, live_text, app, tx,
                ));
            }
            Mode::Batch => {
                self.set_phase(Phase::Recording);
                let message = if assistant_voice {
                    if held {
                        "请说出助手指令，松开结束"
                    } else {
                        "请说出助手指令"
                    }
                } else if voice_rewrite {
                    "请说出改写要求，松开结束"
                } else {
                    "正在录音"
                };
                self.emit_state("recording", json!({ "message": message }));
                tauri::async_runtime::spawn(batch_task(id, engine, language, captured, cancel_rx, tx));
            }
            Mode::Multi => {
                self.set_phase(Phase::Recording);
                self.emit_state("recording", json!({ "message": "静音切段监听中" }));
                let segmenter =
                    att_core::audio::Segmenter::new(settings.silence_level as f64, settings.silence_threshold);
                let app = self.app.clone();
                let policy = MultiDrainPolicy::for_engine(&engine, multi_drain_fallback_timeout());
                let (budget_tx, budget_rx) = watch::channel::<Option<Duration>>(None);
                if let Some(active) = self.active.as_mut().filter(|active| active.id == id) {
                    active.multi_drain_budget = Some(budget_rx);
                    active.multi_drain_policy = Some(policy);
                }
                tauri::async_runtime::spawn(multi_task(
                    id, engine, language, captured, cancel_rx, segmenter, live, live_text, app, tx, policy, budget_tx,
                ));
            }
        }

        // 静音放在建连之后（osascript 两次调用约 300ms，不能挡在建连前面）
        if settings.pause_audio_on_recording && !muted_by_us {
            let muted = mute_output().await;
            if let Some(active) = self.active.as_mut().filter(|a| a.id == id) {
                active.muted_by_us = muted;
            } else if muted {
                // 极短录音：静音完成前会话已结束，立即恢复
                restore_output().await;
            }
        }
    }

    /// 停止采集进入收尾：采集线程冲刷完尾部样本后关闭音频通道，会话任务据此发末包。
    fn stop(&mut self, message: &str) {
        self.stop_with(message, true, None);
    }

    /// `allow_silent`：误触或整场没听到说话时，不进入转写、不调识别（不计费），直接安静结束。
    /// `released_at`：按住模式经松开缓冲收尾时的真实松开时刻——误触判定按它算时长，不把缓冲里多收的音算进去。
    fn stop_with(&mut self, message: &str, allow_silent: bool, released_at: Option<Instant>) {
        if !matches!(self.phase, Phase::Connecting | Phase::Recording) {
            return;
        }
        self.set_phase(Phase::Finalizing);
        let Some(active) = self.active.as_mut() else { return };
        active.live.store(false, Ordering::SeqCst);
        if let Some(capture) = active.capture.take() {
            std::thread::spawn(move || capture.stop());
        }
        active.pending_release = None;
        let now = Instant::now();
        active.stopped_at = Some(released_at.unwrap_or(now));
        let recorded = recorded_until(active.started, released_at, now);
        let quiet_end = quiet_end_reason(recorded, active.heard.load(Ordering::Relaxed));
        if let (true, Some(reason)) = (allow_silent, quiet_end) {
            active.quiet_end = Some(reason);
            if let Some(cancel) = active.cancel.take() {
                let _ = cancel.send(());
            }
            let id = active.id;
            if active.earlier.is_empty() {
                // 不进「轉」：悬浮窗当场收起，不必等会话任务关掉连接回来
                crate::floating::hide(&self.app);
            } else {
                // 前面几截有内容，照常收尾输出
                self.emit_state("finalizing", json!({ "message": message }));
            }
            self.arm_watchdog(id, None);
            return;
        }
        let (id, mode) = (active.id, active.mode);
        let multi_budget = active.multi_drain_budget.take();
        let multi_policy = active.multi_drain_policy;
        self.emit_state("finalizing", json!({ "message": message }));
        if let (Mode::Multi, Some(budget), Some(policy)) = (mode, multi_budget, multi_policy) {
            self.arm_multi_watchdog(id, budget, policy.fallback);
        } else {
            let budget = self.finalize_budget(mode, recorded);
            self.arm_watchdog(id, Some(budget));
        }
    }

    /// 收尾看门狗：`budget` 到点先取消会话任务（它会带着已收内容回来），再过 [`WATCHDOG_GRACE`] 仍无回应就强制收尾。
    /// 已经发过取消（用户取消 / 安静结束）时传 None，只留强制收尾这一步——
    /// 否则会话任务卡在关连接上，Actor 会永远停在收尾中，之后的热键全被吞掉。
    fn arm_watchdog(&self, id: u64, budget: Option<Duration>) {
        let tx = self.tx.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(budget) = budget {
                tokio::time::sleep(budget).await;
                let _ = tx.send(Cmd::FinalizeTimeout(id, false));
            }
            tokio::time::sleep(WATCHDOG_GRACE).await;
            let _ = tx.send(Cmd::FinalizeTimeout(id, true));
        });
    }

    /// 多段收尾先等会话任务在音频关闭后回报实际段数预算，再启动同额看门狗。
    /// 音频迟迟不能关闭或会话任务提前退出时，用可配置兜底超时取消，避免 Actor 永久卡在收尾中。
    fn arm_multi_watchdog(&self, id: u64, mut budget_rx: watch::Receiver<Option<Duration>>, fallback: Duration) {
        let tx = self.tx.clone();
        tauri::async_runtime::spawn(async move {
            let announced = async {
                loop {
                    if let Some(budget) = *budget_rx.borrow_and_update() {
                        break Some(budget);
                    }
                    if budget_rx.changed().await.is_err() {
                        break None;
                    }
                }
            };
            let budget = tokio::time::timeout(fallback, announced).await.ok().flatten().unwrap_or(fallback);
            tokio::time::sleep(budget).await;
            let _ = tx.send(Cmd::FinalizeTimeout(id, false));
            tokio::time::sleep(WATCHDOG_GRACE).await;
            let _ = tx.send(Cmd::FinalizeTimeout(id, true));
        });
    }

    fn finalize_budget(&self, mode: Mode, recorded: Duration) -> Duration {
        let settings = self.core.settings();
        let (batch_timeout, plan) = batch_plan(
            &settings.asr_provider,
            recorded,
            settings.deepseek_asr_timeout_seconds,
            settings.doubao_web_timeout_seconds,
            settings.chatgpt_asr_timeout_seconds,
            settings.wetype_asr_timeout_seconds,
        );
        finalize_budget_for_provider(mode, &settings.asr_provider, recorded, batch_timeout, plan)
    }

    /// 看门狗到点仍在收尾：先取消会话任务（它会带着已收到的音频与文字回来）；
    /// 宽限后仍无回应，就不再等它，直接按超时收尾。
    async fn on_finalize_timeout(&mut self, id: u64, hard: bool) {
        let earlier = self.active.as_mut().and_then(|active| active.earlier.iter_mut().find(|part| part.id == id));
        if let Some(part) = earlier {
            if part.outcome.is_some() {
                return;
            }
            tracing::warn!("录音收尾超时（会话 {id}，后面还接着一截）");
            part.timed_out = true;
            if let Some(cancel) = part.cancel.take() {
                let _ = cancel.send(());
            }
            if hard {
                let samples = part.captured.snapshot();
                let text = part.text.clone();
                self.on_part_done(id, SessionOutcome { samples, text, error: None, cancelled: true }).await;
            }
            return;
        }
        // 本截已识别完、在等前面几截：由前面那截自己的看门狗兜底
        let waiting = self.active.as_ref().is_some_and(|active| active.outcome.is_some());
        if !self.is_current(id) || self.phase != Phase::Finalizing || waiting {
            return;
        }
        tracing::warn!("录音收尾超时（会话 {id}，{}）", if hard { "会话任务无回应，强制结束" } else { "取消会话任务" });
        let Some(active) = self.active.as_mut() else { return };
        active.timed_out = counts_as_timeout(active.quiet_end, active.user_cancelled);
        if !hard {
            if let Some(cancel) = active.cancel.take() {
                let _ = cancel.send(());
            }
            return;
        }
        let samples = active.captured.snapshot();
        let text = active.live_text.current();
        self.on_part_done(id, SessionOutcome { samples, text, error: None, cancelled: true }).await;
    }

    fn cancel(&mut self) {
        if self.phase == Phase::Optimizing {
            // 取消的是优化：结果按「已取消优化，保留原始文本」收尾（见 on_optimized）
            if let Some(pending) = self.optimizing.as_ref() {
                pending.typing_halt.store(true, Ordering::SeqCst);
                self.core.optimizer.cancel(&pending.record_id);
            }
            return;
        }
        if self.phase == Phase::Idle {
            return;
        }
        let Some(active) = self.active.as_mut() else { return };
        active.live.store(false, Ordering::SeqCst);
        active.user_cancelled = true;
        // 收尾看门狗可能已按「超时」标过（软取消后还在等宽限）：用户随后点了 ✕，就按取消丢弃，不再存超时记录
        active.timed_out = false;
        for cancel in active.earlier.iter_mut().filter_map(|part| part.cancel.take()).chain(active.cancel.take()) {
            let _ = cancel.send(());
        }
        if let Some(capture) = active.capture.take() {
            std::thread::spawn(move || capture.stop());
        }
        let id = active.id;
        if let Some(own) = active.outcome.take() {
            // 本截早就识别完、只是在等前面几截：不会再有回报，自己补一个
            let _ = self.tx.send(Cmd::Done(id, SessionOutcome { cancelled: true, ..own }));
        }
        self.set_phase(Phase::Finalizing);
        // 点了 ✕ 当场收起；会话任务回来后照常发 cancelled（主窗口据此复位）
        crate::floating::hide(&self.app);
        self.arm_watchdog(id, None);
    }

    async fn finish_assistant_voice(&self, voice: AssistantVoice, active: &Active, outcome: SessionOutcome) {
        let panel = matches!(voice, AssistantVoice::Panel);
        let text = match assistant_instruction(active, &outcome) {
            Ok(None) => return self.emit_voice(panel, "idle", "已取消语音指令", None),
            Err(message) => return self.emit_voice(panel, "error", message, None),
            Ok(Some(text)) => text.to_owned(),
        };
        if !self.core.read_settings(|s| s.assistant.enabled) {
            return self.emit_voice(panel, "error", "助手已关闭，未执行指令", None);
        }
        match voice {
            AssistantVoice::Panel => self.emit_voice(panel, "done", "已识别指令", Some(&text)),
            AssistantVoice::Shortcut(capture) => {
                let result = match capture.await {
                    Ok(Ok(target)) => {
                        let app = self.app.clone();
                        tokio::task::spawn_blocking(move || assistant::open_voice(&app, target, text))
                            .await
                            .unwrap_or_else(|_| Err("无法打开助手".into()))
                    }
                    Ok(Err(message)) => Err(message),
                    Err(_) => Err("无法读取指令目标".into()),
                };
                match result {
                    Ok(()) => self.emit_voice(panel, "idle", "", None),
                    Err(message) => self.emit_voice(panel, "error", &message, None),
                }
            }
        }
    }

    async fn finish(&mut self, mut outcome: SessionOutcome) {
        let Some(mut active) = self.active.take() else { return };
        if let Some(capture) = active.capture.take() {
            // 麦克风中途断开：采集线程自行结束 → 音频通道关闭 → 会话按正常收尾走到这里。
            // 把原因并入结果，界面才会提示「已保存断开前的内容」，而不是当作一次正常完成
            if let Some(device_error) = capture.device_error() {
                outcome.error.get_or_insert(device_error);
            }
            std::thread::spawn(move || capture.stop());
        }
        if active.muted_by_us {
            // 等恢复做完再进 Idle：紧接着的下一段要先读到「未静音」才会再静音
            restore_output().await;
        }
        self.set_phase(Phase::Idle);
        if let Some(voice) = self.voice.take() {
            // 在任何保存、优化、自动输出逻辑之前分流，包括取消、超时和识别失败。
            return self.finish_assistant_voice(voice, &active, outcome).await;
        }
        // 让 emit_state 仍能带上本次模式
        let mode = active.mode;
        let (mut quiet_end, timed_out) = (active.quiet_end, active.timed_out);
        let earlier = std::mem::take(&mut active.earlier);
        outcome = settle_timeout(outcome, timed_out);
        if !earlier.is_empty() && !active.user_cancelled {
            outcome = merge_outcomes(earlier.into_iter().filter_map(|part| part.outcome).chain([outcome]));
            quiet_end = None;
        }
        let voice_rewrite_selection = active.voice_rewrite_selection.take();
        let processing_time = processing_seconds(active.stopped_at, Instant::now());
        let asr = active.asr.clone();
        let focus_target = active.focus_target;
        self.active = Some(Active { capture: None, cancel: None, ..active });
        let duration = outcome.samples.len() as f64 / SAMPLE_RATE;
        let record_text = || match &voice_rewrite_selection {
            Some(selection) => compose_voice_rewrite_raw_text(&outcome.text, &selection.text),
            None => outcome.text.clone(),
        };
        if let (true, Some(reason)) = (outcome.cancelled, quiet_end) {
            // 松开时是误触或整场没说话：不进转写、不建记录，悬浮窗直接收起
            let message = quiet_end_message(reason, voice_rewrite_selection.is_some());
            self.emit_state("completed", json!({ "message": message, "text": "", "silent": true }));
        } else if outcome.cancelled {
            self.emit_state("cancelled", json!({ "message": "已取消本次录音" }));
        } else if outcome.samples.is_empty() && outcome.text.is_empty() && outcome.error.is_some() {
            // 会话任务卡死被强制结束：手里什么都没有，只报原因
            self.emit_state("error", json!({ "message": outcome.error }));
        } else if duration < MIN_DURATION_SECONDS && outcome.text.is_empty() {
            // 误触：同样安静收起
            let message = quiet_end_message("录音时间过短", voice_rewrite_selection.is_some());
            self.emit_state("completed", json!({ "message": message, "text": "", "silent": true }));
        } else if outcome.text.is_empty() {
            match outcome.error {
                // 识别失败且没有任何文本：音频落盘并建失败记录，避免录音丢失
                Some(error) => {
                    let record = self
                        .save_record(
                            &outcome.samples,
                            processing_time,
                            Some(&asr),
                            Record { error: Some(error.clone()), ..Default::default() },
                        )
                        .await;
                    self.emit_state("error", json!({ "message": error, "record": record }));
                }
                None => {
                    if should_record_empty_transcript(duration) {
                        let error = "未识别到文字".to_string();
                        let record = self
                            .save_record(
                                &outcome.samples,
                                processing_time,
                                Some(&asr),
                                Record { error: Some(error.clone()), ..Default::default() },
                            )
                            .await;
                        let message = if voice_rewrite_selection.is_some() {
                            format!("{error}，选中文字未改动")
                        } else {
                            error
                        };
                        self.emit_state("error", json!({ "message": message, "record": record }));
                    } else {
                        let message = if voice_rewrite_selection.is_some() {
                            "没有识别到语音内容，选中文字未改动"
                        } else {
                            "没有识别到语音内容"
                        };
                        self.emit_state("completed", json!({ "message": message, "text": "" }));
                    }
                }
            }
        } else if let Some(warning) = outcome.error.as_deref() {
            // 自动优化、粘贴和选区改写都在这个分支之后，不能让半截指令进入任何输出路径。
            let record = self
                .save_record(
                    &outcome.samples,
                    processing_time,
                    Some(&asr),
                    Record {
                        raw_text: Some(record_text()),
                        asr_warnings: vec![warning.to_owned()],
                        ..Default::default()
                    },
                )
                .await;
            let state = incomplete_state(asr.label, &outcome.text, warning, voice_rewrite_selection.is_some(), record);
            self.emit_state("completed", state);
        } else if let Some(activity) = missing_voice(&outcome.samples.chunks_from(0)) {
            // 识别出了字，但录音里几乎没有人声：多半是底噪或一下杂音被识别成了词（实测按住 16s 没说话，识别出「Clean.」）。
            // 不送优化、不复制也不输入；记录照常保存并在 error 里注明，便于回听排查
            tracing::info!(
                "没有听到人声，识别结果不输出（{}，共 {:.1}s，底噪 {:.0} dBFS，清楚 {:.2}s，隐约 {:.2}s，识别 {} 字）",
                mode.as_str(),
                activity.total_seconds,
                activity.noise_floor_db,
                activity.clear_seconds,
                activity.faint_seconds,
                outcome.text.chars().count()
            );
            let raw_text = record_text();
            let record = self
                .save_record(
                    &outcome.samples,
                    processing_time,
                    Some(&asr),
                    Record {
                        raw_text: Some(raw_text.clone()),
                        error: Some(NO_VOICE_NOTE.to_string()),
                        ..Default::default()
                    },
                )
                .await;
            let mut state = no_voice_state(&raw_text, record);
            if voice_rewrite_selection.is_some() {
                state["source"] = json!("voice_selection");
                state["message"] = json!("没有听到改写要求，检查麦克风；选中文字未改动");
            }
            self.emit_state("completed", state);
        } else {
            let raw_text = record_text();
            let record = self
                .save_record(
                    &outcome.samples,
                    processing_time,
                    Some(&asr),
                    Record { raw_text: Some(raw_text.clone()), ..Default::default() },
                )
                .await;
            let record_id = record.get("id").and_then(Value::as_str).map(str::to_string);
            let optimize = if let Some(selection) = voice_rewrite_selection {
                if record_id.is_none() {
                    self.emit_state("error", json!({ "message": "保存记录失败，选中文字未改写" }));
                    self.active = None;
                    return;
                }
                Some(OptimizeSource::VoiceRewriteSelection { instruction: outcome.text.clone(), selection })
            } else if self.core.settings().auto_optimize && optimizer::has_default_model(&self.core) {
                Some(OptimizeSource::Recording)
            } else {
                None
            };
            if let (Some(source), Some(record_id)) = (optimize, record_id) {
                self.begin_optimization(mode, record_id, raw_text, record, source, focus_target);
                self.active = None;
                return;
            }
            let (copied, pasted, copy_error) = self.auto_copy(&outcome.text, focus_target).await;
            self.emit_state(
                "completed",
                json!({
                    "message": "录音已完成",
                    "text": outcome.text,
                    "record": record,
                    "copied": copied,
                    "pasted": pasted,
                    "copy_error": copy_error,
                }),
            );
        }
        tracing::info!("录音会话结束（{}，{:.2}s，识别 {} 字）", mode.as_str(), duration, outcome.text.chars().count());
        self.active = None;
    }

    /// 进入 Optimizing：优化在独立任务里跑（不阻塞 Actor 处理新命令），增量直接推给前端与悬浮窗，
    /// 普通听写可流式输入；选区改写只能在完整生成、重新校验后一次性替换。
    fn begin_optimization(
        &mut self,
        mode: Mode,
        record_id: String,
        raw_text: String,
        record: Value,
        source: OptimizeSource,
        focus_target: Option<FocusTarget>,
    ) {
        let session_id = next_session_id(&mut self.next_optimization_id);
        let detached = Arc::new(AtomicBool::new(false));
        let typing_halt = Arc::new(AtomicBool::new(false));
        let settings = self.core.settings();
        let output = source.stream_input(settings.auto_copy_to_clipboard);
        let mut typing = output.then(|| StreamTyping::spawn(typing_halt.clone(), focus_target));
        let preset_id = match &source {
            OptimizeSource::Recording => None,
            OptimizeSource::Selection(_) => settings.rewrite_preset_id.clone(),
            OptimizeSource::VoiceRewriteSelection { .. } => None,
        };
        let message = match &source {
            OptimizeSource::Recording => "转写完成，正在优化",
            OptimizeSource::Selection(_) => "正在优化选中文本",
            OptimizeSource::VoiceRewriteSelection { .. } => "正在按语音要求改写选中文本",
        };
        let voice_rewrite = match &source {
            OptimizeSource::VoiceRewriteSelection { instruction, selection } => {
                Some((instruction.clone(), selection.text.clone()))
            }
            _ => None,
        };
        let source_label = source.as_str();
        self.set_phase(Phase::Optimizing);
        self.optimizing = Some(PendingOptimization {
            session_id,
            mode,
            source,
            focus_target,
            record_id: record_id.clone(),
            raw_text: raw_text.clone(),
            detached,
            typing_halt,
        });
        self.emit_state(
            "optimizing",
            json!({ "mode": mode.as_str(), "source": source_label, "message": message, "text": raw_text, "record": record }),
        );

        let core = self.core.clone();
        let app = self.app.clone();
        let tx = self.tx.clone();
        tauri::async_runtime::spawn(async move {
            let mut accumulated = String::new();
            let delta_record = record_id.clone();
            let on_event = |event| {
                let OptimizeEvent::Delta(chunk) = event else { return };
                accumulated.push_str(&chunk);
                // 输入框只出「收尾清洗不会剥掉」的部分（套话 / 思考块不上屏）。
                // 悬浮窗不回填优化稿：它停留很短，一闪而过反而突兀，「轉」期间一直显示识别稿
                let stable = cleaning::stable_prefix(&accumulated);
                if let Some(typing) = typing.as_mut() {
                    typing.advance(&stable);
                }
                let _ = app.emit("recording:optimization", json!({ "record_id": &delta_record, "text": chunk }));
            };
            let outcome = match voice_rewrite {
                Some((instruction, selection)) => {
                    optimizer::optimize_record_with_voice_rewrite(&core, &record_id, &instruction, &selection, on_event)
                        .await
                }
                None => {
                    optimizer::optimize_record_with_preset(&core, &record_id, &raw_text, preset_id.as_deref(), on_event)
                        .await
                }
            };
            let _ = tx.send(Cmd::Optimized(session_id, delta_record, outcome, typing));
        });
    }

    /// 自动优化结束：补齐流式输入（失败且没打出字时粘贴原文）；已转后台的只同步记录、不输出。
    async fn on_optimized(
        &mut self,
        session_id: u64,
        record_id: String,
        outcome: OptimizeOutcome,
        typing: Option<StreamTyping>,
    ) {
        let record =
            self.core.records.get(&record_id).ok().and_then(|r| serde_json::to_value(r).ok()).unwrap_or(Value::Null);
        let Some(pending) = self.optimizing.take_if(|p| p.session_id == session_id) else {
            // 已被更新的一段录音（及其优化）取代：只同步记录，不粘贴、不动当前会话
            abort_typing(typing).await;
            crate::tray::refresh(&self.app);
            self.emit_background_optimization(record, &outcome);
            return;
        };
        crate::tray::refresh(&self.app);
        let replace_selection = pending.source.replaces_selection();
        // 用户取消与上游成功可能同时到达，已收到取消时不再替换选区。
        let outcome = if replace_selection && pending.typing_halt.load(Ordering::SeqCst) {
            OptimizeOutcome::Cancelled
        } else {
            outcome
        };
        let voice_rewrite = matches!(pending.source, OptimizeSource::VoiceRewriteSelection { .. });
        let original_text = match &pending.source {
            OptimizeSource::VoiceRewriteSelection { selection, .. } => selection.text.clone(),
            _ => pending.raw_text.clone(),
        };
        let (final_text, optimized, optimize_error, base_message) = match (&outcome, replace_selection) {
            (OptimizeOutcome::Completed(success), false) => {
                (success.optimized_text.clone(), true, None, "录音已完成，已优化".to_string())
            }
            (OptimizeOutcome::Completed(success), true) => (
                success.optimized_text.clone(),
                true,
                None,
                if voice_rewrite { "选中文本已按语音要求改写" } else { "选中文本已优化" }.to_string(),
            ),
            (OptimizeOutcome::Failed(error), false) => {
                (pending.raw_text.clone(), false, Some(error.clone()), format!("优化失败，已保留转写原文：{error}"))
            }
            (OptimizeOutcome::Failed(error), true) => {
                let prefix = if voice_rewrite { "改写失败" } else { "优化失败" };
                (original_text.clone(), false, Some(error.clone()), format!("{prefix}，选中的文字没有改动：{error}"))
            }
            (OptimizeOutcome::Cancelled, _) => {
                (original_text.clone(), false, None, "已取消优化，保留原始文本".to_string())
            }
        };
        let cancelled = matches!(outcome, OptimizeOutcome::Cancelled);

        if pending.detached.load(Ordering::SeqCst) {
            // 用户已开始下一段录音：上一段结果只入库，不粘贴、不抢占界面状态
            abort_typing(typing).await;
            self.emit_background_optimization(record, &outcome);
            return;
        }

        self.set_phase(Phase::Idle);
        let (copied, pasted, copy_error) = if cancelled {
            abort_typing(typing).await;
            (false, false, None)
        } else {
            self.deliver(&final_text, optimized, typing, &pending.source, pending.focus_target).await
        };
        let preview = replace_selection && optimized && !pasted;
        let message = if preview {
            let shown = match &pending.source {
                OptimizeSource::Selection(target) => target.preview_result(&self.app, "优化选中文本", &final_text),
                OptimizeSource::VoiceRewriteSelection { selection, instruction } => {
                    selection.preview_result(&self.app, instruction, &final_text)
                }
                OptimizeSource::Recording => false,
            };
            if shown {
                "未替换原文，已在助手窗口预览".to_string()
            } else {
                "无法确认原选区可写，未替换。请到记录集查看结果".to_string()
            }
        } else {
            base_message
        };
        self.emit_state(
            "completed",
            json!({
                "mode": pending.mode.as_str(),
                "source": pending.source.as_str(),
                "message": message,
                "degraded": preview,
                "text": final_text,
                "raw_text": pending.raw_text,
                "record": record,
                "copied": copied,
                "pasted": pasted,
                "copy_error": copy_error,
                "optimized": optimized,
                "optimization_cancelled": cancelled,
                "optimize_error": optimize_error,
            }),
        );
    }

    fn emit_background_optimization(&self, record: Value, outcome: &OptimizeOutcome) {
        let optimized = matches!(outcome, OptimizeOutcome::Completed(_));
        let _ = self.app.emit(
            "recording:background-optimization",
            json!({
                "record": record,
                "optimized": optimized,
                "cancelled": matches!(outcome, OptimizeOutcome::Cancelled),
                "error": match outcome { OptimizeOutcome::Failed(error) => Some(error.clone()), _ => None },
                "message": if optimized { "上一段录音优化完成，文本已保存到记录集" } else { "上一段录音优化未完成，原文已保留在记录集中" },
            }),
        );
    }

    /// 音频落盘 + 建记录；返回记录 JSON（失败时返回 null，不阻断提示）。
    /// `asr`：识别用的引擎与语言；优化选中文本建的文本记录没有识别，传 None。
    async fn save_record(&self, samples: &Pcm, processing_time: f64, asr: Option<&AsrInfo>, record: Record) -> Value {
        let id = uuid::Uuid::new_v4().to_string();
        let audio_name = format!("{id}.{}", att_core::audio::RECORDING_EXTENSION);
        // 没有音频（优化选中文本建的文本记录）：不落空音频文件，audio_path 留空
        let audio_ok = !samples.is_empty() && {
            let audio_path = self.core.records.audio_dir().join(&audio_name);
            let samples = samples.clone();
            let wrote = tokio::task::spawn_blocking(move || {
                att_core::audio::write_recording_16k_chunks(&audio_path, &samples.chunks_from(0))
            })
            .await;
            if !matches!(wrote, Ok(Ok(()))) {
                tracing::error!("录音落盘失败: {wrote:?}");
            }
            matches!(wrote, Ok(Ok(())))
        };
        let duration = samples.len() as f64 / SAMPLE_RATE;
        let status = if record.raw_text.is_some() { RecordStatus::Transcribed } else { RecordStatus::Failed };
        let record = Record {
            id: id.clone(),
            audio_path: if audio_ok { audio_name } else { String::new() },
            duration: (duration * 100.0).round() / 100.0,
            status,
            processing_time: Some((processing_time * 100.0).round() / 100.0),
            engine: asr.map(|asr| asr.provider.to_string()),
            language: asr.map(|asr| asr.language.clone()),
            ..record
        };
        if let Err(error) = self.core.records.insert(record) {
            tracing::error!("保存记录失败: {error}");
            return Value::Null;
        }
        crate::tray::refresh(&self.app);
        self.core.records.get(&id).ok().and_then(|r| serde_json::to_value(r).ok()).unwrap_or(Value::Null)
    }

    /// 输出优化收尾的文本。流式输入打出过内容：成功则补齐到最终文本，失败则停在已打出的部分；
    /// 两种情况都把最终文本（失败时为原文）放进剪贴板。一个字都没打出（未授权 / 失败在首字前）：退回整段粘贴。
    /// 选区改写不看自动粘贴开关，失败或位置不可验证时不输出。
    async fn deliver(
        &self,
        final_text: &str,
        optimized: bool,
        typing: Option<StreamTyping>,
        source: &OptimizeSource,
        focus_target: Option<FocusTarget>,
    ) -> (bool, bool, Option<String>) {
        if let OptimizeSource::Selection(target) | OptimizeSource::VoiceRewriteSelection { selection: target, .. } =
            source
        {
            if !optimized || final_text.trim().is_empty() {
                return (false, false, None);
            }
            let app = self.app.clone();
            let target = target.clone();
            let text = final_text.to_string();
            return match tokio::task::spawn_blocking(move || target.replace(&app, &text)).await {
                Ok(Ok(())) => (true, true, None),
                Ok(Err(message)) => (false, false, Some(message)),
                Err(_) => (false, false, Some("未能写入，请在记录集中查看结果".into())),
            };
        }
        let Some(typing) = typing else { return self.auto_copy(final_text, focus_target).await };
        let typed_any = !typing.typed().is_empty();
        if !typed_any && !optimized {
            abort_typing(Some(typing)).await;
            return self.auto_copy(final_text, focus_target).await;
        }
        let text = final_text.to_string();
        let result = tokio::task::spawn_blocking(move || {
            let typed = if optimized { typing.complete(&text) } else { typing.stop() };
            (typed, crate::desktop::write_clipboard(&text).is_ok())
        })
        .await;
        match result {
            Ok((Ok(()), copied)) if optimized => (copied, true, None),
            Ok((Ok(()), copied)) => {
                (copied, false, Some("优化中断：输入框里是部分优化结果，原文已复制到剪贴板".into()))
            }
            Ok((Err(error), _)) if !typed_any => {
                tracing::warn!("流式输入不可用，改为整段粘贴: {error}");
                self.auto_copy(final_text, focus_target).await
            }
            Ok((Err(error), copied)) => {
                tracing::warn!("流式输入中断: {error}");
                let error = if error == crate::typing::FOCUS_CHANGED {
                    format!("{}，文本已复制到剪贴板", crate::typing::FOCUS_CHANGED)
                } else {
                    error
                };
                (copied, false, Some(error))
            }
            Err(error) => (false, false, Some(error.to_string())),
        }
    }

    /// 自动复制并粘贴到录音开始时的目标窗口（设置 auto_copy_to_clipboard）。
    /// 目标窗口已不是前台时只写剪贴板，不发送粘贴，避免把文本打进用户后来切到的输入框。
    async fn auto_copy(&self, text: &str, focus_target: Option<FocusTarget>) -> (bool, bool, Option<String>) {
        if !self.core.settings().auto_copy_to_clipboard {
            return (false, false, None);
        }
        let text = text.to_string();
        let result = tokio::task::spawn_blocking(move || {
            crate::desktop::write_clipboard(&text)?;
            crate::desktop::paste_active_to(focus_target).map_err(|error| {
                if error == "目标窗口已切换" {
                    format!("已复制，{}，文本已复制到剪贴板", crate::typing::FOCUS_CHANGED)
                } else {
                    format!("已复制，{error}")
                }
            })
        })
        .await;
        match result {
            Ok(Ok(())) => (true, true, None),
            Ok(Err(error)) => {
                tracing::warn!("自动粘贴失败: {error}");
                (error.starts_with("已复制"), false, Some(error))
            }
            Err(error) => (false, false, Some(error.to_string())),
        }
    }
}

/// 识别出了字但录音里几乎没有人声时，返回人声估计（用于日志）；没有音频（强制收尾带回的空结果）时不判定。
fn missing_voice(chunks: &[&[i16]]) -> Option<att_core::audio::SpeechActivity> {
    if chunks.iter().all(|chunk| chunk.is_empty()) {
        return None;
    }
    let activity = att_core::audio::speech_activity_chunks(chunks);
    (!activity.heard_voice()).then_some(activity)
}

/// 没听到人声时的收尾载荷：text 留空——主窗口据此只弹提示、不当成一次成功的转写，
/// 悬浮窗按「敗 + 提示」收起（见 floating::from_recording_state）。识别出的字在 raw_text 与记录里。
fn no_voice_state(raw_text: &str, record: Value) -> Value {
    json!({ "message": NO_VOICE_MESSAGE, "text": "", "raw_text": raw_text, "record": record, "no_voice": true })
}

/// 记录里的「处理耗时」：从停止录音（按住模式是真实松开那一刻，松开缓冲算在处理里；多段模式最后一段也在这时送出）
/// 到拿到识别结果，三种模式同一口径，不含录音本身。自动 / 手动优化只写 optimize_time，不重新计算这个值。
/// 没经过停止就结束的（麦克风中途断开）记 0，界面不显示。
fn processing_seconds(stopped_at: Option<Instant>, done_at: Instant) -> f64 {
    stopped_at.map(|at| done_at.saturating_duration_since(at).as_secs_f64()).unwrap_or(0.0)
}

/// 看门狗强制结束会话时，算不算「识别超时」：用户取消与安静结束本就要丢弃，仍按原因收尾。
fn counts_as_timeout(quiet_end: Option<&'static str>, user_cancelled: bool) -> bool {
    quiet_end.is_none() && !user_cancelled
}

/// 松开时要不要跳过转写直接安静结束：按下不到 0.3 秒算误触（哪怕按键声过了阈值），整场没说话同样跳过。
/// 本段录了多久：经松开缓冲收尾时算到真实松开那一刻，缓冲里多收的尾音不算（否则短按会被当成说过话）。
fn recorded_until(started: Instant, released_at: Option<Instant>, now: Instant) -> Duration {
    released_at.unwrap_or(now).saturating_duration_since(started)
}

fn quiet_end_reason(recorded: Duration, heard: bool) -> Option<&'static str> {
    if recorded.as_secs_f64() < MIN_DURATION_SECONDS {
        Some("录音时间过短")
    } else if !heard {
        Some("没有检测到说话")
    } else {
        None
    }
}

/// 按住期间 Esc 取消绑定的修饰键：普通录音跟随「按住录音」，语音改写跟随自己的热键。
/// 两者可能是不同的组合；取错会让录音中的 Esc 匹配不上，取消失效。
fn start_cancel_modifiers(settings: &att_core::settings::UserSettings, voice_rewrite: bool) -> ModSet {
    let action = if voice_rewrite { HotkeyAction::VoiceRewriteSelection } else { HotkeyAction::Record };
    settings.binding_of(action).filter(|binding| binding.enabled).map(|binding| binding.modifiers).unwrap_or_default()
}

/// 语音改写的安静结束提示：原文没动，文案要说清楚没有发生改写。
fn quiet_end_message(reason: &'static str, voice_rewrite: bool) -> &'static str {
    if !voice_rewrite {
        return reason;
    }
    match reason {
        "没有检测到说话" => "没有听到改写要求，选中文字未改动",
        "录音时间过短" => "按键时间过短，选中文字未改动",
        _ => reason,
    }
}

/// 选中文本记录的形状：raw_text = 语音要求 + 原文；optimized_text 由优化落盘补齐。
fn compose_voice_rewrite_raw_text(instruction: &str, selection: &str) -> String {
    format!("改写要求：{}\n\n原文：\n{}", instruction.trim(), selection)
}

/// 批量引擎的收尾预算参数：单次请求超时 + 请求形态。
fn batch_plan(
    provider: &str,
    recorded: Duration,
    deepseek_timeout_seconds: i64,
    doubao_web_timeout_seconds: i64,
    chatgpt_timeout_seconds: i64,
    wetype_timeout_seconds: i64,
) -> (Duration, BatchPlan) {
    if provider == "doubao_web_asr" {
        let config = doubao_web::DoubaoWebConfig::from_seconds(doubao_web_timeout_seconds);
        let sessions = doubao_web::session_count_for_duration(recorded + HOLD_RELEASE_GRACE);
        (config.timeout, BatchPlan::DoubaoWeb { sessions })
    } else if provider == "doubao_ime_asr" {
        (Duration::from_secs(120), BatchPlan::Single)
    } else if provider == "deepseek_asr" {
        // 按住模式松开后还会多收一小段尾音（不算进 recorded），估算块数时补上，避免边界上少算一块
        let chunks = deepseek::chunk_count_for_duration(recorded + HOLD_RELEASE_GRACE);
        let timeout = Duration::from_secs(deepseek::request_timeout_seconds(deepseek_timeout_seconds));
        (timeout, BatchPlan::DeepSeek { chunks })
    } else if provider == "wetype_asr" {
        (Duration::from_secs(wetype_timeout_seconds.clamp(10, 600) as u64), BatchPlan::Single)
    } else {
        (Duration::from_secs(chatgpt_timeout_seconds.max(0) as u64), BatchPlan::Single)
    }
}

/// 收尾看门狗的上限：各引擎自身超时之和再加余量。正常收尾远早于它，只兜卡死。
///
/// DeepSeek 长录音是「115 秒一块、顺序 await」：每块最多尝试 [`deepseek::MAX_ATTEMPTS_PER_CHUNK`] 次，
/// 预算必须按「块数 × 尝试次数」放大，不能沿用 `recorded / 2`——600 秒录音有 6 块，
/// 最坏 6 × 3 × 120 秒，旧算法只给 318 秒。
#[cfg(test)]
fn finalize_budget(mode: Mode, recorded: Duration, batch_timeout: Duration, plan: BatchPlan) -> Duration {
    finalize_budget_for_provider(mode, "doubao_asr", recorded, batch_timeout, plan)
}

fn finalize_budget_for_provider(
    mode: Mode,
    provider: &str,
    recorded: Duration,
    batch_timeout: Duration,
    plan: BatchPlan,
) -> Duration {
    // 豆包：建连 + 末包等待（批量另按音频时长加时）+ 关闭
    let doubao = doubao::CONNECT_TIMEOUT + doubao::FINISH_TIMEOUT + Duration::from_secs(2);
    let engine = match mode {
        Mode::Streaming if provider == "wetype_asr" => {
            batch_timeout.max(Duration::from_secs(30)) + Duration::from_secs(2)
        }
        // 松开后还可能换一条连接、把整段音频补识别一遍（见 [`StreamRun`]）
        Mode::Streaming => RECONNECT_AFTER_RELEASE + doubao + recorded / 2,
        // 正常情况下多段走 `arm_multi_watchdog` 的动态预算；这里只兜内部状态异常时仍保证能收尾。
        Mode::Multi => MULTI_DRAIN_DEFAULT_FALLBACK,
        Mode::Batch => match plan {
            BatchPlan::Single => batch_timeout.max(doubao + recorded / 2),
            BatchPlan::DeepSeek { chunks } => batch_timeout * (chunks.max(1) * deepseek::MAX_ATTEMPTS_PER_CHUNK) as u32,
            BatchPlan::DoubaoWeb { sessions } => {
                let control_per_session = batch_timeout.saturating_mul(6).saturating_add(Duration::from_secs(2));
                recorded.saturating_add(
                    control_per_session.saturating_mul(u32::try_from(sessions.max(1)).unwrap_or(u32::MAX)),
                )
            }
        },
    };
    engine + WATCHDOG_SLACK
}

/// 流式输入立即停手（丢弃未发出的按键）。
async fn abort_typing(typing: Option<StreamTyping>) {
    if let Some(typing) = typing {
        let _ = tokio::task::spawn_blocking(move || typing.abort()).await;
    }
}

/// 静音系统输出（已静音则不动）；返回是否由本次录音静音。
async fn mute_output() -> bool {
    tokio::task::spawn_blocking(|| {
        OUTPUT_MUTE.mute_with(crate::desktop::output_muted, crate::desktop::set_output_muted)
    })
    .await
    .unwrap_or(false)
}

/// 恢复本应用静音的系统输出，等它做完。
async fn restore_output() {
    let _ = tokio::task::spawn_blocking(|| OUTPUT_MUTE.restore_with(false, crate::desktop::set_output_muted)).await;
}

/// 退出、重启、安装更新之前调用（同步）：本应用静音过系统输出就立即恢复，之后不再静音。
///
/// 这些路径不经过录音收尾（`finish`），不在这里恢复的话系统输出会一直静音。
/// 正在进行的静音会先做完再恢复；可以重复调用。
pub fn restore_output_before_exit() {
    OUTPUT_MUTE.restore_with(true, crate::desktop::set_output_muted);
}

/// 安装更新失败、进程继续运行：重新允许录音时暂停外放。
pub fn allow_output_mute_again() {
    OUTPUT_MUTE.resume();
}

static OUTPUT_MUTE: OutputMute = OutputMute::new();

/// 「系统输出由本应用静音、尚未恢复」的全局状态。
///
/// 静音与恢复都在锁内读改系统音量，退出时的恢复不会和录音开始时的静音交错（先恢复、后被静音）。
struct OutputMute {
    state: Mutex<OutputMuteState>,
}

struct OutputMuteState {
    /// 本应用把系统输出静音了，还没恢复
    muted_by_us: bool,
    /// 正在退出 / 重启 / 安装更新：不再静音
    exiting: bool,
}

impl OutputMute {
    const fn new() -> Self {
        Self { state: Mutex::new(OutputMuteState { muted_by_us: false, exiting: false }) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OutputMuteState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 系统输出当前未静音时静音它；返回是否由这次调用静音。
    fn mute_with(&self, is_muted: impl FnOnce() -> Option<bool>, set_muted: impl FnOnce(bool) -> bool) -> bool {
        let mut state = self.lock();
        if state.exiting {
            return false;
        }
        let muted = matches!(is_muted(), Some(false)) && set_muted(true);
        if muted {
            state.muted_by_us = true;
        }
        muted
    }

    /// 本应用静音过就恢复；`exiting` 为真时之后不再静音。返回是否执行了恢复。
    fn restore_with(&self, exiting: bool, set_muted: impl FnOnce(bool) -> bool) -> bool {
        let mut state = self.lock();
        if exiting {
            state.exiting = true;
        }
        if !std::mem::take(&mut state.muted_by_us) {
            return false;
        }
        if !set_muted(false) {
            tracing::warn!("恢复系统输出静音失败");
        }
        true
    }

    fn resume(&self) {
        self.lock().exiting = false;
    }
}

/// 等待预热握手的上限，超时后新建连接。
const WARM_CONNECT_WAIT: Duration = Duration::from_secs(3);

/// 断线后第一次重连前等多久；之后每次翻倍，封顶 [`RECONNECT_DELAY_MAX`]。
const RECONNECT_DELAY: Duration = Duration::from_millis(300);
const RECONNECT_DELAY_MAX: Duration = Duration::from_secs(5);
/// 录音期间从未连上时的尝试次数上限。
const FIRST_CONNECT_ATTEMPTS: u32 = 3;
/// 松开后允许安排重连的时间窗口，不限制已开始的连接与收尾。
const RECONNECT_AFTER_RELEASE: Duration = Duration::from_secs(10);
/// bigmodel_async 静音时没有新文本，靠 WebSocket 来帧（包括 Pong）判断连接是否存活。
const STREAM_PING_INTERVAL: Duration = Duration::from_secs(5);

/// 第 `failures` 次连续失败后隔多久再连。
fn reconnect_delay(failures: u32) -> Duration {
    (RECONNECT_DELAY * 2u32.pow(failures.saturating_sub(1).min(8))).min(RECONNECT_DELAY_MAX)
}

#[derive(Clone, Debug)]
enum StreamingConfig {
    Doubao(doubao::DoubaoConfig),
    DoubaoIme(stt::doubao_ime::DoubaoImeConfig),
    Qwen4(qwen4::Qwen4Config),
    #[cfg(windows)]
    WeType(stt::wetype::WetypeConfig),
}

fn streaming_config_for(engine: &stt::Engine, mode: Mode) -> Result<Option<StreamingConfig>, String> {
    if mode != Mode::Streaming {
        return Ok(None);
    }
    match engine {
        stt::Engine::Doubao(config) => Ok(Some(StreamingConfig::Doubao(config.clone()))),
        stt::Engine::DoubaoIme(config) => Ok(Some(StreamingConfig::DoubaoIme(config.clone()))),
        stt::Engine::Qwen4(config) => Ok(Some(StreamingConfig::Qwen4(config.clone()))),
        #[cfg(windows)]
        stt::Engine::WeType(config) => Ok(Some(StreamingConfig::WeType(config.clone()))),
        _ => Err(format!("{}暂不支持流式录音，请在设置中改用单段或多段录音模式", engine.label())),
    }
}

impl StreamingConfig {
    fn label(&self) -> &'static str {
        match self {
            StreamingConfig::Doubao(_) => "豆包语音",
            StreamingConfig::DoubaoIme(_) => stt::doubao_ime::LABEL,
            StreamingConfig::Qwen4(_) => qwen4::LABEL,
            #[cfg(windows)]
            StreamingConfig::WeType(_) => stt::wetype::LABEL,
        }
    }

    fn finish_timeout(&self) -> Duration {
        match self {
            StreamingConfig::Doubao(_) => doubao::FINISH_TIMEOUT,
            StreamingConfig::DoubaoIme(config) => config.timeout,
            StreamingConfig::Qwen4(_) => qwen4::FINISH_TIMEOUT,
            #[cfg(windows)]
            StreamingConfig::WeType(config) => config.timeout,
        }
    }

    /// 定稿带句级时间戳的引擎：断线后能从确认过的句末续传。返回其「没等到结束确认」的文案。
    fn resumable_warning(&self) -> Option<&'static str> {
        match self {
            StreamingConfig::Doubao(_) => Some(doubao::INCOMPLETE_WARNING),
            StreamingConfig::Qwen4(_) => Some(qwen4::INCOMPLETE_WARNING),
            _ => None,
        }
    }
}

/// 流式录音给前端的阶段文案；前端 nativeSession 有同一套缺省文案兜底。
fn streaming_message(provider: &str, connecting: bool) -> &'static str {
    match (provider, connecting) {
        ("wetype_asr", true) => "正在连接微信输入法语音",
        ("wetype_asr", false) => "微信输入法转写中",
        ("doubao_ime_asr", true) => "正在连接豆包输入法服务",
        ("doubao_ime_asr", false) => "豆包输入法转写中",
        (qwen4::PROVIDER, true) => "正在连接百炼语音服务",
        (qwen4::PROVIDER, false) => "百炼 Qwen 4 转写中",
        (_, true) => "正在连接豆包语音服务",
        (_, false) => "豆包语音转写中",
    }
}

fn incomplete_state(label: &str, text: &str, warning: &str, rewrite: bool, record: Value) -> Value {
    let action = if rewrite { "选中文字未改动" } else { "未自动输出" };
    let saved = if record.is_null() {
        "记录保存失败"
    } else if record["audio_path"].as_str().is_some_and(|s| !s.is_empty()) {
        "已保存录音和部分文字"
    } else {
        "仅保存了部分文字"
    };
    json!({
        "message": format!("{label}识别不完整，{action}，{saved}。{warning}"),
        "text": text, "record": record, "degraded": true, "copied": false, "pasted": false,
        "source": if rewrite { "voice_selection" } else { "recording" },
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamingPartial {
    text: String,
    pending_chars: usize,
}

type StreamingCallback = Arc<dyn Fn(StreamingPartial) + Send + Sync>;

/// 流式识别出错：文案，以及重连是否可能好。
#[derive(Debug, Clone)]
struct StreamError {
    message: String,
    transient: bool,
}

impl From<doubao::SttError> for StreamError {
    fn from(error: doubao::SttError) -> Self {
        Self { message: error.to_string(), transient: error.info.kind.is_transient() }
    }
}

impl From<stt::doubao_ime::DoubaoImeError> for StreamError {
    fn from(error: stt::doubao_ime::DoubaoImeError) -> Self {
        Self { message: error.message, transient: error.kind.is_transient() }
    }
}

/// 微信输入法：输入法进程里同时只能有一场流式会话，出错不重连。
#[cfg(windows)]
impl From<String> for StreamError {
    fn from(message: String) -> Self {
        Self { message, transient: false }
    }
}

/// 一条流式连接的收尾结果。
struct StreamingFinish {
    text: String,
    warning: Option<String>,
    /// 末尾的音频多半没被识别（见 [`doubao::FinishOutcome::tail_lost`]）
    tail_lost: bool,
}

enum StreamingSession {
    Doubao(doubao::DoubaoSession),
    DoubaoIme(stt::doubao_ime::DoubaoImeSession),
    Qwen4(qwen4::Qwen4Session),
    #[cfg(windows)]
    WeType(stt::wetype::WetypeSession),
}

impl StreamingSession {
    fn current_text(&self) -> String {
        match self {
            StreamingSession::Doubao(session) => session.current_text(),
            StreamingSession::DoubaoIme(session) => session.current_text(),
            StreamingSession::Qwen4(session) => session.current_text(),
            #[cfg(windows)]
            StreamingSession::WeType(session) => session.current_text(),
        }
    }

    /// 识别请求发出后服务端是否回过帧（复用预热连接时确认它没死）。
    fn acked(&self) -> bool {
        match self {
            StreamingSession::Doubao(session) => session.acked(),
            StreamingSession::DoubaoIme(_) | StreamingSession::Qwen4(_) => true,
            #[cfg(windows)]
            StreamingSession::WeType(_) => true,
        }
    }

    /// 对端按协议关闭会话。关闭本身不表示已识别全部音频。
    fn ended_by_server(&self) -> bool {
        match self {
            StreamingSession::Doubao(session) => session.ended_by_server(),
            StreamingSession::DoubaoIme(session) => session.ended_by_server(),
            StreamingSession::Qwen4(session) => session.ended_by_server(),
            #[cfg(windows)]
            StreamingSession::WeType(_) => false,
        }
    }

    async fn push(&mut self, samples: &[i16]) -> Result<(), StreamError> {
        match self {
            StreamingSession::Doubao(session) => Ok(session.push(samples).await?),
            StreamingSession::DoubaoIme(session) => Ok(session.push(samples).await?),
            StreamingSession::Qwen4(session) => Ok(session.push(samples).await?),
            #[cfg(windows)]
            StreamingSession::WeType(session) => Ok(session.push(samples).await?),
        }
    }

    async fn finish(self, timeout: Duration) -> Result<StreamingFinish, StreamError> {
        let finished = |text| StreamingFinish { text, warning: None, tail_lost: false };
        let detailed = |outcome: doubao::FinishOutcome| StreamingFinish {
            text: outcome.text,
            warning: outcome.warning,
            tail_lost: outcome.tail_lost,
        };
        match self {
            StreamingSession::Doubao(session) => Ok(detailed(session.finish(timeout).await?)),
            StreamingSession::Qwen4(session) => Ok(detailed(session.finish(timeout).await?)),
            StreamingSession::DoubaoIme(session) => Ok(finished(session.finish(timeout).await?)),
            #[cfg(windows)]
            StreamingSession::WeType(session) => Ok(finished(session.finish(timeout).await?)),
        }
    }

    async fn cancel(self) {
        match self {
            StreamingSession::Doubao(session) => session.cancel().await,
            StreamingSession::DoubaoIme(session) => session.cancel().await,
            StreamingSession::Qwen4(session) => session.cancel().await,
            #[cfg(windows)]
            StreamingSession::WeType(session) => session.cancel().await,
        }
    }
}

/// 有句级时间戳的会话的确认进度；会话收尾后仍可读。
enum ResumePoint {
    Doubao(doubao::SessionProgress),
    Qwen4(qwen4::SessionProgress),
}

impl ResumePoint {
    fn of(session: &StreamingSession) -> Option<Self> {
        match session {
            StreamingSession::Doubao(session) => Some(Self::Doubao(session.progress())),
            StreamingSession::Qwen4(session) => Some(Self::Qwen4(session.progress())),
            _ => None,
        }
    }

    fn confirmed_prefix(&self) -> Option<doubao::ConfirmedPrefix> {
        match self {
            Self::Doubao(progress) => progress.confirmed_prefix(),
            Self::Qwen4(progress) => progress.confirmed_prefix(),
        }
    }
}

/// 建连结果：会话 + 是否复用了预热连接。
type ConnectFuture = Pin<Box<dyn Future<Output = (Result<StreamingSession, StreamError>, bool)> + Send>>;

/// 新建一条流式连接。
fn connect_fresh(config: &StreamingConfig, language: &str, on_partial: StreamingCallback) -> ConnectFuture {
    let config = config.clone();
    let language = language.to_string();
    Box::pin(async move {
        let result = match config {
            StreamingConfig::Doubao(config) => {
                let callback = on_partial.clone();
                let adapter: doubao::PartialCallback = Arc::new(move |partial: doubao::Partial| {
                    callback(StreamingPartial { text: partial.text, pending_chars: partial.pending_chars });
                });
                doubao::DoubaoSession::connect(&config, &language, "", Some(adapter))
                    .await
                    .map(StreamingSession::Doubao)
                    .map_err(StreamError::from)
            }
            StreamingConfig::DoubaoIme(config) => {
                let callback = on_partial.clone();
                let adapter: stt::doubao_ime::PartialCallback = Arc::new(move |text: String| {
                    callback(StreamingPartial { text, pending_chars: 0 });
                });
                stt::doubao_ime::DoubaoImeSession::connect(&config, &language, Some(adapter))
                    .await
                    .map(StreamingSession::DoubaoIme)
                    .map_err(StreamError::from)
            }
            StreamingConfig::Qwen4(config) => {
                let callback = on_partial.clone();
                let adapter: doubao::PartialCallback = Arc::new(move |partial: doubao::Partial| {
                    callback(StreamingPartial { text: partial.text, pending_chars: partial.pending_chars });
                });
                qwen4::Qwen4Session::connect(&config, &language, Some(adapter))
                    .await
                    .map(StreamingSession::Qwen4)
                    .map_err(StreamError::from)
            }
            #[cfg(windows)]
            StreamingConfig::WeType(config) => {
                let callback = on_partial.clone();
                let adapter: stt::wetype::PartialCallback = Arc::new(move |text: String| {
                    callback(StreamingPartial { text, pending_chars: 0 });
                });
                stt::wetype::WetypeSession::connect(&config, &language, Some(adapter))
                    .await
                    .map(StreamingSession::WeType)
                    .map_err(StreamError::from)
            }
        };
        (result, false)
    })
}

/// 优先用预热连接：等它握好手（最多 [`WARM_CONNECT_WAIT`]）、确认没断就发识别请求直接用；否则照旧新建。
fn connect_or_reuse(
    config: &doubao::DoubaoConfig,
    language: &str,
    on_partial: StreamingCallback,
    warm: Option<WarmReceiver>,
) -> ConnectFuture {
    let streaming_config = StreamingConfig::Doubao(config.clone());
    let Some(warm) = warm else { return connect_fresh(&streaming_config, language, on_partial) };
    let fresh = connect_fresh(&streaming_config, language, on_partial.clone());
    let config = config.clone();
    let language = language.to_string();
    Box::pin(async move {
        let reason = match tokio::time::timeout(WARM_CONNECT_WAIT, warm).await {
            Ok(Ok(Ok(mut session))) => {
                let idle = session.idle_for();
                let begun = match session.check_alive() {
                    Err(error) => Err(format!("已断开：{error}")),
                    // 心跳早该到了却没到（典型是刚从睡眠醒来）：别在死连接上浪费回执超时
                    Ok(()) if idle >= doubao::WARM_STALE => Err(format!("{}s 没有任何来帧", idle.as_secs())),
                    Ok(()) => {
                        let callback = on_partial.clone();
                        let adapter: doubao::PartialCallback = Arc::new(move |partial: doubao::Partial| {
                            callback(StreamingPartial { text: partial.text, pending_chars: partial.pending_chars });
                        });
                        session
                            .begin(&config, &language, "", Some(adapter))
                            .await
                            .map_err(|error| format!("发送识别请求失败：{error}"))
                    }
                };
                match begun {
                    Ok(()) => {
                        tracing::info!(
                            connect_id = %session.connect_id,
                            "复用豆包预热连接（已待命 {:?}）",
                            session.opened_at.elapsed()
                        );
                        return (Ok(StreamingSession::Doubao(session)), true);
                    }
                    Err(reason) => {
                        session.cancel().await;
                        reason
                    }
                }
            }
            Ok(Ok(Err(error))) => format!("预热建连失败：{error}"),
            Ok(Err(_)) => "预热任务已结束".to_string(),
            Err(_) => "预热建连超时".to_string(),
        };
        tracing::info!("豆包预热连接不可用（{reason}），改为新建");
        fresh.await
    })
}

fn connect_stream(
    config: &StreamingConfig,
    language: &str,
    on_partial: StreamingCallback,
    warm: Option<WarmReceiver>,
) -> ConnectFuture {
    match config {
        StreamingConfig::Doubao(config) => connect_or_reuse(config, language, on_partial, warm),
        StreamingConfig::DoubaoIme(_) | StreamingConfig::Qwen4(_) => connect_fresh(config, language, on_partial),
        #[cfg(windows)]
        StreamingConfig::WeType(_) => connect_fresh(config, language, on_partial),
    }
}

/// 流式会话任务：把中间结果接到界面（悬浮窗 + 前端事件），识别本身在 [`streaming_session`]。
#[allow(clippy::too_many_arguments)]
async fn streaming_task(
    id: u64,
    config: StreamingConfig,
    language: String,
    warm: Option<WarmReceiver>,
    audio: CapturedAudio,
    cancel_rx: oneshot::Receiver<()>,
    heard: Arc<AtomicBool>,
    live: Arc<AtomicBool>,
    live_text: Arc<LiveText>,
    app: AppHandle,
    tx: mpsc::UnboundedSender<Cmd>,
) {
    let on_text: StreamingCallback = Arc::new(move |partial: StreamingPartial| {
        let StreamingPartial { text, pending_chars } = partial;
        // 已经出字就算说过话（小声说话电平可能压在阈值下，但识别出来了）
        if !text.trim().is_empty() {
            heard.store(true, Ordering::Relaxed);
        }
        let text = live_text.show(&text);
        if live.load(Ordering::SeqCst) {
            // pending：末尾还没确认的字数，悬浮窗把这截显示成淡白色。
            // live 只挡已结束的旧会话；与松开并发的那一刻由 update_partial 在锁内按「仍是聽」再判一次
            crate::floating::update_partial(
                &app,
                json!({ "phase": "recording", "mode": "streaming", "text": text, "pending": pending_chars, "duration": 0 }),
            );
        }
        let _ = app.emit("recording:partial", json!({ "text": text }));
    });
    streaming_session(id, config, language, warm, audio, cancel_rx, on_text, tx, STREAM_PING_INTERVAL).await;
}

/// 出字进度：识别回调与会话任务共用。
#[derive(Default)]
struct StreamProgress {
    /// 前面各条连接中不再补发的音频对应的文字。
    settled: String,
    /// 界面上正显示的整场文字；断线时靠它保住已出的字
    shown: String,
    /// 重连后要从头补识别：字数追上这里之前不刷新界面，免得已出的字缩回去重长一遍
    floor: usize,
    /// 上次出错以来又出过字：重连是有效的，失败次数重新算
    advanced: bool,
}

impl StreamProgress {
    /// 当前连接的一条中间结果；返回要显示的整场文字，还没追上原来的进度时返回 `None`。
    fn accept(&mut self, text: &str) -> Option<String> {
        let full = stt::join_text(&self.settled, text);
        if full.chars().count() < self.floor {
            return None;
        }
        self.floor = 0;
        self.advanced |= !text.trim().is_empty();
        self.shown.clone_from(&full);
        Some(full)
    }
}

/// 一场流式录音保留全部采样，重连后从 `offset` 补发。
struct StreamRun {
    config: StreamingConfig,
    language: String,
    on_partial: StreamingCallback,
    progress: Arc<Mutex<StreamProgress>>,
    /// 已录音频，与采集线程共用；补发时从这里按位置重读
    audio: CapturedAudio,
    /// 当前连接的起始采样位置。
    offset: usize,
    /// 已交给当前连接的采样位置
    pushed: usize,
    connect: Option<ConnectFuture>,
    session: Option<StreamingSession>,
    /// 断线后到这时再连
    retry_at: Option<Instant>,
    /// 当前连接是复用的预热连接（出字前出错时立即改为新建，不算断线）
    reused: bool,
    /// 复用预热连接后等服务端回执的截止时刻；等到之前即使音频已停也不收尾（死连接上收尾只会白等到超时）
    ack_deadline: Option<Instant>,
    /// 当前连接是断线后重建的：补发的音频比实时多，收尾要多等
    resent: bool,
    /// 连续几次没有进展的失败
    failures: u32,
    connected_once: bool,
    released: Option<Instant>,
    /// 接不下去的原因；此后只收音、不再识别
    failure: Option<StreamError>,
}

impl StreamRun {
    fn progress(&self) -> std::sync::MutexGuard<'_, StreamProgress> {
        self.progress.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn shown(&self) -> String {
        self.progress().shown.clone()
    }

    /// 把还没交出去的音频推给当前连接。
    async fn push_rest(&mut self) -> Result<(), StreamError> {
        let Some(session) = self.session.as_mut() else { return Ok(()) };
        // pushed 仅用于本地发送，不代表服务端识别进度。
        // 只推到此刻为止：推送期间新录的留给下一轮，中间才有机会处理取消与心跳。
        let captured = self.audio.len();
        while self.pushed < captured {
            let end = captured.min(self.pushed + SAMPLE_RATE as usize);
            session.push(&self.audio.read(self.pushed, end)).await?;
            self.pushed = end;
        }
        Ok(())
    }

    async fn heartbeat(&mut self, stale: Duration) -> Result<(), StreamError> {
        let unresponsive =
            |label: &str| Err(StreamError { message: format!("{label}连接未响应心跳"), transient: true });
        match self.session.as_mut() {
            Some(StreamingSession::Doubao(session)) => {
                session.check_alive()?;
                if session.idle_for() >= stale {
                    return unresponsive("豆包语音");
                }
                Ok(session.ping().await?)
            }
            Some(StreamingSession::Qwen4(session)) => {
                session.check_alive()?;
                if session.idle_for() >= stale {
                    return unresponsive(qwen4::LABEL);
                }
                Ok(session.ping().await?)
            }
            _ => Ok(()),
        }
    }

    /// 从当前偏移量重新推流，补发期间保留屏上已有文字。
    fn reconnect(&mut self) {
        self.retry_at = None;
        self.ack_deadline = None;
        self.reused = false;
        self.resent = true;
        self.pushed = self.offset;
        {
            let mut progress = self.progress();
            progress.floor = progress.shown.chars().count();
        }
        tracing::info!("流式识别改用新连接，补发 {} 采样", self.audio.len() - self.offset);
        self.connect = Some(connect_stream(&self.config, &self.language, self.on_partial.clone(), None));
    }

    /// 还允许重连吗：录音中一直可以（从没连上过的除外），松开后只给一小段时间。
    fn may_reconnect(&self) -> bool {
        match self.released {
            Some(at) => at.elapsed() < RECONNECT_AFTER_RELEASE,
            None => self.connected_once || self.failures < FIRST_CONNECT_ATTEMPTS,
        }
    }

    /// 出错后隔一会儿再连；不能再连时记下失败原因。
    fn retry_later(&mut self, error: StreamError) {
        if std::mem::take(&mut self.progress().advanced) {
            self.failures = 0;
        }
        self.failures += 1;
        if !error.transient || !self.may_reconnect() {
            self.failure = Some(error);
            return;
        }
        let delay = reconnect_delay(self.failures);
        tracing::warn!("流式识别中断（{}），录音继续，{delay:?} 后重连", error.message);
        self.retry_at = Some(Instant::now() + delay);
    }

    fn advance_prefix(&mut self, prefix: doubao::ConfirmedPrefix) {
        self.offset += prefix.samples;
        let mut progress = self.progress();
        progress.settled = stt::join_text(&progress.settled, &prefix.text);
        if !progress.shown.starts_with(&progress.settled) {
            progress.shown = progress.settled.clone();
        }
    }

    fn interrupted(&mut self, error: StreamError) {
        self.connect = None;
        self.ack_deadline = None;
        if let Some(session) = self.session.take() {
            let ended = session.ended_by_server();
            let resume_point = ResumePoint::of(&session);
            let prefix = match &session {
                _ if resume_point.is_some() => resume_point.as_ref().and_then(ResumePoint::confirmed_prefix),
                // 输入法没有分句时间戳，沿用其 SessionFinished 的切换策略。
                StreamingSession::DoubaoIme(_) if ended => {
                    let samples = (self.pushed - self.offset).saturating_sub(stt::sauc::STREAM_CHUNK_SAMPLES);
                    let text = session.current_text();
                    (samples > 0
                        && (!text.trim().is_empty()
                            || !has_voice(&[&self.audio.read(self.offset, self.offset + samples)])))
                    .then_some(doubao::ConfirmedPrefix { samples, text })
                }
                _ => None,
            };
            let unused = self.reused && session.current_text().trim().is_empty();
            // 豆包、百炼的读任务随连接丢弃，避免旧连接迟到的回包更新新连接的字幕。
            if resume_point.is_none() {
                tokio::spawn(session.cancel());
            }
            if let Some(prefix) = prefix {
                self.advance_prefix(prefix);
                if ended && self.may_reconnect() {
                    self.failures = 0;
                    return self.reconnect();
                }
            } else if unused && error.transient {
                return self.reconnect();
            }
        }
        self.retry_later(error);
    }

    /// 判断断点后是否只剩静音。能从句末续传的引擎仅在剩余采样全为零时跳过补发。
    fn nothing_left(&self) -> bool {
        if self.offset == 0 {
            return false;
        }
        let recorded = self.audio.snapshot();
        let remaining = recorded.chunks_from(self.offset);
        if self.config.resumable_warning().is_some() {
            // 新连接可能已经把纯静音识别出字，只交付上一条连接确认过的文字。
            return remaining.iter().copied().flatten().all(|&x| x == 0);
        }
        let progress = self.progress();
        !has_voice(&remaining) && progress.shown == progress.settled
    }

    /// 收音结束后发末包收尾，返回整场文字与降级原因；末尾没识别到、已安排重连时返回 `None`。
    async fn finish(&mut self) -> Option<(String, Option<String>)> {
        let session = self.session.take()?;
        if session.ended_by_server() {
            self.session = Some(session);
            self.interrupted(StreamError { message: "识别服务提前结束了会话".into(), transient: true });
            return None;
        }
        let backlog = if self.resent { (self.audio.len() - self.offset) as f64 / SAMPLE_RATE / 2.0 } else { 0.0 };
        let timeout = self.config.finish_timeout() + Duration::from_secs_f64(backlog);
        let progress = ResumePoint::of(&session);
        let resume = |run: &mut Self| {
            if let Some(prefix) = progress.and_then(|progress| progress.confirmed_prefix()) {
                run.advance_prefix(prefix);
            }
        };
        match session.finish(timeout).await {
            Ok(done) if done.tail_lost && self.may_reconnect() => {
                resume(self);
                self.retry_later(StreamError { message: "收尾时连接没有回应".into(), transient: true });
                None
            }
            Ok(done) => {
                let text = stt::join_text(&self.progress().settled, &done.text);
                let shown = self.shown();
                // 补识别没做完时，之前已经出过的字更全
                let keep_shown = done.warning.is_some() && text.chars().count() < shown.chars().count();
                Some((if keep_shown { shown } else { text }, done.warning))
            }
            Err(error) => {
                resume(self);
                self.retry_later(error);
                None
            }
        }
    }
}

fn has_voice(chunks: &[&[i16]]) -> bool {
    chunks.iter().any(|chunk| !chunk.is_empty()) && missing_voice(chunks).is_none()
}

/// 建连与采集并行。复用预热连接时检查首个回执，超时后换新连接补发。
#[allow(clippy::too_many_arguments)]
async fn streaming_session(
    id: u64,
    config: StreamingConfig,
    language: String,
    warm: Option<WarmReceiver>,
    mut audio: CapturedAudio,
    mut cancel_rx: oneshot::Receiver<()>,
    on_text: StreamingCallback,
    tx: mpsc::UnboundedSender<Cmd>,
    ping_interval: Duration,
) {
    let started = Instant::now();
    let mut heartbeat = tokio::time::interval(ping_interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // 出字耗时埋点（距会话开始 ≈ 按下）：建连就绪 / 首字 / 松开后收尾，会话结束打一行汇总
    let mut ready_at: Option<Duration> = None;
    let mut reused_any = false;
    let first_text_at: Arc<OnceLock<Duration>> = Arc::new(OnceLock::new());
    let first_text_mark = first_text_at.clone();
    let progress = Arc::new(Mutex::new(StreamProgress::default()));
    let progress_sink = progress.clone();
    let on_partial: StreamingCallback = Arc::new(move |partial: StreamingPartial| {
        if !partial.text.trim().is_empty() {
            let _ = first_text_mark.set(started.elapsed());
        }
        let full = progress_sink.lock().unwrap_or_else(|error| error.into_inner()).accept(&partial.text);
        if let Some(text) = full {
            on_text(StreamingPartial { text, pending_chars: partial.pending_chars });
        }
    });
    let connect = connect_stream(&config, &language, on_partial.clone(), warm);
    let mut run = StreamRun {
        config,
        language,
        on_partial,
        progress,
        audio: audio.clone(),
        offset: 0,
        pushed: 0,
        connect: Some(connect),
        session: None,
        retry_at: None,
        reused: false,
        ack_deadline: None,
        resent: false,
        failures: 0,
        connected_once: false,
        released: None,
        failure: None,
    };
    let mut failure_reported = false;
    // 已经处理到的采样数
    let mut seen = 0;

    let finished = loop {
        if let Some(deadline) = run.ack_deadline {
            if run.session.as_ref().is_none_or(StreamingSession::acked) {
                run.ack_deadline = None;
            } else if Instant::now() >= deadline {
                tracing::info!("预热连接 {WARM_ACK_TIMEOUT:?} 内没有回执，按死连接处理");
                if let Some(stale) = run.session.take() {
                    // 死连接上发关闭帧可能卡住，别挡着新建
                    tokio::spawn(stale.cancel());
                }
                run.reconnect();
            }
        }
        if let Some(error) = &run.failure {
            if run.released.is_some() {
                break Some((run.shown(), Some(error.message.clone())));
            }
            if !std::mem::replace(&mut failure_reported, true) {
                let _ = tx.send(Cmd::Failed(id));
            }
        } else if run.released.is_some() && run.ack_deadline.is_none() {
            if (run.audio.len() as f64 / SAMPLE_RATE) < MIN_DURATION_SECONDS {
                break Some((String::new(), None));
            }
            if run.nothing_left() {
                // 最后一截只剩数字静音时无需重发，但提前关闭的连接仍缺少最终结果。
                let warning = run.config.resumable_warning().map(str::to_string);
                break Some((run.progress().settled.clone(), warning));
            }
            if run.session.is_some() {
                // 等末包期间同样响应取消（悬浮窗 ✕ / 看门狗），不必干等到收尾超时
                let outcome = tokio::select! {
                    outcome = run.finish() => outcome,
                    _ = &mut cancel_rx => break None,
                };
                match outcome {
                    Some(outcome) => break Some(outcome),
                    None => continue,
                }
            }
        }
        let retry_at = run.retry_at;
        tokio::select! {
            // 等回执期间保证循环被唤醒（音频已停时没有别的事件）
            _ = tokio::time::sleep(WARM_ACK_POLL), if run.ack_deadline.is_some() => {}
            _ = &mut cancel_rx => break None,
            _ = heartbeat.tick(), if matches!(
                run.session,
                Some(StreamingSession::Doubao(_) | StreamingSession::Qwen4(_))
            ) => {
                tokio::select! {
                    _ = &mut cancel_rx => break None,
                    result = run.heartbeat(ping_interval * 3) => {
                        if let Err(error) = result {
                            run.interrupted(error);
                        }
                    }
                }
            }
            _ = async { tokio::time::sleep_until(retry_at.unwrap_or_else(Instant::now).into()).await }, if retry_at.is_some() => {
                run.reconnect();
            }
            (result, from_warm) = async { run.connect.as_mut().expect("只在建连中轮询").await }, if run.connect.is_some() => {
                run.connect = None;
                match result {
                    Ok(ready) => {
                        run.session = Some(ready);
                        run.reused = from_warm;
                        reused_any |= from_warm;
                        run.connected_once = true;
                        heartbeat.reset();
                        let pushed = tokio::select! {
                            _ = &mut cancel_rx => break None,
                            result = run.push_rest() => result,
                        };
                        if let Err(error) = pushed {
                            run.interrupted(error);
                            continue;
                        }
                        if from_warm {
                            run.ack_deadline = Some(Instant::now() + WARM_ACK_TIMEOUT);
                        }
                        if ready_at.is_none() {
                            ready_at = Some(started.elapsed());
                            let _ = tx.send(Cmd::Connected(id));
                        }
                        tracing::info!(
                            "流式就绪（{}；{:?}，{}，缓冲 {} 采样）",
                            run.config.label(),
                            started.elapsed(),
                            if from_warm { "复用预热连接" } else { "新建连接" },
                            run.audio.len()
                        );
                    }
                    Err(error) => run.interrupted(error),
                }
            }
            captured = audio.wait_for(seen + 1), if run.released.is_none() => match captured {
                Some(captured) => {
                    seen = captured;
                    tokio::select! {
                        _ = &mut cancel_rx => break None,
                        result = run.push_rest() => {
                            if let Err(error) = result {
                                run.interrupted(error);
                            }
                        }
                    }
                }
                None => run.released = Some(Instant::now()),
            },
        }
    };

    // 取消也带回已收的音频与文字：用户取消时由 Actor 丢弃，看门狗超时时据此保存
    let cancelled = finished.is_none();
    let (text, error) = finished.unwrap_or_else(|| (run.shown(), None));
    if let Some(session) = run.session.take() {
        if ResumePoint::of(&session).is_none() || !cancelled {
            session.cancel().await;
        }
    }
    let ms = |d: Option<Duration>| d.map(|d| format!("{}ms", d.as_millis())).unwrap_or_else(|| "-".into());
    tracing::info!(
        "流式出字耗时（距按下，{}）：建连就绪 {}，首字 {}，松开 {}，收尾 {}",
        match (reused_any, run.resent) {
            (true, false) => "复用预热连接",
            (false, false) => "新建连接",
            (true, true) => "复用预热连接，中途换过连接",
            (false, true) => "新建连接，中途换过连接",
        },
        ms(ready_at),
        ms(first_text_at.get().copied()),
        ms(run.released.map(|at| at - started)),
        ms(run.released.map(|at| at.elapsed())),
    );
    let _ = tx.send(Cmd::Done(id, SessionOutcome { samples: audio.snapshot(), text, error, cancelled }));
}

/// 单段会话：录完整段后一次性批量识别。
async fn batch_task(
    id: u64,
    engine: stt::Engine,
    language: String,
    mut audio: CapturedAudio,
    mut cancel_rx: oneshot::Receiver<()>,
    tx: mpsc::UnboundedSender<Cmd>,
) {
    tokio::select! {
        _ = &mut cancel_rx => {
            let _ = tx.send(Cmd::Done(id, SessionOutcome {
                samples: audio.snapshot(), text: String::new(), error: None, cancelled: true,
            }));
            return;
        }
        _ = audio.wait_closed() => {}
    }
    let samples = audio.snapshot();
    let (text, error, cancelled) = if (samples.len() as f64 / SAMPLE_RATE) < MIN_DURATION_SECONDS {
        (String::new(), None, false)
    } else {
        // 识别接口要连续的整段：临时拼一份，识别完（落盘前）就释放
        let whole = samples.to_vec();
        // 识别期间同样响应取消（ChatGPT 听写默认可等 120s）
        tokio::select! {
            result = engine.transcribe_pcm(&language, &whole) => match result {
                Ok(transcript) => (transcript.text, transcript.warning, false),
                Err(error) => (String::new(), Some(error), false),
            },
            _ = &mut cancel_rx => (String::new(), None, true),
        }
    };
    let _ = tx.send(Cmd::Done(id, SessionOutcome { samples, text, error, cancelled }));
}

/// 启动一个分段识别任务；共享信号量限制同时进入引擎的分段数量。
fn spawn_multi_segment<F, Fut>(
    index: usize,
    semaphore: Arc<tokio::sync::Semaphore>,
    result_tx: mpsc::UnboundedSender<(usize, Result<stt::BatchTranscript, String>)>,
    timeout: Duration,
    transcribe: F,
) -> tokio::task::JoinHandle<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<stt::BatchTranscript, String>> + Send + 'static,
{
    tokio::spawn(async move {
        let result = match semaphore.acquire_owned().await {
            Ok(_permit) => match tokio::time::timeout(timeout, transcribe()).await {
                Ok(result) => result,
                Err(_) => Err(format!("多段第 {} 段识别超时", index + 1)),
            },
            Err(_) => Err("多段识别并发控制已关闭".to_string()),
        };
        let _ = result_tx.send((index, result));
    })
}

/// 取消或收尾结束时中止所有排队/在途分段，并等句柄真正退出。
/// 排队任务还没拿到 permit 就会被 abort，因此不会在用户取消后继续发起 ASR 请求。
async fn abort_multi_segments(tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
    for task in tasks.iter() {
        task.abort();
    }
    while let Some(task) = tasks.pop() {
        let _ = task.await;
    }
}

/// 把 `[start, end)` 喂给切段器，返回期间切出的分段。
/// 静音按块判定：一次积压了多少都按固定块长喂，切段结果才不受任务调度快慢影响。
fn cut_segments(
    audio: &CapturedAudio,
    start: usize,
    end: usize,
    segmenter: &mut att_core::audio::Segmenter,
) -> Vec<Vec<i16>> {
    let pcm = audio.read(start, end);
    pcm.chunks(SEGMENT_FEED_SAMPLES).filter_map(|chunk| segmenter.push(chunk)).collect()
}

/// 按原始分段顺序拼接成功结果；失败和超时段不参与拼接。
fn join_multi_texts(texts: &[Option<Result<stt::BatchTranscript, String>>]) -> String {
    texts
        .iter()
        .filter_map(|t| t.as_ref().and_then(|r| r.as_ref().ok()))
        .filter(|transcript| !transcript.text.is_empty())
        .map(|transcript| transcript.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// 多段会话：静音切段 → 每段受并发上限约束送批量识别 → 按段序实时拼接推给前端与悬浮窗。
///
/// 收尾按剩余段数计算预算，分段失败时保留其他段的文本和失败原因。
#[allow(clippy::too_many_arguments)]
async fn multi_task(
    id: u64,
    engine: stt::Engine,
    language: String,
    mut audio: CapturedAudio,
    mut cancel_rx: oneshot::Receiver<()>,
    mut segmenter: att_core::audio::Segmenter,
    live: Arc<AtomicBool>,
    live_text: Arc<LiveText>,
    app: AppHandle,
    tx: mpsc::UnboundedSender<Cmd>,
    policy: MultiDrainPolicy,
    drain_budget_tx: watch::Sender<Option<Duration>>,
) {
    let mut segmented = 0;
    let (result_tx, mut result_rx) = mpsc::unbounded_channel::<(usize, Result<stt::BatchTranscript, String>)>();
    let mut texts: Vec<Option<Result<stt::BatchTranscript, String>>> = Vec::new();
    let mut segment_tasks = Vec::new();
    let segment_semaphore = Arc::new(tokio::sync::Semaphore::new(MULTI_TRANSCRIBE_CONCURRENCY));
    let mut spawn_segment = |index: usize, segment: Vec<i16>| {
        let (engine, language, result_tx) = (engine.clone(), language.clone(), result_tx.clone());
        segment_tasks.push(spawn_multi_segment(
            index,
            segment_semaphore.clone(),
            result_tx,
            policy.segment_timeout,
            move || async move { engine.transcribe_pcm(&language, &segment).await },
        ));
    };
    let emit_partial = |text: &str| {
        let text = live_text.show(text);
        if live.load(Ordering::SeqCst) {
            crate::floating::update_partial(
                &app,
                json!({ "phase": "recording", "mode": "multi", "text": text, "duration": 0 }),
            );
        }
        let _ = app.emit("recording:partial", json!({ "text": text }));
    };

    let mut audio_open = true;
    while audio_open {
        tokio::select! {
            _ = &mut cancel_rx => {
                abort_multi_segments(&mut segment_tasks).await;
                let text = join_multi_texts(&texts);
                let _ = tx.send(Cmd::Done(id, SessionOutcome {
                    samples: audio.snapshot(), text, error: None, cancelled: true,
                }));
                return;
            }
            captured = audio.wait_for(segmented + SEGMENT_FEED_SAMPLES) => {
                // 收音结束时把不足一块的尾巴也喂进去
                let ready = match captured {
                    Some(captured) => captured - (captured - segmented) % SEGMENT_FEED_SAMPLES,
                    None => {
                        audio_open = false;
                        audio.len()
                    }
                };
                for segment in cut_segments(&audio, segmented, ready, &mut segmenter) {
                    texts.push(None);
                    spawn_segment(texts.len() - 1, segment);
                }
                segmented = ready;
            }
            Some((index, result)) = result_rx.recv() => {
                texts[index] = Some(result);
                emit_partial(&join_multi_texts(&texts));
            }
        }
    }
    if let Some(segment) = segmenter.finish() {
        texts.push(None);
        spawn_segment(texts.len() - 1, segment);
    }
    drop(result_tx);

    // 收尾：按实际剩余段数排满并发轮次；外层的动态看门狗共享同一个预算。
    let pending = texts.iter().filter(|text| text.is_none()).count();
    let budget = policy.budget(pending);
    let _ = drain_budget_tx.send(Some(budget));
    let deadline = tokio::time::Instant::now() + budget;
    while texts.iter().any(Option::is_none) {
        tokio::select! {
            _ = &mut cancel_rx => {
                abort_multi_segments(&mut segment_tasks).await;
                let text = join_multi_texts(&texts);
                let _ = tx.send(Cmd::Done(id, SessionOutcome {
                    samples: audio.snapshot(), text, error: None, cancelled: true,
                }));
                return;
            }
            received = tokio::time::timeout_at(deadline, result_rx.recv()) => match received {
                Ok(Some((index, result))) => {
                    texts[index] = Some(result);
                    emit_partial(&join_multi_texts(&texts));
                }
                Ok(None) | Err(_) => break,
            },
        }
    }
    abort_multi_segments(&mut segment_tasks).await;
    while let Ok((index, result)) = result_rx.try_recv() {
        texts[index] = Some(result);
    }
    let text = join_multi_texts(&texts);
    let pending = texts.iter().filter(|text| text.is_none()).count();
    let mut reasons = Vec::new();
    for result in &texts {
        match result {
            Some(Err(error)) => reasons.push(error.clone()),
            Some(Ok(transcript)) => {
                if let Some(warning) = &transcript.warning {
                    reasons.push(warning.clone());
                }
            }
            None => {}
        }
    }
    if pending > 0 {
        reasons.push(format!("{pending} 个分段识别超时"));
    }
    let error = (!reasons.is_empty()).then(|| reasons.join("；"));
    let _ = tx.send(Cmd::Done(id, SessionOutcome { samples: audio.snapshot(), text, error, cancelled: false }));
}

#[cfg(test)]
mod tests {
    use super::assistant_instruction;
    use super::recording_state_uses_asr;
    use super::voice_rewrite_can_resume;
    use super::OutputMute;
    use super::{
        abort_multi_segments, batch_plan, cancel_binding_modifiers, compose_voice_rewrite_raw_text, counts_as_timeout,
        cut_segments, finalize_budget, finalize_budget_for_provider, incomplete_state, join_multi_texts, missing_voice,
        next_session_id, no_voice_state, parse_multi_drain_fallback, processing_seconds, quiet_end_message,
        quiet_end_reason, record_hotkey_step, recorded_until, should_record_empty_transcript, spawn_multi_segment,
        start_cancel_modifiers, start_failure_phase, streaming_config_for, BatchPlan, Mode, MultiDrainPolicy, Phase,
        RecordHotkeyStep, StreamingConfig, HOLD_RELEASE_GRACE, MIN_DURATION_SECONDS, MULTI_DRAIN_DEFAULT_FALLBACK,
        MULTI_DRAIN_SCHEDULING_SLACK, MULTI_TRANSCRIBE_CONCURRENCY, NO_VOICE_MESSAGE, SEGMENT_FEED_SAMPLES,
        WATCHDOG_SLACK,
    };
    use super::{
        can_continue, continued_from_nothing, continued_text, earlier_text, into_earlier_parts, merge_outcomes,
        settle_timeout, Active, AsrInfo, LiveText,
    };
    use super::{
        keep_warm, reconnect_delay, streaming_session, warm_backoff, Cmd, SessionOutcome, StreamingCallback,
        StreamingPartial, WarmReceiver, WarmSender, FIRST_CONNECT_ATTEMPTS, RECONNECT_AFTER_RELEASE,
        RECONNECT_DELAY_MAX, WARM_ACK_TIMEOUT, WARM_CONNECT_WAIT, WARM_HEALTHY, WARM_RETRY_MAX, WARM_TICK,
    };
    use crate::captured_audio::{capture_channel, Pcm};
    use att_core::settings::hotkey::HotkeyAction::{ClipboardPanel, Record, RecordToggle, VoiceRewriteSelection};
    use att_core::settings::hotkey::ModSet;
    use att_core::stt::{self, doubao, qwen4};
    use att_hotkey::KeyPhase::{Pressed, Released};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::sync::{mpsc, oneshot};

    /// 记录 set_muted 调用的桩，返回值固定为成功。
    fn record(calls: &Mutex<Vec<bool>>) -> impl FnOnce(bool) -> bool + '_ {
        move |muted| {
            calls.lock().unwrap().push(muted);
            true
        }
    }

    #[test]
    fn output_mute_restores_only_what_we_muted() {
        let mute = OutputMute::new();
        let calls = Mutex::new(Vec::new());
        // 系统本来就静音：不动它，恢复时也不取消静音
        assert!(!mute.mute_with(|| Some(true), record(&calls)));
        assert!(!mute.restore_with(false, record(&calls)));
        assert!(calls.lock().unwrap().is_empty());
        // 由我们静音：恢复一次，再恢复不重复调用
        assert!(mute.mute_with(|| Some(false), record(&calls)));
        assert!(mute.restore_with(false, record(&calls)));
        assert!(!mute.restore_with(false, record(&calls)));
        assert_eq!(*calls.lock().unwrap(), vec![true, false]);
        // 读不到状态或静音失败：不记为由我们静音
        assert!(!mute.mute_with(|| None, |_| true));
        assert!(!mute.mute_with(|| Some(false), |_| false));
        assert!(!mute.restore_with(false, |_| panic!("不应恢复")));
    }

    #[test]
    fn output_mute_exit_restores_and_blocks_further_mute() {
        let mute = OutputMute::new();
        assert!(mute.mute_with(|| Some(false), |_| true));
        // 退出：录音中被静音的输出立即恢复，之后（例如退出前还在排队的下一段）不再静音
        let calls = Mutex::new(Vec::new());
        assert!(mute.restore_with(true, record(&calls)));
        assert_eq!(*calls.lock().unwrap(), vec![false]);
        assert!(!mute.mute_with(|| Some(false), |_| panic!("退出后不应静音")));
        // 安装更新失败、进程继续：恢复静音能力
        mute.resume();
        assert!(mute.mute_with(|| Some(false), |_| true));
    }

    #[test]
    fn output_mute_exit_waits_for_in_flight_mute() {
        // 录音开始的静音正在进行（持锁读改系统音量）时触发退出：要等它做完再恢复，不能先恢复、后被静音
        let mute = Arc::new(OutputMute::new());
        let system_muted = Arc::new(Mutex::new(false));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let muter = {
            let (mute, system_muted) = (mute.clone(), system_muted.clone());
            std::thread::spawn(move || {
                mute.mute_with(
                    || Some(false),
                    |muted| {
                        entered_tx.send(()).unwrap();
                        std::thread::sleep(Duration::from_millis(50));
                        *system_muted.lock().unwrap() = muted;
                        true
                    },
                )
            })
        };
        entered_rx.recv().unwrap();
        let restored = mute.restore_with(true, |muted| {
            *system_muted.lock().unwrap() = muted;
            true
        });
        assert!(muter.join().unwrap());
        assert!(restored);
        assert!(!*system_muted.lock().unwrap());
    }

    /// 本地豆包桩里一条连接的行为。
    #[derive(Clone, Copy)]
    enum StubConn {
        /// 握手成功后什么都不回（「写得进去、其实早断了」的死连接）
        Dead,
        /// 全量请求回一个空结果帧当回执，音频包回带文字的结果帧，末包回末包结果
        Alive,
        /// 首次出字后只读原始字节，不再响应 Ping。
        ReadOnly,
        /// 只回心跳，直到音频结束才发最终结果。
        Quiet,
        /// 首次出字后不再读取任何数据。
        Blocked,
        /// 与 `Alive` 相同，但始终不回末包。
        NoFinal,
        DelayedFinal,
        /// 与 `Alive` 相同，回的是这句话
        Says(&'static str),
        /// 收到第几个音频包后直接断开 TCP（断网）；0 = 收到全量请求就断
        DropAfter(usize),
        /// 收到第几个音频包、回完结果后正常关闭（close 1000，长时间没人说话）
        EndAfter(usize),
        /// 只处理五包，故意延后响应，可选保留有时间戳的确认前缀。
        DelayedCut {
            confirmed_ms: Option<usize>,
            normal: bool,
        },
        /// 收到末包就断开 TCP，不回结果
        DropOnLast,
        /// 全量请求回错误帧：参数无效，重连也没用
        Reject,
        /// TCP 接上后隔这么久直接断开、不做 WebSocket 握手（建连失败，耗时由桩决定，不看系统拒连快慢）
        FailHandshakeAfter(Duration),
        /// 与 `Alive` 相同，但不留收到的采样（量长录音内存时用，免得把桩自己的副本算进去）
        Discard,
    }

    fn stub_result_frame(text: &str, last: bool) -> Vec<u8> {
        stub_json_frame(json!({ "result": { "text": text } }), last)
    }

    fn stub_json_frame(payload: serde_json::Value, last: bool) -> Vec<u8> {
        let body = payload.to_string().into_bytes();
        // 头：版本 1 / 头长 1，full server response + 序号标志（末包 0b0011），JSON 不压缩
        let mut frame = vec![0x11, if last { 0x93 } else { 0x91 }, 0x10, 0x00];
        frame.extend_from_slice(&(if last { -1i32 } else { 1 }).to_be_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(&body);
        frame
    }

    /// 本地豆包桩：按连接顺序套用 `scripts` 里的行为（用完后沿用最后一个）；返回接入点地址与已接受的连接数。
    async fn stub_doubao(scripts: Vec<StubConn>) -> (String, Arc<AtomicUsize>) {
        let (endpoint, accepted, _) = stub_doubao_counting(scripts).await;
        (endpoint, accepted)
    }

    /// 记录每条连接实际处理的 PCM，逐采样检查补发起点。
    async fn stub_doubao_counting(scripts: Vec<StubConn>) -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<Vec<i16>>>>) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(Mutex::new(Vec::new()));
        let (counter, samples) = (accepted.clone(), received.clone());
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let index = counter.fetch_add(1, Ordering::SeqCst);
                samples.lock().unwrap().push(Vec::new());
                let script = scripts[index.min(scripts.len() - 1)];
                let samples = samples.clone();
                tokio::spawn(async move {
                    if let StubConn::FailHandshakeAfter(delay) = script {
                        tokio::time::sleep(delay).await;
                        return;
                    }
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let mut requested = false;
                    let mut packets = 0;
                    while let Some(Ok(message)) = ws.next().await {
                        let Message::Binary(data) = message else { continue };
                        if matches!(script, StubConn::Dead) {
                            continue;
                        }
                        if !requested {
                            requested = true;
                            match script {
                                StubConn::DropAfter(0) => return,
                                StubConn::Reject => {
                                    // 错误帧：错误码 + 信息长度 + 信息
                                    let mut frame = vec![0x11, 0xF0, 0x10, 0x00];
                                    frame.extend_from_slice(&45_000_001u32.to_be_bytes());
                                    frame.extend_from_slice(&3u32.to_be_bytes());
                                    frame.extend_from_slice(b"bad");
                                    let _ = ws.send(Message::binary(frame)).await;
                                }
                                _ => {
                                    let _ = ws.send(Message::binary(stub_result_frame("", false))).await;
                                }
                            }
                            continue;
                        }
                        packets += 1;
                        // 头 4 字节 + 长度 4 字节，其余是 i16 音频；flags 的 bit1 = 末包
                        if !matches!(script, StubConn::Discard) {
                            samples.lock().unwrap()[index]
                                .extend(data[8..].as_chunks::<2>().0.iter().map(|p| i16::from_le_bytes(*p)));
                        }
                        let last = data[1] & 0b0010 != 0;
                        if matches!(script, StubConn::DelayedFinal) {
                            if last {
                                tokio::time::sleep(Duration::from_millis(35)).await;
                                let _ = ws.send(Message::binary(stub_result_frame("今天开会", false))).await;
                                tokio::time::sleep(Duration::from_millis(1600)).await;
                                let _ = ws.send(Message::binary(stub_result_frame("今天开会改到三点", true))).await;
                            }
                            continue;
                        }
                        if matches!(script, StubConn::Quiet) && !last {
                            continue;
                        }
                        if matches!(script, StubConn::ReadOnly | StubConn::Blocked) {
                            let frame = stub_json_frame(
                                json!({"result": {"text":"前文", "utterances":[
                                    {"text":"前文","definite":true,"start_time":0,"end_time":75}
                                ]}}),
                                false,
                            );
                            ws.send(Message::binary(frame)).await.unwrap();
                            // 退出 WebSocket 层，否则 tungstenite 会自动回复 Pong。
                            let mut raw = ws.into_inner();
                            if matches!(script, StubConn::ReadOnly) {
                                let _ = tokio::io::copy(&mut raw, &mut tokio::io::sink()).await;
                            } else {
                                tokio::time::sleep(Duration::from_secs(15)).await;
                            }
                            return;
                        }
                        if last && matches!(script, StubConn::DropOnLast) {
                            return;
                        }
                        if let StubConn::DelayedCut { confirmed_ms, normal } = script {
                            if packets < 5 {
                                continue;
                            }
                            tokio::time::sleep(Duration::from_millis(70)).await;
                            let mut result = json!({"text":"好临时稿"});
                            if let Some(end) = confirmed_ms {
                                result["utterances"] = json!([
                                    {"text":"好","definite":true,"start_time":0,"end_time":end},
                                    {"text":"临时稿","definite":false,"start_time":end,"end_time":500}
                                ]);
                            }
                            let _ = ws.send(Message::binary(stub_json_frame(json!({"result":result}), false))).await;
                            if normal {
                                let _ = ws.close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })).await;
                                while let Some(Ok(_)) = ws.next().await {}
                            } else {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                            return;
                        }
                        let text = if let StubConn::Says(text) = script { text } else { "你好世界" };
                        let is_final = last && !matches!(script, StubConn::NoFinal);
                        let response = if matches!(script, StubConn::EndAfter(limit) if packets == limit) {
                            stub_json_frame(
                                json!({"result":{"text":text,"utterances":[
                                    {"text":text, "definite":true, "start_time":0, "end_time":packets*100}
                                ]}}),
                                false,
                            )
                        } else {
                            stub_result_frame(text, is_final)
                        };
                        let _ = ws.send(Message::binary(response)).await;
                        match script {
                            StubConn::DropAfter(limit) if packets >= limit => return,
                            StubConn::EndAfter(limit) if packets >= limit => {
                                let frame = CloseFrame { code: CloseCode::Normal, reason: "".into() };
                                let _ = ws.close(Some(frame)).await;
                                while let Some(Ok(_)) = ws.next().await {}
                                return;
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
        (format!("ws://{address}"), accepted, received)
    }

    fn stub_config(endpoint: String) -> doubao::DoubaoConfig {
        doubao::DoubaoConfig {
            api_key: "test-key".into(),
            resource_id: "volc.seedasr.sauc.duration".into(),
            endpoint,
            end_window_size: 800,
            hotwords: Vec::new(),
        }
    }

    /// 跑一场流式会话：推 0.5 秒音频后松开，返回会话结果与中间结果里见过的文字。
    async fn run_streaming_session(
        config: doubao::DoubaoConfig,
        warm: Option<WarmReceiver>,
    ) -> (SessionOutcome, Vec<String>) {
        run_buffered_session(config, warm, vec![0i16; 8000]).await
    }

    async fn run_buffered_session(
        config: doubao::DoubaoConfig,
        warm: Option<WarmReceiver>,
        samples: Vec<i16>,
    ) -> (SessionOutcome, Vec<String>) {
        let (audio_tx, audio) = capture_channel();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let on_text: StreamingCallback = Arc::new(move |partial: StreamingPartial| {
            sink.lock().unwrap().push(partial.text);
        });
        audio_tx.append(&samples);
        drop(audio_tx);
        let session = streaming_session(
            7,
            StreamingConfig::Doubao(config),
            "zh".into(),
            warm,
            audio,
            cancel_rx,
            on_text,
            tx,
            super::STREAM_PING_INTERVAL,
        );
        tokio::time::timeout(Duration::from_secs(10), session).await.expect("会话应在超时前结束");
        let mut outcome = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Cmd::Done(7, done) = cmd {
                outcome = Some(done);
            }
        }
        let texts = seen.lock().unwrap().clone();
        (outcome.expect("会话应回报结果"), texts)
    }

    /// 一秒有起伏的「人声」：每 100ms 响一下、停一下，能被人声估计认出来。
    fn voiced_second() -> Vec<i16> {
        (0..16_000).map(|i| if (i / 1600) % 2 == 0 && i % 40 < 20 { 9000 } else { ((i % 7) as i16) - 3 }).collect()
    }

    /// 边说边推：`seconds` 秒音频按 100ms 一块、每块隔 `pace` 推完再松开；返回结果与途中是否叫停过录音。
    async fn speak(endpoint: String, seconds: &[Vec<i16>], pace: Duration) -> (SessionOutcome, bool, Vec<String>) {
        speak_with(StreamingConfig::Doubao(stub_config(endpoint)), seconds, pace).await
    }

    async fn speak_with(
        config: StreamingConfig,
        seconds: &[Vec<i16>],
        pace: Duration,
    ) -> (SessionOutcome, bool, Vec<String>) {
        let (audio_tx, audio) = capture_channel();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let on_text: StreamingCallback = Arc::new(move |partial: StreamingPartial| {
            sink.lock().unwrap().push(partial.text);
        });
        let session = tokio::spawn(streaming_session(
            7,
            config,
            "zh".into(),
            None,
            audio,
            cancel_rx,
            on_text,
            tx,
            super::STREAM_PING_INTERVAL,
        ));
        for chunk in seconds.concat().chunks(1600) {
            audio_tx.append(chunk);
            tokio::time::sleep(pace).await;
        }
        drop(audio_tx);
        tokio::time::timeout(Duration::from_secs(30), session).await.expect("会话应在超时前结束").unwrap();
        let (mut outcome, mut stopped) = (None, false);
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::Done(7, done) => outcome = Some(done),
                Cmd::Failed(7) => stopped = true,
                _ => {}
            }
        }
        let texts = seen.lock().unwrap().clone();
        (outcome.expect("会话应回报结果"), stopped, texts)
    }

    #[tokio::test]
    async fn 说到一半断线_录音不停_换连接把整段补发过去() {
        let (endpoint, accepted, received) = stub_doubao_counting(vec![StubConn::DropAfter(3), StubConn::Alive]).await;
        let audio = [voiced_second(), voiced_second()];
        let (outcome, stopped, texts) = speak(endpoint, &audio, Duration::from_millis(50)).await;
        assert!(!stopped, "断线不能叫停录音");
        assert_eq!(outcome.text, "你好世界");
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.samples.len(), 32_000);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        assert_eq!(received.lock().unwrap()[1], audio.concat(), "断线前后的音频都要重新识别");
        assert!(texts.iter().all(|text| text == "你好世界"), "补识别期间已出的字不能缩回去：{texts:?}");
    }

    #[tokio::test]
    async fn 出字后只收不回_录音中恢复并从确认点续传() {
        let (endpoint, accepted, received) =
            stub_doubao_counting(vec![StubConn::ReadOnly, StubConn::Says("接上")]).await;
        let (audio_tx, audio) = capture_channel();
        let (_cancel, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let session = tokio::spawn(streaming_session(
            1,
            StreamingConfig::Doubao(stub_config(endpoint)),
            "zh".into(),
            None,
            audio,
            cancel_rx,
            Arc::new(|_| {}),
            tx,
            Duration::from_millis(100),
        ));
        let a = voiced_second();
        audio_tx.append(&a);
        tokio::time::timeout(Duration::from_secs(4), async {
            while accepted.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("松开之前就应重连");
        let b = vec![666; 16_000];
        audio_tx.append(&b);
        drop(audio_tx);
        tokio::time::timeout(Duration::from_secs(3), session).await.unwrap().unwrap();
        let expected = [a, b].concat();
        assert_eq!(received.lock().unwrap()[1], expected[1200..]);
        assert!(matches!(rx.recv().await, Some(Cmd::Connected(1))));
        let Some(Cmd::Done(1, outcome)) = rx.recv().await else { panic!("录音不应被中断") };
        assert_eq!(outcome.text, "前文接上");
        assert_eq!(outcome.samples.to_vec(), expected);
        assert_eq!(outcome.error, None);
    }

    #[tokio::test]
    async fn 长静音只回心跳_不会因为没有新文字重连() {
        let (endpoint, accepted) = stub_doubao(vec![StubConn::Quiet]).await;
        let (audio_tx, audio) = capture_channel();
        let (_cancel, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let session = tokio::spawn(streaming_session(
            1,
            StreamingConfig::Doubao(stub_config(endpoint)),
            "zh".into(),
            None,
            audio,
            cancel_rx,
            Arc::new(|_| {}),
            tx,
            Duration::from_millis(100),
        ));
        audio_tx.append(&vec![0; 16000]);
        assert!(matches!(rx.recv().await, Some(Cmd::Connected(1))));
        tokio::time::sleep(Duration::from_millis(850)).await;
        audio_tx.append(&voiced_second());
        drop(audio_tx);
        tokio::time::timeout(Duration::from_secs(3), session).await.unwrap().unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        let Some(Cmd::Done(1, outcome)) = rx.recv().await else { panic!("缺少录音结果") };
        assert_eq!(outcome.text, "你好世界");
        assert_eq!(outcome.error, None);
    }

    #[tokio::test]
    async fn 服务端不再读取_写入有超时且可重连() {
        let (endpoint, _) = stub_doubao(vec![StubConn::Blocked]).await;
        let mut session = doubao::DoubaoSession::connect(&stub_config(endpoint), "zh", "", None).await.unwrap();
        let block = voiced_second();
        let error = tokio::time::timeout(Duration::from_secs(9), async {
            for _ in 0..1024 {
                if let Err(error) = session.push(&block).await {
                    return error;
                }
            }
            panic!("未触发 TCP 发送背压")
        })
        .await
        .expect("写入不应无限等待");
        assert!(error.info.kind.is_transient());
        assert!(error.to_string().contains("发送音频超时"), "{error}");
    }

    #[tokio::test]
    async fn 服务端不再读取_补发卡住时可以立即取消() {
        let (endpoint, _) = stub_doubao(vec![StubConn::Blocked]).await;
        let (audio_tx, audio) = capture_channel();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (ready, mut first) = mpsc::unbounded_channel();
        let session = tokio::spawn(streaming_session(
            1,
            StreamingConfig::Doubao(stub_config(endpoint)),
            "zh".into(),
            None,
            audio,
            cancel_rx,
            Arc::new(move |_| {
                let _ = ready.send(());
            }),
            tx,
            super::STREAM_PING_INTERVAL,
        ));
        let count = 8 * 1024 * 1024;
        audio_tx.append(&vec![1000; count]);
        tokio::time::timeout(Duration::from_secs(3), first.recv()).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        audio_tx.append(&vec![226; 320]);
        cancel_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), session).await.expect("不能等到写入超时才取消").unwrap();
        let mut done = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Cmd::Done(1, outcome) = cmd {
                done = Some(outcome);
            }
        }
        let outcome = done.unwrap();
        assert!(outcome.cancelled);
        assert_eq!(outcome.samples.len(), count + 320);
        assert_eq!(outcome.samples.to_vec().last(), Some(&226));
    }

    #[tokio::test]
    async fn 延迟正常关闭_无可靠断点时补发全部采样且不拼接中间稿() {
        let (endpoint, _, received) = stub_doubao_counting(vec![
            StubConn::DelayedCut { confirmed_ms: None, normal: true },
            StubConn::Says("好再见"),
        ])
        .await;
        let audio: Vec<i16> = (0..32_000).map(|i| i as i16).collect();
        let (outcome, stopped, _) = speak(endpoint, std::slice::from_ref(&audio), Duration::from_millis(8)).await;
        assert!(!stopped);
        assert_eq!(outcome.text, "好再见");
        assert_eq!(outcome.error, None);
        let received = received.lock().unwrap();
        assert_eq!(received[0].len(), 8000);
        assert_eq!(received[1], audio);
    }

    #[tokio::test]
    async fn 掉线后补发又中断_断点逐次累加并保留真实重复() {
        let (endpoint, _, received) = stub_doubao_counting(vec![
            StubConn::DelayedCut { confirmed_ms: Some(325), normal: false },
            StubConn::DelayedCut { confirmed_ms: Some(250), normal: true },
            StubConn::Says("再见"),
        ])
        .await;
        let audio: Vec<i16> = (0..32_000).map(|i| i as i16).collect();
        let (outcome, stopped, _) = speak(endpoint, std::slice::from_ref(&audio), Duration::from_millis(8)).await;
        assert!(!stopped);
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.text, "好好再见");
        let received = received.lock().unwrap();
        assert_eq!(received[0], audio[..8000]);
        assert_eq!(received[1], audio[5200..13200]);
        assert_eq!(received[2], audio[9200..]);
    }

    #[tokio::test]
    async fn 两分钟定稿后连接结束_只补最后一秒() {
        let (endpoint, _, received) =
            stub_doubao_counting(vec![StubConn::EndAfter(1200), StubConn::Says("，再见。")]).await;
        let mut samples = vec![10i16; 120 * 16000];
        let tail = voiced_second();
        samples.extend_from_slice(&tail);
        let (result, _) = run_buffered_session(stub_config(endpoint), None, samples).await;
        assert_eq!(result.error, None);
        assert_eq!(result.text, "你好世界，再见。");
        assert_eq!(received.lock().unwrap()[1], tail);
    }

    #[tokio::test]
    async fn 服务端正常结束会话_从已确认的句末接着识别() {
        let (endpoint, accepted, received) =
            stub_doubao_counting(vec![StubConn::EndAfter(5), StubConn::Says("，再见。")]).await;
        let audio = [voiced_second(), voiced_second()];
        let (outcome, stopped, texts) = speak(endpoint, &audio, Duration::from_millis(50)).await;
        assert!(!stopped);
        assert_eq!(outcome.text, "你好世界，再见。");
        assert_eq!(outcome.error, None);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        assert_eq!(received.lock().unwrap()[1], audio.concat()[8000..]);
        assert_eq!(texts.last().unwrap(), "你好世界，再见。");
    }

    #[tokio::test]
    async fn 服务端正常结束会话_只剩静音也标明缺少末包() {
        let (endpoint, _) = stub_doubao(vec![StubConn::EndAfter(9), StubConn::Says("噪声")]).await;
        let audio = [voiced_second()[..14400].to_vec(), vec![0i16; 3200]];
        let (outcome, stopped, _) = speak(endpoint, &audio, Duration::from_millis(5)).await;
        assert!(!stopped);
        assert_eq!(outcome.text, "你好世界");
        assert_eq!(outcome.error.as_deref(), Some(doubao::INCOMPLETE_WARNING));
    }

    #[tokio::test]
    async fn 末包发出后断线_换连接补识别_不丢末尾() {
        let (endpoint, accepted, received) =
            stub_doubao_counting(vec![StubConn::DropOnLast, StubConn::Says("你好世界，再见。")]).await;
        let (outcome, stopped, _) = speak(endpoint, &[voiced_second()], Duration::from_millis(5)).await;
        assert!(!stopped);
        assert_eq!(outcome.text, "你好世界，再见。");
        assert_eq!(outcome.error, None);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        assert_eq!(received.lock().unwrap()[1], voiced_second());
    }

    #[tokio::test]
    async fn 参数类错误_不重连_当场叫停() {
        let (endpoint, accepted) = stub_doubao(vec![StubConn::Reject]).await;
        let (outcome, stopped, _) = speak(endpoint, &[voiced_second()], Duration::from_millis(30)).await;
        assert!(stopped);
        assert!(outcome.error.unwrap().contains("请求参数无效"));
        assert_eq!(outcome.samples.len(), 16_000, "音频仍要全部带回");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn 一开始就连不上_很快叫停并报原因() {
        let (endpoint, accepted) = stub_doubao(vec![StubConn::FailHandshakeAfter(Duration::ZERO)]).await;
        let (audio_tx, audio) = capture_channel();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let config = StreamingConfig::Doubao(stub_config(endpoint));
        let on_text: StreamingCallback = Arc::new(|_| {});
        let session = tokio::spawn(streaming_session(
            7,
            config,
            "zh".into(),
            None,
            audio,
            cancel_rx,
            on_text,
            tx,
            super::STREAM_PING_INTERVAL,
        ));
        audio_tx.append(&voiced_second());
        // 一直不松开，等到叫停为止：叫停必须发生在录音期间，而不是松开后的收尾里
        let first =
            tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("从没连上过：录音途中就要告诉用户");
        assert!(matches!(first, Some(Cmd::Failed(7))));
        assert_eq!(accepted.load(Ordering::SeqCst), FIRST_CONNECT_ATTEMPTS as usize);
        // 叫停到真正停下采集之间还会来音频，也要带回
        audio_tx.append(&voiced_second());
        drop(audio_tx);
        tokio::time::timeout(Duration::from_secs(5), session).await.expect("已叫停，松开后应立即结束").unwrap();
        let Some(Cmd::Done(7, outcome)) = rx.recv().await else { panic!("会话应回报结果") };
        assert!(!outcome.cancelled);
        assert!(outcome.error.unwrap().contains("无法连接豆包语音服务"));
        assert_eq!(outcome.samples.to_vec(), [voiced_second(), voiced_second()].concat());
        assert_eq!(accepted.load(Ordering::SeqCst), FIRST_CONNECT_ATTEMPTS as usize, "叫停后不再重连");
    }

    #[tokio::test]
    async fn 建连慢到松开后才失败_限时重试后收尾_保留音频() {
        // 每次建连都拖 1 秒才失败：说 0.6 秒就松开，第一次失败落在松开之后
        let (endpoint, accepted) = stub_doubao(vec![StubConn::FailHandshakeAfter(Duration::from_secs(1))]).await;
        let audio = voiced_second()[..9600].to_vec();
        let started = Instant::now();
        let (outcome, stopped, _) = speak(endpoint, std::slice::from_ref(&audio), Duration::from_millis(100)).await;
        assert!(!stopped, "已经松开了，不用再叫停录音");
        assert!(outcome.error.unwrap().contains("无法连接豆包语音服务"));
        assert_eq!(outcome.samples.to_vec(), audio);
        assert!(accepted.load(Ordering::SeqCst) > 1, "松开后还要再试几次");
        assert!(started.elapsed() < RECONNECT_AFTER_RELEASE + RECONNECT_DELAY_MAX + Duration::from_secs(5));
    }

    #[tokio::test]
    async fn 建连慢到松开后才失败_重连成功照常出字() {
        let (endpoint, accepted, received) =
            stub_doubao_counting(vec![StubConn::FailHandshakeAfter(Duration::from_secs(1)), StubConn::Alive]).await;
        let audio = voiced_second()[..9600].to_vec();
        let (outcome, stopped, _) = speak(endpoint, std::slice::from_ref(&audio), Duration::from_millis(100)).await;
        assert!(!stopped);
        assert_eq!(outcome.text, "你好世界");
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.samples.to_vec(), audio);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        assert_eq!(received.lock().unwrap()[1], audio);
    }

    /// 长录音从采集、推流到落盘的内存峰值，默认忽略。单独跑测试二进制，看系统统计的峰值：
    /// ATT_TEST_MINUTES=30 /usr/bin/time -l target/debug/deps/att_app_lib-<hash> --exact recording::tests::长录音收尾内存峰值 --ignored
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn 长录音收尾内存峰值() {
        let minutes: usize = std::env::var("ATT_TEST_MINUTES").map_or(30, |value| value.parse().unwrap());
        let (endpoint, _) = stub_doubao(vec![StubConn::Discard]).await;
        let (audio_tx, audio) = capture_channel();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let config = StreamingConfig::Doubao(stub_config(endpoint));
        let on_text: StreamingCallback = Arc::new(|_| {});
        let ping = super::STREAM_PING_INTERVAL;
        tokio::spawn(streaming_session(7, config, "zh".into(), None, audio, cancel_rx, on_text, tx, ping));
        let second = voiced_second();
        for _ in 0..minutes * 60 {
            audio_tx.append(&second);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        drop(audio_tx);
        let outcome = loop {
            if let Cmd::Done(7, outcome) = rx.recv().await.expect("会话应回报结果") {
                break outcome;
            }
        };
        assert_eq!(outcome.samples.len(), minutes * 60 * 16_000);
        let dir = std::env::temp_dir().join(format!("att-long-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        att_core::audio::write_recording_16k_chunks(&dir.join("long.flac"), &outcome.samples.chunks_from(0)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn 断线后一直连不上_松开后限时收尾_保留已出的字() {
        let (endpoint, _) = stub_doubao(vec![StubConn::DropAfter(3), StubConn::DropAfter(0)]).await;
        let started = Instant::now();
        let (outcome, stopped, _) = speak(endpoint, &[voiced_second()], Duration::from_millis(30)).await;
        assert!(!stopped);
        assert_eq!(outcome.text, "你好世界");
        assert!(outcome.error.is_some());
        assert_eq!(outcome.samples.len(), 16_000);
        assert!(started.elapsed() < RECONNECT_AFTER_RELEASE + Duration::from_secs(8));
    }

    /// 真实豆包输入法走完整的流式会话（含中途断线重连），默认忽略：
    /// ATT_TEST_WAV=/abs/16k-mono.wav cargo test -p att-app 真实豆包输入法 -- --ignored --nocapture
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn 真实豆包输入法_流式会话() {
        let path = std::env::var("ATT_TEST_WAV").expect("需要 ATT_TEST_WAV 指向 16k 单声道音频");
        let samples = att_core::audio::read_audio_16k_mono(std::path::Path::new(&path)).expect("读取测试音频失败");
        let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).with_ansi(false).try_init();
        let config = StreamingConfig::DoubaoIme(stt::doubao_ime::DoubaoImeConfig::from_seconds(30));
        let (outcome, stopped, _) = speak_with(config, &[samples], Duration::from_millis(100)).await;
        println!("识别结果：{}（错误：{:?}，叫停录音：{stopped}）", outcome.text, outcome.error);
        assert!(!stopped && outcome.error.is_none() && !outcome.text.is_empty());
    }

    #[test]
    fn 重连间隔翻倍并封顶() {
        assert_eq!(reconnect_delay(1), Duration::from_millis(300));
        assert_eq!(reconnect_delay(2), Duration::from_millis(600));
        assert_eq!(reconnect_delay(u32::MAX), Duration::from_secs(5));
    }

    /// 起一个保活任务并认领它握好手的连接。
    fn claim_warm(config: &doubao::DoubaoConfig) -> (WarmReceiver, tokio::task::JoinHandle<Option<Duration>>) {
        let (claim_tx, claim_rx) = oneshot::channel();
        let keeper = tokio::spawn(keep_warm(config.clone(), claim_rx));
        let (reply_tx, reply_rx) = oneshot::channel();
        assert!(claim_tx.send(reply_tx).is_ok());
        (reply_rx, keeper)
    }

    #[tokio::test]
    async fn 流式会话_复用预热连接_不再握手() {
        let (endpoint, accepted) = stub_doubao(vec![StubConn::Alive]).await;
        let config = stub_config(endpoint);
        let (warm, keeper) = claim_warm(&config);
        let (outcome, texts) = run_streaming_session(config, Some(warm)).await;
        assert_eq!(outcome.text, "你好世界");
        assert!(outcome.error.is_none() && !outcome.cancelled);
        assert_eq!(outcome.samples.len(), 8000);
        assert!(texts.contains(&"你好世界".to_string()));
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "整场只握了预热那一次手");
        assert_eq!(keeper.await.unwrap(), None, "连接已交出，保活任务不回报");
    }

    #[tokio::test]
    async fn 流式会话_预热连接是死连接_回执超时后新建并重发() {
        // 第一条（预热）握手后再无回应；第二条（回退新建）正常
        let (endpoint, accepted) = stub_doubao(vec![StubConn::Dead, StubConn::Alive]).await;
        let config = stub_config(endpoint);
        let (warm, _keeper) = claim_warm(&config);
        let started = Instant::now();
        let (outcome, _) = run_streaming_session(config, Some(warm)).await;
        assert_eq!(outcome.text, "你好世界", "音频重发到新连接后照常出字");
        assert!(outcome.error.is_none());
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        assert!(started.elapsed() >= WARM_ACK_TIMEOUT, "等满回执超时才回退");
        assert!(started.elapsed() < WARM_ACK_TIMEOUT + Duration::from_secs(3), "回退后不该再拖");
    }

    #[tokio::test]
    async fn 流式会话_末包迟到一秒六仍交付完整稿() {
        let (endpoint, accepted) = stub_doubao(vec![StubConn::DelayedFinal]).await;
        let (outcome, seen) =
            tokio::time::timeout(Duration::from_secs(4), run_streaming_session(stub_config(endpoint), None))
                .await
                .expect("末包到达后无需再等收尾超时");
        assert!(seen.iter().any(|s| s == "今天开会"));
        assert_eq!(outcome.text, "今天开会改到三点");
        assert_eq!(outcome.error, None);
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn 流式会话_等待末包时取消会立即退出并带回中间稿() {
        let (endpoint, _) = stub_doubao(vec![StubConn::DelayedFinal]).await;
        let (audio_tx, audio) = capture_channel();
        let (cancel, cancel_rx) = oneshot::channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (partial, mut seen) = mpsc::unbounded_channel();
        audio_tx.append(&voiced_second());
        drop(audio_tx);
        let session = tokio::spawn(streaming_session(
            1,
            StreamingConfig::Doubao(stub_config(endpoint)),
            "zh".into(),
            None,
            audio,
            cancel_rx,
            Arc::new(move |p| {
                let _ = partial.send(p.text);
            }),
            tx,
            super::STREAM_PING_INTERVAL,
        ));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), seen.recv()).await.unwrap().as_deref(),
            Some("今天开会")
        );
        cancel.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), session).await.unwrap().unwrap();
        assert!(matches!(rx.recv().await, Some(Cmd::Connected(1))));
        let Some(Cmd::Done(1, outcome)) = rx.recv().await else { panic!("缺少取消结果") };
        assert!(outcome.cancelled);
        assert_eq!(outcome.text, "今天开会");
        assert_eq!(outcome.samples.to_vec(), voiced_second());
    }

    #[tokio::test]
    async fn 流式会话_未收末端包时保留正文并记录降级原因() {
        let (endpoint, _) = stub_doubao(vec![StubConn::NoFinal]).await;
        let (outcome, _) = run_streaming_session(stub_config(endpoint), None).await;
        assert_eq!(outcome.text, "你好世界");
        assert!(outcome.error.as_deref().unwrap().contains("识别可能不完整"));
        assert!(!outcome.cancelled);
    }

    #[tokio::test]
    async fn 流式会话_预热握手失败_直接新建() {
        let (endpoint, accepted) = stub_doubao(vec![StubConn::Alive]).await;
        let config = stub_config(endpoint);
        // 预热任务连的是一个没人监听的端口：握手失败，按下的人拿到失败后马上新建
        let unused = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_endpoint = format!("ws://{}", unused.local_addr().unwrap());
        drop(unused);
        let (warm, keeper) = claim_warm(&stub_config(dead_endpoint));
        let (outcome, _) = run_streaming_session(config, Some(warm)).await;
        assert_eq!(outcome.text, "你好世界");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        assert_eq!(keeper.await.unwrap(), Some(Duration::ZERO), "建连失败回报存活 0");
    }

    #[tokio::test]
    async fn 预热保活_槽被丢弃就关连接_服务端断开回报存活时长() {
        use futures_util::StreamExt;

        // 槽被丢弃（设置变了）：保活任务关掉连接、不回报
        let (endpoint, accepted) = stub_doubao(vec![StubConn::Alive]).await;
        let (claim_tx, claim_rx) = oneshot::channel::<WarmSender>();
        let keeper = tokio::spawn(keep_warm(stub_config(endpoint), claim_rx));
        tokio::time::timeout(Duration::from_secs(2), async {
            while accepted.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("预热应握上手");
        drop(claim_tx);
        assert_eq!(tokio::time::timeout(Duration::from_secs(3), keeper).await.unwrap().unwrap(), None);

        // 服务端握手后马上断开：回报存活时长（很短，Actor 据此退避）
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _ = ws.close(None).await;
            while ws.next().await.is_some() {}
        });
        let (_claim_tx, claim_rx) = oneshot::channel::<WarmSender>();
        let lived = tokio::time::timeout(Duration::from_secs(3), keep_warm(stub_config(endpoint), claim_rx))
            .await
            .expect("断开后保活任务应结束")
            .expect("断开要回报");
        assert!(lived < WARM_HEALTHY);
    }

    #[test]
    fn 预热连续失败_重试间隔翻倍并封顶() {
        assert_eq!(warm_backoff(1), WARM_TICK);
        assert_eq!(warm_backoff(2), WARM_TICK * 2);
        assert_eq!(warm_backoff(3), WARM_TICK * 4);
        assert_eq!(warm_backoff(10), WARM_RETRY_MAX);
        assert_eq!(warm_backoff(u32::MAX), WARM_RETRY_MAX);
        // 回执超时要盖得住正常回执（约 0.35 秒），又不能比重新握手还久
        assert!(WARM_ACK_TIMEOUT > Duration::from_millis(700) && WARM_ACK_TIMEOUT < WARM_CONNECT_WAIT);
    }
    #[test]
    fn 按住录音_按下开始_松开收尾() {
        assert_eq!(record_hotkey_step(Record, Pressed, Phase::Idle, false), RecordHotkeyStep::ResumeOrStart);
        assert_eq!(
            record_hotkey_step(Record, Pressed, Phase::Recording, true),
            RecordHotkeyStep::ResumeOrStart,
            "缓冲里重新按下 / 自动重复"
        );
        assert_eq!(record_hotkey_step(Record, Released, Phase::Recording, true), RecordHotkeyStep::Release);
        assert_eq!(record_hotkey_step(Record, Released, Phase::Connecting, true), RecordHotkeyStep::Release);
    }

    #[test]
    fn 点按录音_按一下开始_再按一下结束_松开不管() {
        assert_eq!(
            record_hotkey_step(RecordToggle, Pressed, Phase::Idle, false),
            RecordHotkeyStep::Start { held: false }
        );
        assert_eq!(record_hotkey_step(RecordToggle, Released, Phase::Recording, false), RecordHotkeyStep::Ignore);
        assert_eq!(record_hotkey_step(RecordToggle, Pressed, Phase::Recording, false), RecordHotkeyStep::Stop);
        assert_eq!(record_hotkey_step(RecordToggle, Pressed, Phase::Connecting, false), RecordHotkeyStep::Stop);
        assert_eq!(
            record_hotkey_step(RecordToggle, Pressed, Phase::Finalizing, false),
            RecordHotkeyStep::Start { held: false },
            "收尾中按下是接着录，不能吞掉"
        );
        assert_eq!(
            record_hotkey_step(RecordToggle, Pressed, Phase::Optimizing, false),
            RecordHotkeyStep::Start { held: false }
        );
    }

    #[test]
    fn 两种录音键混用_任一键都能结束点按录音_松开只收尾按住录音() {
        // 点按开始的录音里按一下按住键：按下即结束，随后的松开不再触发任何事
        assert_eq!(record_hotkey_step(Record, Pressed, Phase::Recording, false), RecordHotkeyStep::Stop);
        assert_eq!(record_hotkey_step(Record, Released, Phase::Finalizing, false), RecordHotkeyStep::Ignore);
        assert_eq!(record_hotkey_step(Record, Released, Phase::Recording, false), RecordHotkeyStep::Ignore);
        // 按住开始的录音里点一下点按键：同样结束
        assert_eq!(record_hotkey_step(RecordToggle, Pressed, Phase::Recording, true), RecordHotkeyStep::Stop);
        // 非录音动作不归这里管
        assert_eq!(record_hotkey_step(ClipboardPanel, Pressed, Phase::Idle, false), RecordHotkeyStep::Ignore);
    }

    #[test]
    fn 录音取消绑定_只在非_idle_相位启用() {
        let held = ModSet::new(false, false, true, true);
        assert_eq!(cancel_binding_modifiers(Phase::Idle, held), None);
        assert_eq!(cancel_binding_modifiers(Phase::Connecting, held), Some(held));
        assert_eq!(cancel_binding_modifiers(Phase::Recording, held), Some(held));
        assert_eq!(
            cancel_binding_modifiers(Phase::Finalizing, held),
            Some(ModSet::default()),
            "收尾阶段已松开录音快捷键，单按 Esc 就要能取消"
        );
        assert_eq!(
            cancel_binding_modifiers(Phase::Optimizing, held),
            Some(ModSet::default()),
            "优化阶段不再按着录音快捷键，Esc 保持无修饰键"
        );
    }

    #[test]
    fn 新录音启动失败_保留正在进行的优化() {
        assert_eq!(start_failure_phase(true), Phase::Optimizing);
        assert_eq!(start_failure_phase(false), Phase::Idle);
    }

    #[test]
    fn 录音与优化会话号独立自增_连续选区优化不会撞号() {
        let mut recording = 0;
        let mut optimization = 0;

        assert_eq!(next_session_id(&mut recording), 1);
        assert_eq!(next_session_id(&mut optimization), 1, "两类会话各自从 1 开始");
        assert_eq!(next_session_id(&mut recording), 2);
        assert_eq!(next_session_id(&mut optimization), 2, "优化选中文本不推进录音会话号");
        assert_eq!(next_session_id(&mut optimization), 3);
        assert_eq!(next_session_id(&mut optimization), 4);
    }

    #[test]
    fn 多段切段_一次来多少采样都切成同样的分段() {
        let second = voiced_second();
        let mut whole = [second.clone(), second.clone(), second.clone(), vec![0; 24_000], second.clone()].concat();
        whole.extend_from_slice(&second[..100]);
        let cut = |batch: usize| {
            let (writer, audio) = capture_channel();
            let mut segmenter = att_core::audio::Segmenter::new(-50.0, 0.8);
            let (mut segments, mut fed) = (Vec::new(), 0);
            for chunk in whole.chunks(batch) {
                writer.append(chunk);
                let ready = audio.len() - (audio.len() - fed) % SEGMENT_FEED_SAMPLES;
                segments.extend(cut_segments(&audio, fed, ready, &mut segmenter));
                fed = ready;
            }
            segments.extend(cut_segments(&audio, fed, audio.len(), &mut segmenter));
            segments.extend(segmenter.finish());
            segments
        };
        let segments = cut(320);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments.concat(), whole, "分段首尾相接，不丢不重");
        assert_eq!(cut(317), segments);
        assert_eq!(cut(50_000), segments);
    }

    fn pcm(samples: &[i16]) -> Pcm {
        let (writer, audio) = capture_channel();
        writer.append(samples);
        audio.snapshot()
    }

    #[test]
    fn 接着录_几截采样按先后相接() {
        let take = |samples: &[i16], cancelled| SessionOutcome {
            samples: pcm(samples),
            text: String::new(),
            error: None,
            cancelled,
        };
        let merged = merge_outcomes([take(&[1, 2, 3], false), take(&[9], true), take(&[4, 5], false)]);
        assert_eq!(merged.samples.to_vec(), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn 识别为空只有超过三秒才保存失败记录() {
        assert!(!should_record_empty_transcript(MIN_DURATION_SECONDS));
        assert!(!should_record_empty_transcript(2.9));
        assert!(!should_record_empty_transcript(3.0));
        assert!(should_record_empty_transcript(10.0));
    }

    #[test]
    fn 语音改写录音时_esc_取消绑定跟随语音改写热键() {
        let mut settings = att_core::settings::UserSettings::with_platform(att_core::Platform::Macos);
        settings.hotkeys.iter_mut().find(|b| b.action == VoiceRewriteSelection).unwrap().enabled = true;
        settings.hotkeys.iter_mut().find(|b| b.action == VoiceRewriteSelection).unwrap().modifiers =
            ModSet::new(true, true, false, false);
        assert_eq!(
            start_cancel_modifiers(&settings, true),
            ModSet::new(true, true, false, false),
            "语音改写应使用自己的修饰键，不能沿用按住录音"
        );
        assert_eq!(
            start_cancel_modifiers(&settings, false),
            settings.binding_of(Record).unwrap().modifiers,
            "普通录音仍跟随按住录音"
        );
    }

    #[test]
    fn 录音状态_asr使用中判定覆盖采集与收尾() {
        for phase in ["connecting", "recording", "finalizing"] {
            assert!(recording_state_uses_asr(&json!({ "phase": phase })), "{phase}");
        }
        for phase in ["idle", "optimizing", "completed", "cancelled", "error"] {
            assert!(!recording_state_uses_asr(&json!({ "phase": phase })), "{phase}");
        }
    }

    #[test]
    fn 松开缓冲_吸收修饰键闪断_且不把缓冲算进录音时长() {
        // 实测按住 ⌘⌥ 时 ⌘ 闪断 213ms：缓冲要盖得住，又不能长到让正常松开明显变慢
        assert!(HOLD_RELEASE_GRACE > Duration::from_millis(213) && HOLD_RELEASE_GRACE <= Duration::from_millis(400));

        // 短按 144ms：缓冲到点（多收了 250ms）时仍按松开那一刻算，照样是误触
        let started = Instant::now();
        let released = started + Duration::from_millis(144);
        let recorded = recorded_until(started, Some(released), released + HOLD_RELEASE_GRACE);
        assert_eq!(recorded, Duration::from_millis(144));
        assert!(recorded.as_secs_f64() < MIN_DURATION_SECONDS);
        assert_eq!(quiet_end_reason(recorded, true), Some("录音时间过短"));

        // 不经缓冲（UI 停止、识别失败）按当前时刻算
        let now = started + Duration::from_secs(2);
        assert_eq!(recorded_until(started, None, now), Duration::from_secs(2));
    }

    fn part(samples: usize, text: &str, error: Option<&str>, cancelled: bool) -> SessionOutcome {
        SessionOutcome {
            samples: pcm(&vec![1; samples]),
            text: text.into(),
            error: error.map(str::to_string),
            cancelled,
        }
    }

    /// 一个处在收尾中的会话。
    fn finalizing(id: u64, shown: &str) -> Active {
        let live_text = LiveText::default();
        live_text.show(shown);
        Active {
            id,
            mode: Mode::Streaming,
            capture: None,
            cancel: None,
            muted_by_us: false,
            heard: Arc::default(),
            live: Arc::default(),
            quiet_end: None,
            timed_out: false,
            user_cancelled: false,
            multi_drain_budget: None,
            multi_drain_policy: None,
            pending_release: None,
            held: true,
            voice_rewrite_selection: None,
            started: Instant::now(),
            stopped_at: None,
            asr: AsrInfo { provider: "doubao_asr", label: "豆包语音", language: "zh".into() },
            captured: capture_channel().1,
            focus_target: None,
            _model_gate: None,
            earlier: Vec::new(),
            outcome: None,
            live_text: Arc::new(live_text),
        }
    }

    #[test]
    fn 助手只接受明确结束且完整的语音指令() {
        let mut active = finalizing(7, "");
        let mut outcome = SessionOutcome {
            samples: pcm(&voiced_second()),
            text: " 帮我总结  ".into(),
            error: None,
            cancelled: false,
        };
        assert!(assistant_instruction(&active, &outcome).is_err(), "设备自行中断");
        active.stopped_at = Some(Instant::now());
        assert_eq!(assistant_instruction(&active, &outcome), Ok(Some("帮我总结")));
        outcome.error = Some("转写不完整".into());
        assert!(assistant_instruction(&active, &outcome).is_err());
        outcome.error = None;
        active.timed_out = true;
        assert!(assistant_instruction(&active, &outcome).is_err());
        active.timed_out = false;
        outcome.samples = pcm(&vec![0; 16000]);
        assert!(assistant_instruction(&active, &outcome).is_err());
        active.user_cancelled = true;
        assert_eq!(assistant_instruction(&active, &outcome), Ok(None));
    }

    #[test]
    fn 接着录_几截按先后拼成一段_误触的那截不计入() {
        let merged = merge_outcomes([
            part(3, "看看这两个需求。", None, false),
            part(2, "", None, true),
            part(4, "一个是丢字", Some("识别超时"), false),
            part(1, "", Some("识别超时"), false),
        ]);
        assert_eq!(merged.samples.len(), 8);
        assert_eq!(merged.text, "看看这两个需求。一个是丢字");
        assert_eq!(merged.error.as_deref(), Some("识别超时"), "相同原因只报一次");
        assert!(!merged.cancelled);
    }

    #[test]
    fn 接着录_前一截留在后台识别_连按多次按先后排() {
        let mut second = finalizing(2, "第二截");
        second.earlier = into_earlier_parts(finalizing(1, "第一截，"));
        assert_eq!(continued_text(&second), "第一截，第二截");
        let parts = into_earlier_parts(second);
        assert_eq!(parts.iter().map(|part| part.id).collect::<Vec<_>>(), [1, 2]);
        assert!(parts.iter().all(|part| part.outcome.is_none()), "都还在等识别结果");
        assert_eq!(earlier_text(&parts), "第一截，第二截");
    }

    #[test]
    fn 接着录_前一截是误触或已取消_不等它也不带它的字() {
        let mut quiet = finalizing(1, "");
        quiet.quiet_end = Some("录音时间过短");
        assert!(can_continue(&quiet) && continued_from_nothing(&quiet));
        assert!(into_earlier_parts(quiet).is_empty());

        let mut cancelled = finalizing(3, "不要的话");
        cancelled.earlier = into_earlier_parts(finalizing(2, "也不要"));
        cancelled.user_cancelled = true;
        assert!(continued_from_nothing(&cancelled));
        assert!(into_earlier_parts(cancelled).is_empty(), "取消的是整段录音");

        // 接着录的那截只是误触：前面的仍要保留
        let mut tapped = finalizing(5, "");
        tapped.earlier = into_earlier_parts(finalizing(4, "要留下的话"));
        tapped.quiet_end = Some("录音时间过短");
        assert!(!continued_from_nothing(&tapped));
        assert_eq!(continued_text(&tapped), "要留下的话");
        assert_eq!(into_earlier_parts(tapped).len(), 1);
    }

    #[test]
    fn 接着录_微信输入法与语音改写除外() {
        let mut wetype = finalizing(1, "你好");
        wetype.asr.provider = "wetype_asr";
        assert!(!can_continue(&wetype), "输入法里同时只能有一场流式会话");
        let mut rewrite = finalizing(1, "你好");
        rewrite.voice_rewrite_selection = Some(super::RewriteTarget::preview("原文"));
        assert!(!can_continue(&rewrite));
    }

    #[test]
    fn 只有普通听写能流式写入输入框() {
        use super::{OptimizeSource, RewriteTarget};
        let target = RewriteTarget::preview("  x\r\n");
        let selection = OptimizeSource::Selection(target.clone());
        let voice = OptimizeSource::VoiceRewriteSelection { instruction: "改写".into(), selection: target };
        for auto in [false, true] {
            assert_eq!(OptimizeSource::Recording.stream_input(auto), auto);
            assert!(!selection.stream_input(auto));
            assert!(!voice.stream_input(auto));
        }
    }

    #[test]
    fn 接着录_实时文字垫着前一截_定稿到了就换掉() {
        let live = LiveText::after("看看这两个须求".into());
        assert_eq!(live.show("一个是丢字"), "看看这两个须求一个是丢字");
        live.set_before("看看这两个需求。".into());
        assert_eq!(live.show("一个是丢字的问题"), "看看这两个需求。一个是丢字的问题");
        assert_eq!(live.current(), "一个是丢字的问题");
    }

    #[test]
    fn 看门狗取消的那截按超时保存_用户取消的不算() {
        assert_eq!(
            settle_timeout(part(1, "半截", None, true), true).error.as_deref(),
            Some("识别超时，未等到识别结果")
        );
        assert!(!settle_timeout(part(1, "半截", None, true), true).cancelled);
        assert!(settle_timeout(part(1, "半截", None, true), false).cancelled);
    }

    #[test]
    fn 语音改写_松开缓冲内重新按下时继续本段() {
        let released = Instant::now() - Duration::from_millis(100);
        assert!(voice_rewrite_can_resume(Phase::Recording, true, true, Some(released)));
        assert!(
            !voice_rewrite_can_resume(
                Phase::Recording,
                true,
                true,
                Some(Instant::now() - HOLD_RELEASE_GRACE - Duration::from_millis(1))
            ),
            "缓冲已经过期时不能继续，应交给到点收尾"
        );
        assert!(!voice_rewrite_can_resume(Phase::Recording, true, false, Some(released)));
        assert!(!voice_rewrite_can_resume(Phase::Finalizing, true, true, Some(released)));
    }

    #[test]
    fn 短按与没说话_松开即安静结束不进转写() {
        // 短按：按键声把电平顶过阈值也算误触
        assert_eq!(quiet_end_reason(Duration::from_millis(150), true), Some("录音时间过短"));
        assert_eq!(quiet_end_reason(Duration::from_millis(150), false), Some("录音时间过短"));
        assert_eq!(quiet_end_reason(Duration::from_secs(3), false), Some("没有检测到说话"));
        assert_eq!(quiet_end_reason(Duration::from_secs(3), true), None);
    }

    #[test]
    fn 语音改写_没说话时明确说原文未动_记录是要求加原文() {
        assert_eq!(quiet_end_message("没有检测到说话", true), "没有听到改写要求，选中文字未改动");
        assert_eq!(quiet_end_message("录音时间过短", true), "按键时间过短，选中文字未改动");
        assert_eq!(quiet_end_message("没有检测到说话", false), "没有检测到说话");
        assert_eq!(
            compose_voice_rewrite_raw_text("  改成更正式的语气\n", "这个方案\n大概可以。"),
            "改写要求：改成更正式的语气\n\n原文：\n这个方案\n大概可以。"
        );
    }

    #[test]
    fn 看门狗强制收尾_取消与安静结束不算识别超时() {
        assert!(counts_as_timeout(None, false));
        assert!(!counts_as_timeout(None, true));
        assert!(!counts_as_timeout(Some("没有检测到说话"), false));
    }

    /// 百炼桩的一条连接：每个音频包回中间稿，第 5 包回第一句定稿（到 400ms）。
    #[derive(Clone, Copy)]
    enum QwenConn {
        /// 第 7 包之后断线
        DropMidway,
        /// 正常说完：`finish-task` 后回末句定稿与结束事件
        Says(&'static str),
        /// 任务启动失败
        Reject,
    }

    async fn stub_qwen(scripts: Vec<QwenConn>) -> (StreamingConfig, Arc<Mutex<Vec<Vec<i16>>>>) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let samples = received.clone();
        tokio::spawn(async move {
            for index in 0.. {
                let Ok((stream, _)) = listener.accept().await else { return };
                let script = scripts[index.min(scripts.len() - 1)];
                samples.lock().unwrap().push(Vec::new());
                let samples = samples.clone();
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let event = |name: &str| json!({"header":{"event":name},"payload":{}});
                    let sentence = |text: &str, end: Option<i64>| {
                        json!({"header":{"event":"result-generated"},"payload":{"output":{"sentence":{
                            "sentence_id":1,"text":text,"begin_time":0,"end_time":end,"sentence_end":end.is_some()
                        }}}})
                    };
                    let mut packets = 0;
                    while let Some(Ok(message)) = ws.next().await {
                        let replies = match message {
                            Message::Text(text) if text.contains("run-task") => {
                                assert!(text.contains("qwen-audio-4-asr-streaming"));
                                match script {
                                    QwenConn::Reject => vec![json!({"header":{
                                        "event":"task-failed","error_code":"InvalidApiKey",
                                        "error_message":"bad key sk-test-key-123456"
                                    }})],
                                    _ => vec![event("task-started")],
                                }
                            }
                            Message::Text(_) => match script {
                                QwenConn::Says(text) => vec![sentence(text, Some(500)), event("task-finished")],
                                _ => return,
                            },
                            Message::Binary(data) => {
                                packets += 1;
                                samples.lock().unwrap()[index]
                                    .extend(data.as_chunks::<2>().0.iter().map(|p| i16::from_le_bytes(*p)));
                                match script {
                                    QwenConn::DropMidway if packets > 6 => return,
                                    QwenConn::DropMidway if packets == 5 => vec![sentence("第一句。", Some(400))],
                                    QwenConn::DropMidway if packets > 5 => vec![],
                                    _ => vec![sentence("第", None)],
                                }
                            }
                            _ => vec![],
                        };
                        for reply in replies {
                            let _ = ws.send(Message::text(reply.to_string())).await;
                        }
                    }
                });
            }
        });
        let config = qwen4::Qwen4Config {
            api_key: "sk-test-key-123456".into(),
            workspace_id: "ws-test".into(),
            region: qwen4::DEFAULT_REGION.into(),
            endpoint_override: Some(format!("ws://{address}")),
        };
        (StreamingConfig::Qwen4(config), received)
    }

    #[tokio::test]
    async fn 百炼流式_中途断线_从定稿句末续传_不丢不重() {
        let (config, received) = stub_qwen(vec![QwenConn::DropMidway, QwenConn::Says("第二句。")]).await;
        let audio = voiced_second();
        let (outcome, stopped, texts) =
            speak_with(config, &[audio.clone(), audio.clone()], Duration::from_millis(20)).await;
        assert!(!stopped, "断线不能叫停录音");
        assert_eq!(outcome.text, "第一句。第二句。");
        assert_eq!(outcome.error, None);
        assert_eq!(texts[0], "第");
        assert_eq!(received.lock().unwrap()[1], audio.repeat(2)[6400..], "从 400ms 的句末补发");
    }

    #[tokio::test]
    async fn 百炼流式_一直断线_保留已有文字并给出原因() {
        let (config, _) = stub_qwen(vec![QwenConn::DropMidway, QwenConn::Reject]).await;
        let (outcome, stopped, _) =
            speak_with(config, &[voiced_second(), voiced_second()], Duration::from_millis(50)).await;
        assert!(stopped, "鉴权失败不再重连，当场叫停");
        assert_eq!(outcome.text, "第一句。");
        // 有 error 即按「识别不完整」收尾：不自动输入，也不改写选区
        let error = outcome.error.unwrap();
        assert!(error.contains("百炼鉴权失败"), "{error}");
        assert!(!error.contains("sk-test-key"), "{error}");
        assert_eq!(outcome.samples.len(), 32_000);
    }

    #[test]
    fn 流式编排_豆包与_windows_微信输入法接受_批量引擎明确拒绝() {
        let doubao = stt::Engine::Doubao(doubao::DoubaoConfig {
            api_key: "test".into(),
            resource_id: "volc.bigasr.sauc.duration".into(),
            endpoint: "wss://example.invalid".into(),
            end_window_size: 800,
            hotwords: Vec::new(),
        });
        assert!(matches!(streaming_config_for(&doubao, Mode::Streaming), Ok(Some(StreamingConfig::Doubao(_)))));
        assert!(matches!(streaming_config_for(&doubao, Mode::Batch), Ok(None)));

        let chatgpt = stt::Engine::ChatGpt(stt::chatgpt::ChatGptConfig {
            api_key: "test".into(),
            endpoint: "https://example.invalid".into(),
            timeout: Duration::from_secs(30),
        });
        let error = streaming_config_for(&chatgpt, Mode::Streaming).unwrap_err();
        assert!(error.contains("暂不支持流式"), "{error}");

        #[cfg(windows)]
        {
            let wetype = stt::Engine::WeType(stt::wetype::WetypeConfig { pid: None, timeout: Duration::from_secs(60) });
            assert!(matches!(streaming_config_for(&wetype, Mode::Streaming), Ok(Some(StreamingConfig::WeType(_)))));
        }
    }

    #[test]
    fn 识别不完整_保留文字并提示实际引擎和选区状态() {
        for (label, warning, rewrite) in [
            ("豆包语音", doubao::INCOMPLETE_WARNING, false),
            ("豆包输入法语音", "连接中断", true),
            ("本地 Whisper", "第 2 段失败", true),
            ("微信输入法语音", "等待超时", false),
        ] {
            let state = incomplete_state(label, "半截", warning, rewrite, json!({"audio_path":"a.flac"}));
            let message = state["message"].as_str().unwrap();
            assert!(message.contains(label) && message.contains(warning));
            assert!(message.contains(if rewrite { "选中文字未改动" } else { "未自动输出" }));
            assert_eq!(state["degraded"], true);
            assert_eq!(state["pasted"], false);
            assert_eq!(state["copied"], false);
            assert_eq!(state["text"], "半截");
        }
    }

    #[test]
    fn 收尾看门狗上限_覆盖各引擎自身超时() {
        let timeout = Duration::from_secs(120);
        // 流式：松开后重连窗口 10 + 建连 10 + 末包 6 + 关闭 2 + 补识别 30/2 + 余量 15
        assert_eq!(
            finalize_budget(Mode::Streaming, Duration::from_secs(30), timeout, BatchPlan::Single),
            Duration::from_secs(58)
        );
        // 多段：分段总等待 120 + 余量
        assert_eq!(
            finalize_budget(Mode::Multi, Duration::from_secs(30), timeout, BatchPlan::Single),
            Duration::from_secs(135)
        );
        // 单段：ChatGPT 的超时设置与豆包按时长加时取大
        assert_eq!(
            finalize_budget(Mode::Batch, Duration::from_secs(30), timeout, BatchPlan::Single),
            Duration::from_secs(135)
        );
        assert_eq!(
            finalize_budget(Mode::Batch, Duration::from_secs(600), timeout, BatchPlan::Single),
            Duration::from_secs(333)
        );
        // 微信输入法流式：按设置的单次请求超时（最低 30 秒）+ 关闭开销 + 余量
        assert_eq!(
            finalize_budget_for_provider(
                Mode::Streaming,
                "wetype_asr",
                Duration::from_secs(30),
                Duration::from_secs(90),
                BatchPlan::Single
            ),
            Duration::from_secs(107)
        );
    }

    #[test]
    fn 收尾看门狗_deepseek长录音按串行块数放大预算() {
        let attempts = att_core::stt::deepseek::MAX_ATTEMPTS_PER_CHUNK as u64;
        // 600 / 1800 / 7200 秒分别切成 6 / 16 / 63 块，最坏每块尝试 3 次、每次等满 120 秒
        for (seconds, chunks) in [(600u64, 6usize), (1800, 16), (7200, 63)] {
            let recorded = Duration::from_secs(seconds);
            let (timeout, plan) = batch_plan("deepseek_asr", recorded, 120, 30, 120, 60);
            assert_eq!(timeout, Duration::from_secs(120), "{seconds} 秒");
            assert_eq!(plan, BatchPlan::DeepSeek { chunks }, "{seconds} 秒");
            let budget = finalize_budget(Mode::Batch, recorded, timeout, plan);
            assert_eq!(budget, Duration::from_secs(chunks as u64 * 120 * attempts) + WATCHDOG_SLACK);
            assert!(budget >= timeout * (chunks as u32 * attempts as u32) + WATCHDOG_SLACK);
        }
        // 旧公式（max(单块超时, 豆包开销 + recorded/2)）600 秒只有 333 秒，挡不住 6 块串行
        assert_eq!(
            finalize_budget(Mode::Batch, Duration::from_secs(600), Duration::from_secs(120), BatchPlan::Single),
            Duration::from_secs(333)
        );
    }

    #[test]
    fn 收尾看门狗_deepseek短录音按尝试次数放大_其他引擎预算不变() {
        let attempts = att_core::stt::deepseek::MAX_ATTEMPTS_PER_CHUNK as u64;
        let (timeout, plan) = batch_plan("deepseek_asr", Duration::from_secs(30), 120, 30, 120, 60);
        assert_eq!(timeout, Duration::from_secs(120));
        assert_eq!(plan, BatchPlan::DeepSeek { chunks: 1 });
        assert_eq!(
            finalize_budget(Mode::Batch, Duration::from_secs(30), timeout, plan),
            Duration::from_secs(120 * attempts) + WATCHDOG_SLACK
        );

        // 单块超时按 deepseek_config 的实际范围（10～600 秒）取，预算不能跟着越界设置无限放大
        let (timeout, plan) = batch_plan("deepseek_asr", Duration::from_secs(30), 900, 30, 120, 60);
        assert_eq!(timeout, Duration::from_secs(600));
        assert_eq!(
            finalize_budget(Mode::Batch, Duration::from_secs(30), timeout, plan),
            Duration::from_secs(600 * attempts) + WATCHDOG_SLACK
        );

        let (timeout, plan) = batch_plan("wetype_asr", Duration::from_secs(30), 120, 30, 120, 90);
        assert_eq!(timeout, Duration::from_secs(90));
        assert_eq!(plan, BatchPlan::Single);
    }

    #[test]
    fn 收尾看门狗_豆包网页按实时推流与游客会话数放大预算() {
        let (timeout, plan) = batch_plan("doubao_web_asr", Duration::from_secs(600), 120, 30, 120, 60);
        assert_eq!(timeout, Duration::from_secs(30));
        assert_eq!(plan, BatchPlan::DoubaoWeb { sessions: 1 });
        let budget = finalize_budget(Mode::Batch, Duration::from_secs(600), timeout, plan);
        assert_eq!(budget, Duration::from_secs(797), "600 秒音频按实时推流 + 单会话控制开销");
        assert!(budget > Duration::from_secs(600));

        // 超过 13 分钟会再启动新的游客会话；预算必须覆盖每段各自的初始化、握手和四个控制等待。
        let (timeout, plan) = batch_plan("doubao_web_asr", Duration::from_secs(1800), 120, 30, 120, 60);
        assert_eq!(plan, BatchPlan::DoubaoWeb { sessions: 3 });
        assert_eq!(finalize_budget(Mode::Batch, Duration::from_secs(1800), timeout, plan), Duration::from_secs(2361));
    }

    #[test]
    fn 多段预算_豆包网页覆盖实时推流与四个控制等待() {
        let config = att_core::stt::doubao_web::DoubaoWebConfig::from_seconds(30);
        let engine = att_core::stt::Engine::DoubaoWeb(config.clone());
        let policy = MultiDrainPolicy::for_engine(&engine, MULTI_DRAIN_DEFAULT_FALLBACK);
        let expected = att_core::stt::doubao_web::estimated_timeout(
            &config,
            Duration::from_secs_f64(att_core::audio::MAX_SEGMENT_SECONDS),
        ) + WATCHDOG_SLACK;
        assert_eq!(policy.segment_timeout, expected);
        assert!(policy.segment_timeout > Duration::from_secs_f64(att_core::audio::MAX_SEGMENT_SECONDS));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn 多段识别_二十段并发不超过二_结果仍按原始段序拼接() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::sync::Semaphore;

        let semaphore = Arc::new(Semaphore::new(MULTI_TRANSCRIBE_CONCURRENCY));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (result_tx, mut result_rx) = tokio::sync::mpsc::unbounded_channel();
        for index in 0..20 {
            let (semaphore, result_tx) = (semaphore.clone(), result_tx.clone());
            let (active, peak) = (active.clone(), peak.clone());
            spawn_multi_segment(index, semaphore, result_tx, Duration::from_secs(2), move || {
                let (active, peak) = (active.clone(), peak.clone());
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(att_core::stt::BatchTranscript { text: format!("第 {} 段", index + 1), warning: None })
                }
            });
        }
        drop(result_tx);

        let mut texts = vec![None; 20];
        for _ in 0..20 {
            let (index, result) = tokio::time::timeout(Duration::from_secs(2), result_rx.recv())
                .await
                .expect("等待分段识别结果超时")
                .expect("分段结果通道提前关闭");
            texts[index] = Some(result);
        }

        assert_eq!(peak.load(Ordering::SeqCst), MULTI_TRANSCRIBE_CONCURRENCY, "应恰好用满并发上限，而不是退化成串行");
        assert!(peak.load(Ordering::SeqCst) <= MULTI_TRANSCRIBE_CONCURRENCY, "同时在途的分段识别任务超过上限");
        let expected = (1..=20).map(|index| format!("第 {index} 段")).collect::<Vec<_>>().join("\n\n");
        assert_eq!(join_multi_texts(&texts), expected, "分段完成顺序不能影响最终拼接顺序");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn 多段积压超过一百二十秒_动态预算仍拼接全部尾段() {
        use std::sync::Arc;
        use tokio::sync::Semaphore;

        // 用毫秒缩放：三轮分段约 300ms 完成，旧的 120ms 兜底会丢掉后两轮；
        // 单段预算放大到 2s，给并行测试调度留足余量。
        let policy = MultiDrainPolicy { segment_timeout: Duration::from_secs(2), fallback: Duration::from_millis(120) };
        let budget = policy.budget(6);
        assert_eq!(budget, Duration::from_secs(6) + MULTI_DRAIN_SCHEDULING_SLACK, "6 段、并发 2 必须给三轮单段超时");

        let semaphore = Arc::new(Semaphore::new(MULTI_TRANSCRIBE_CONCURRENCY));
        let (result_tx, mut result_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut tasks = Vec::new();
        for index in 0..6 {
            tasks.push(spawn_multi_segment(
                index,
                semaphore.clone(),
                result_tx.clone(),
                policy.segment_timeout,
                move || async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Ok(att_core::stt::BatchTranscript { text: format!("第 {} 段", index + 1), warning: None })
                },
            ));
        }
        drop(result_tx);

        let deadline = tokio::time::Instant::now() + budget;
        let mut texts = vec![None; 6];
        while texts.iter().any(Option::is_none) {
            let (index, result) = tokio::time::timeout_at(deadline, result_rx.recv())
                .await
                .expect("动态预算内应完成全部积压分段")
                .expect("分段结果通道提前关闭");
            texts[index] = Some(result);
        }
        abort_multi_segments(&mut tasks).await;

        let expected = (1..=6).map(|index| format!("第 {index} 段")).collect::<Vec<_>>().join("\n\n");
        assert_eq!(join_multi_texts(&texts), expected);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn 多段取消后_排队任务不再发起识别请求() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;
        use tokio::sync::Semaphore;

        let semaphore = Arc::new(Semaphore::new(MULTI_TRANSCRIBE_CONCURRENCY));
        let calls = Arc::new(AtomicUsize::new(0));
        let (result_tx, _result_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut tasks = Vec::new();
        for index in 0..10 {
            let calls = calls.clone();
            tasks.push(spawn_multi_segment(
                index,
                semaphore.clone(),
                result_tx.clone(),
                Duration::from_secs(5),
                move || async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Ok(att_core::stt::BatchTranscript { text: String::new(), warning: None })
                },
            ));
        }
        drop(result_tx);

        tokio::time::timeout(Duration::from_secs(1), async {
            while calls.load(std::sync::atomic::Ordering::SeqCst) < MULTI_TRANSCRIBE_CONCURRENCY {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("在途分段没有启动");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), MULTI_TRANSCRIBE_CONCURRENCY);

        // 先关闭信号量，避免 abort 释放在途 permit 时，排队任务抢到许可后短暂进入桩函数。
        semaphore.close();
        abort_multi_segments(&mut tasks).await;
        let after_abort = calls.load(std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), after_abort, "取消后排队分段仍调用了 ASR");
        assert_eq!(after_abort, MULTI_TRANSCRIBE_CONCURRENCY);
    }

    #[test]
    fn 多段兜底超时可由环境变量调整且非法值回落默认() {
        assert_eq!(parse_multi_drain_fallback(None), MULTI_DRAIN_DEFAULT_FALLBACK);
        assert_eq!(parse_multi_drain_fallback(Some("300")), Duration::from_secs(300));
        assert_eq!(parse_multi_drain_fallback(Some("0")), MULTI_DRAIN_DEFAULT_FALLBACK);
        assert_eq!(parse_multi_drain_fallback(Some("bad")), MULTI_DRAIN_DEFAULT_FALLBACK);
    }

    #[test]
    fn 多段结果拼接_跳过失败与未完成分段() {
        let segment = |text: &str| att_core::stt::BatchTranscript { text: text.into(), warning: None };
        let texts: Vec<Option<Result<att_core::stt::BatchTranscript, String>>> = vec![
            Some(Ok(segment("第一段"))),
            Some(Err("429".into())),
            None,
            Some(Ok(segment("第四段"))),
            Some(Ok(segment(""))),
        ];
        assert_eq!(join_multi_texts(&texts), "第一段\n\n第四段");
    }

    #[tokio::test]
    async fn deepseek长录音_可控延迟桩内完成且不被收尾预算提前取消() {
        use att_core::llm::testing::{stub_routes, StubRoute};
        use att_core::stt::{deepseek, Engine};

        let (base, mut requests) = stub_routes(vec![
            StubRoute::json("POST /v1/tools/asr", 200, r#"{"text":"片段"}"#).after(Duration::from_millis(30))
        ])
        .await;
        let recorded = Duration::from_secs(600);
        let (timeout, plan) = batch_plan("deepseek_asr", recorded, 120, 30, 120, 60);
        assert_eq!(plan, BatchPlan::DeepSeek { chunks: 6 });
        let budget = finalize_budget(Mode::Batch, recorded, timeout, plan);
        assert_eq!(budget, Duration::from_secs(6 * 120 * deepseek::MAX_ATTEMPTS_PER_CHUNK as u64) + WATCHDOG_SLACK);

        let config = deepseek::DeepSeekConfig {
            api_key: "sk-test-123456".into(),
            endpoint: format!("{base}/v1/tools/asr"),
            timeout,
        };
        // 600 秒 16k 单声道 → 6 块；桩每块延迟 30ms，按块串行应远早于看门狗预算完成
        let samples = vec![0i16; 600 * deepseek::SAMPLE_RATE];
        let transcript = tokio::time::timeout(budget, Engine::DeepSeek(config).transcribe_pcm("zh", &samples))
            .await
            .expect("长录音被收尾预算提前取消")
            .expect("DeepSeek 桩识别失败");
        assert_eq!(transcript.text.lines().count(), 6, "应按块顺序拼接 6 段文本");
        assert!(transcript.warning.is_none(), "全部分段成功不应有降级原因");

        // 桩依次收到 6 个请求：块与块之间是 await 串行的，不是并发
        let mut count = 0;
        while requests.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, 6);
    }

    #[test]
    fn 处理耗时_从松开算起_不含录音时长() {
        // 实测：流式录了 18s，松开后收尾 0.65s——记录里应是 0.65s，而不是 18.65s
        let started = Instant::now();
        let released = started + Duration::from_secs(18);
        let done = released + Duration::from_millis(650);
        assert!((processing_seconds(Some(released), done) - 0.65).abs() < 1e-9);
        // 没经过停止（麦克风中途断开）：记 0，界面不显示
        assert_eq!(processing_seconds(None, done), 0.0);
        // 时钟不会倒退成负数
        assert_eq!(processing_seconds(Some(done), released), 0.0);
    }

    #[test]
    fn 没听到人声_不输出且悬浮窗提示检查麦克风() {
        // 没有音频（强制收尾带回的空结果）不判定；有音频但全是静音则判定为没听到
        assert!(missing_voice(&[]).is_none());
        assert!(missing_voice(&[&[0; 32_000]]).is_some());

        let mut payload = no_voice_state("Clean.", Value::Null);
        assert_eq!(payload["text"], "", "text 留空：主窗口只弹提示，不当成一次成功的转写");
        assert_eq!(payload["raw_text"], "Clean.");
        payload["phase"] = json!("completed");
        payload["mode"] = json!("streaming");
        let (floating, show) = crate::floating::from_recording_state(&payload).expect("悬浮窗要显示提示");
        assert!(show);
        assert_eq!(floating["phase"], "complete");
        assert_eq!(floating["ok"], false, "按「敗」收起，不报「成」");
        assert_eq!(floating["text"], NO_VOICE_MESSAGE);
    }
}

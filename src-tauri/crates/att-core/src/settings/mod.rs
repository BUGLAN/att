//! 用户设置的读取、归一化与更新。

pub mod hotkey;

#[cfg(test)]
use crate::now_rfc3339;
use crate::storage::json_store;
use crate::Platform;
use hotkey::binding_from_legacy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

pub use hotkey::{HotkeyAction, HotkeyBinding, HotkeySpec, TriggerMode};

/// 读写都要剔除的退役设置键。
pub const RETIRED_SETTINGS_KEYS: &[&str] = &[
    "selection_toolbar_enabled",
    "selection_toolbar_trigger_delay_ms",
    "selection_toolbar_fallback_to_clipboard",
    "selection_toolbar_show_examples",
    "selection_toolbar_auto_add_to_wordbook",
    "clipboard_overlay_trigger",
    "clipboard_overlay_retrigger_action",
    "clipboard_overlay_enter_behavior",
    "clipboard_overlay_auto_focus_search",
    "clipboard_overlay_close_on_click_copy",
    "api_transcribe_allowed_dirs",
    "qwen_asr_dtype",
    "qwen_asr_return_timestamps",
    "qwen_asr_use_forced_aligner",
    "qwen_asr_forced_aligner_model",
];

/// 引擎配置变化时，`settings_put` 释放闲置模型并预加载新模型。
pub const MODEL_RUNTIME_KEYS: &[&str] = &[
    "asr_provider",
    "asr_language",
    "whisper_model",
    "whisper_device",
    "qwen_asr_model",
    "qwen_asr_device",
    "qwen_asr_max_new_tokens",
    "qwen_asr_max_audio_seconds",
    "sense_voice_model",
    "sense_voice_device",
    "sense_voice_use_itn",
    "sense_voice_num_threads",
    "tinyasr_model",
    "doubao_asr_resource_id",
    "doubao_asr_endpoint",
    "doubao_asr_end_window_size",
    "doubao_web_timeout_seconds",
    "doubao_ime_timeout_seconds",
    "chatgpt_asr_endpoint",
    "chatgpt_asr_timeout_seconds",
    "deepseek_asr_endpoint",
    "deepseek_asr_timeout_seconds",
    "qwen4_asr_region",
    "qwen4_asr_workspace_id",
    "wetype_asr_timeout_seconds",
    "wetype_asr_pid",
];

/// 剪贴板悬浮框高度的允许范围（逻辑像素）：再矮放不下卡片内容，再高就挡住大半个屏幕。
pub const CLIPBOARD_PANEL_HEIGHT_RANGE: (i64, i64) = (200, 480);
/// 剪贴板历史条数上限的最大可设值（0 = 不限）。
pub const CLIPBOARD_MAX_ITEMS_LIMIT: i64 = 100_000;
/// 剪贴板历史保留天数的最大可设值（0 = 永久）。
pub const CLIPBOARD_RETENTION_DAYS_LIMIT: i64 = 3650;
/// 录音音频保留天数的最大可设值（0 = 永久）。
pub const AUDIO_RETENTION_DAYS_LIMIT: i64 = 3650;
/// 剪贴板悬浮框最大宽度的允许范围（逻辑像素）；0 单独表示铺满屏幕。
pub const CLIPBOARD_PANEL_WIDTH_RANGE: (i64, i64) = (720, 3840);

/// 摇动鼠标唤出录音的阈值范围（左右来回的次数）。
pub const MOUSE_SHAKE_ROUNDS_RANGE: (f64, f64) = (0.75, 4.0);
/// 唤出的录音图标等人点击的时长范围（秒）。
pub const MOUSE_SHAKE_HOLD_SECONDS_RANGE: (f64, f64) = (1.0, 30.0);

/// 划词翻译悬浮窗的默认尺寸与最小尺寸（逻辑像素，不含阴影边）；上限取决于当时的屏幕，由窗口层夹取。
pub const TRANSLATE_PANEL_DEFAULT_SIZE: (i64, i64) = (460, 420);
pub const TRANSLATE_PANEL_MIN_SIZE: (i64, i64) = (360, 280);

/// 不自动显示划词图标的应用：`id` 在 macOS 是 bundle id，Windows 是小写的可执行文件名；`name` 只用于展示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedApp {
    pub id: String,
    pub name: String,
}

/// 默认值变更需要升级旧设置时，递增修订号并在 `upgrade_legacy_defaults` 中补充迁移。
pub const SETTINGS_REVISION: i64 = 2;

/// 读取 `data/settings.json` 时为旧配置缺少的字段补默认值。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    // ---- ASR 基础 ----
    pub asr_provider: String,
    // whisper | qwen_asr | sense_voice | tinyasr | doubao_asr | doubao_web_asr | chatgpt_asr | deepseek_asr | qwen4_asr | wetype_asr
    pub asr_language: String, // auto（自动检测）或各引擎支持的语种码，如 zh / en / ja / ko / yue
    /// 本地模型根目录；空值走现有默认查找。仅启动时生效，环境变量 `ATT_MODELS_DIR` 优先。
    #[serde(default)]
    pub models_dir: Option<String>,
    /// 个人词表（热词）：与引擎无关地保存，目前只有豆包会发送（见 `stt::hotwords`）。
    /// 宽容读：结构异常只丢这一项，不能拖垮整份设置
    #[serde(default, deserialize_with = "deserialize_hotwords_lenient")]
    pub asr_hotwords: Vec<String>,
    // ---- Whisper ----
    pub whisper_model: String,
    pub whisper_device: String, // auto | cuda | cpu
    // ---- Qwen3-ASR ----
    pub qwen_asr_model: String,
    pub qwen_asr_device: String,
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub qwen_asr_max_new_tokens: i64,
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub qwen_asr_max_audio_seconds: i64,
    // ---- SenseVoice ----
    pub sense_voice_model: String,
    /// 执行设备：auto | cpu | cuda | coreml（macOS 走 CoreML）。默认 auto（当前等价 CPU）。
    pub sense_voice_device: String,
    pub sense_voice_use_itn: bool,
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub sense_voice_num_threads: i64,
    // ---- TinyASR ----
    /// 模型清单里的取值（`tinyasr-zh` 等），同时决定识别语言
    pub tinyasr_model: String,
    /// 本地模型下载源：`official`（Hugging Face / GitHub Releases）或 `mirror`
    /// （Hugging Face 走 hf-mirror.com；没有镜像的项仍走 GitHub）。旧数据缺字段按官方源。
    pub model_download_source: String,
    /// 本地模型空闲多久自动释放（分钟）；0 = 关闭自动释放。
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub local_model_idle_unload_minutes: i64,
    // ---- 豆包（火山 SAUC）----
    pub doubao_asr_resource_id: String,
    pub doubao_asr_endpoint: String,
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub doubao_asr_end_window_size: i64,
    // ---- 豆包网页匿名语音（无需凭据）----
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub doubao_web_timeout_seconds: i64,
    // ---- 豆包输入法语音（虚拟设备，无需用户凭据）----
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub doubao_ime_timeout_seconds: i64,
    // ---- ChatGPT 听写 ----
    pub chatgpt_asr_endpoint: String,
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub chatgpt_asr_timeout_seconds: i64,
    // ---- DeepSeek 语音识别（在线批量）----
    pub deepseek_asr_endpoint: String,
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub deepseek_asr_timeout_seconds: i64,
    // ---- 百炼 Qwen 4 实时识别（在线流式）----
    /// 地域，取值见 `stt::qwen4::REGIONS`
    pub qwen4_asr_region: String,
    pub qwen4_asr_workspace_id: String,
    // ---- 微信输入法语音（仅 Windows）----
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub wetype_asr_timeout_seconds: i64,
    /// 0 = 自动发现；多个 `wetype_update.exe` 时填具体 PID
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub wetype_asr_pid: i64,
    // ---- 密文（GET 视图替换为 *_set 布尔，明文永不外发）----
    pub doubao_asr_api_key_encrypted: Option<String>,
    pub chatgpt_asr_api_key_encrypted: Option<String>,
    pub deepseek_asr_api_key_encrypted: Option<String>,
    pub qwen4_asr_api_key_encrypted: Option<String>,
    // ---- 行为 ----
    pub pause_audio_on_recording: bool,
    pub auto_optimize: bool,
    pub auto_copy_to_clipboard: bool,
    /// 检查到新版本时自动下载安装包（开启后启动时也会检查一次）；旧数据缺字段 = 关闭
    pub auto_download_updates: bool,
    /// 跟随系统登录项：`true` 时以 `--autostart` 后台启动并只驻留托盘。
    #[serde(default)]
    pub launch_at_login: bool,
    /// Windows 主窗口关闭行为：`tray` 隐藏到托盘，`quit` 直接退出。
    #[serde(default)]
    pub main_window_close_action: String,
    /// 上次运行的应用版本：启动时与当前版本比较，判断是不是「更新后首次启动」（macOS 更新后权限可能失效）。
    /// 只由启动流程写入，不在 PUT 白名单里；旧数据缺字段 = 空串
    pub last_run_version: String,
    /// 剪贴板悬浮框里按回车：`paste` 粘贴到唤起前的应用；`copy` 只复制。
    /// 开关与快捷键存在 `hotkeys` 的 ClipboardPanel 绑定里（enabled 即开关）
    pub clipboard_panel_enter_action: String,
    /// 剪贴板悬浮框高度（逻辑像素，卡片随之缩放），见 [`CLIPBOARD_PANEL_HEIGHT_RANGE`]。
    /// 尺寸两项只由悬浮框拖动写入（[`UserSettings::set_clipboard_panel_size`]），不在 PUT 白名单里：
    /// 设置页保存时会把整份旧设置带回来，若接受这两项会把刚拖好的尺寸覆盖掉
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub clipboard_panel_height: i64,
    /// 剪贴板悬浮框最大宽度（逻辑像素，水平居中）；0 = 铺满屏幕，见 [`CLIPBOARD_PANEL_WIDTH_RANGE`]
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub clipboard_panel_max_width: i64,
    /// 剪贴板悬浮框离屏幕底边的距离（逻辑像素，0 = 贴底）；同样只由悬浮框拖动写入，显示时再按屏幕高度夹取
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub clipboard_panel_bottom_offset: i64,
    /// 剪贴板历史最多保留多少条（0 = 不限，见 [`CLIPBOARD_MAX_ITEMS_LIMIT`]）：超出时删最旧的，置顶和收藏永不自动删除
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub clipboard_max_items: i64,
    /// 剪贴板历史保留天数（0 = 永久，见 [`CLIPBOARD_RETENTION_DAYS_LIMIT`]）：超过天数没再复制过的删除，置顶和收藏除外
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub clipboard_retention_days: i64,
    /// 录音音频保留天数（0 = 永久，见 [`AUDIO_RETENTION_DAYS_LIMIT`]）：超过天数的记录只删音频文件，记录与文字保留；收藏的不删
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub audio_retention_days: i64,
    // ---- 数据面外部访问 ----
    /// 允许外部进程用固定的持久令牌调用数据面（仅回环）；旧数据缺字段 = 关闭。
    pub api_token_enabled: bool,
    /// 持久令牌密文（Fernet）：首次开启时生成，关闭后保留；绝不出现在 GET /api/settings。
    pub api_token_encrypted: Option<String>,
    /// PUT 白名单中的透传字段，按界面选择原样保存。
    pub audio_input_device: Option<String>,
    // ---- 录音 ----
    pub recording_mode: String, // single | multi | streaming
    pub silence_threshold: f64, // 秒
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub silence_level: i64, // dB
    /// 左右摇动鼠标唤出录音图标；旧数据缺字段 = 关闭
    pub mouse_shake_enabled: bool,
    /// 摇几个来回才唤出，见 [`MOUSE_SHAKE_ROUNDS_RANGE`]
    pub mouse_shake_rounds: f64,
    /// 唤出后多少秒不点就自动消失，见 [`MOUSE_SHAKE_HOLD_SECONDS_RANGE`]
    pub mouse_shake_hold_seconds: f64,
    // ---- 提示词 ----
    /// 只保存用户修改过的技能选项。名称和提示词仍由预设库管理。
    pub skills: HashMap<String, crate::skills::SkillConfig>,
    pub default_preset_id: Option<String>,
    pub last_used_preset_id: Option<String>,
    /// 「优化选中文本」用的预设；None = 跟随 `default_preset_id`
    pub rewrite_preset_id: Option<String>,
    // ---- 划词翻译（快捷键与开关存在 `hotkeys` 的 TranslateSelection 绑定里）----
    /// 选中文字后自动显示「譯」图标；旧数据缺字段 = 关闭
    pub translate_icon_enabled: bool,
    pub assistant: crate::assistant::AssistantSettings,
    /// 翻译用的模型；None = 跟随 LLM 服务的默认模型
    pub translate_model_id: Option<String>,
    /// 默认模式：`learn` 学习解读 | `quick` 快速翻译
    pub translate_mode: String,
    /// 源语言：`auto` 或 [`crate::translate::LANGUAGES`] 里的语种码
    pub translate_source_lang: String,
    pub translate_target_lang: String,
    pub translate_explain_lang: String,
    /// 不自动显示图标的应用（快捷键仍可用）
    #[serde(default, deserialize_with = "deserialize_excluded_apps_lenient")]
    pub translate_excluded_apps: Vec<ExcludedApp>,
    /// 悬浮窗尺寸，只由拖动写入（[`UserSettings::set_translate_panel_size`]），不在 PUT 白名单里
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub translate_panel_width: i64,
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub translate_panel_height: i64,
    // ---- 热键（新版多绑定模型，取代旧 hotkey 单对象）----
    /// 宽容读：认不出的绑定（如更新版本新增的动作）只丢那一条，不能让整份设置回落默认值
    #[serde(default, deserialize_with = "deserialize_hotkeys_lenient")]
    pub hotkeys: Vec<HotkeyBinding>,
    /// 每个技能独立配置一组按键，改名、排序不影响绑定。
    #[serde(default)]
    pub assistant_skill_hotkeys: std::collections::BTreeMap<String, hotkey::SkillHotkey>,
    /// 设置修订号（见 [`SETTINGS_REVISION`]）：不在 PUT 白名单里，只由加载升级维护
    #[serde(default, deserialize_with = "deserialize_i64_lenient")]
    pub settings_revision: i64,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self::with_platform(Platform::current())
    }
}

impl UserSettings {
    /// 按平台构造默认值（热键默认绑定随平台变化）。
    pub fn with_platform(platform: Platform) -> Self {
        Self {
            // 新装默认在线豆包：安装包不带本地模型，默认本地引擎会让首屏直接报「模型缺失」。
            // 老用户 settings.json 里已有值，不受影响；缺这个键的旧文件按新默认值补齐
            asr_provider: "doubao_asr".into(),
            asr_language: "zh".into(),
            models_dir: None,
            asr_hotwords: Vec::new(),
            whisper_model: "large-v3".into(),
            whisper_device: "auto".into(),
            qwen_asr_model: "Qwen/Qwen3-ASR-1.7B".into(),
            qwen_asr_device: "auto".into(),
            qwen_asr_max_new_tokens: 256,
            qwen_asr_max_audio_seconds: 30,
            sense_voice_model: "sense-voice-zh-en-ja-ko-yue-int8".into(),
            sense_voice_device: "auto".into(),
            sense_voice_use_itn: true,
            sense_voice_num_threads: 2,
            tinyasr_model: "tinyasr-zh".into(),
            model_download_source: "official".into(),
            local_model_idle_unload_minutes: 15,
            doubao_asr_resource_id: "volc.seedasr.sauc.duration".into(),
            doubao_asr_endpoint: crate::stt::sauc::DEFAULT_ENDPOINT.into(),
            doubao_asr_end_window_size: 800,
            doubao_web_timeout_seconds: crate::stt::doubao_web::DEFAULT_TIMEOUT_SECONDS,
            doubao_ime_timeout_seconds: crate::stt::doubao_ime::DEFAULT_TIMEOUT_SECONDS,
            chatgpt_asr_endpoint: "https://chatgpt.com/backend-api/transcribe".into(),
            chatgpt_asr_timeout_seconds: 120,
            deepseek_asr_endpoint: crate::stt::deepseek::DEFAULT_ENDPOINT.into(),
            deepseek_asr_timeout_seconds: 120,
            qwen4_asr_region: crate::stt::qwen4::DEFAULT_REGION.into(),
            qwen4_asr_workspace_id: String::new(),
            wetype_asr_timeout_seconds: 60,
            wetype_asr_pid: 0,
            doubao_asr_api_key_encrypted: None,
            chatgpt_asr_api_key_encrypted: None,
            deepseek_asr_api_key_encrypted: None,
            qwen4_asr_api_key_encrypted: None,
            pause_audio_on_recording: true,
            auto_optimize: false,
            auto_copy_to_clipboard: true,
            auto_download_updates: false,
            launch_at_login: false,
            main_window_close_action: "tray".into(),
            last_run_version: String::new(),
            clipboard_panel_enter_action: "paste".into(),
            clipboard_panel_height: 244,
            clipboard_panel_max_width: 1280,
            clipboard_panel_bottom_offset: 0,
            clipboard_max_items: 0,
            clipboard_retention_days: 0,
            audio_retention_days: 0,
            api_token_enabled: false,
            api_token_encrypted: None,
            audio_input_device: None,
            recording_mode: "single".into(),
            silence_threshold: 1.5,
            silence_level: -40,
            mouse_shake_enabled: false,
            mouse_shake_rounds: 1.0,
            mouse_shake_hold_seconds: 3.0,
            skills: HashMap::new(),
            default_preset_id: None,
            last_used_preset_id: None,
            rewrite_preset_id: None,
            translate_icon_enabled: false,
            assistant: Default::default(),
            translate_model_id: None,
            translate_mode: "learn".into(),
            translate_source_lang: "auto".into(),
            translate_target_lang: "zh-CN".into(),
            translate_explain_lang: "zh-CN".into(),
            translate_excluded_apps: Vec::new(),
            translate_panel_width: TRANSLATE_PANEL_DEFAULT_SIZE.0,
            translate_panel_height: TRANSLATE_PANEL_DEFAULT_SIZE.1,
            assistant_skill_hotkeys: Default::default(),
            hotkeys: vec![
                HotkeyBinding::default_binding(platform),
                HotkeyBinding::default_for(HotkeyAction::RecordToggle, platform),
                HotkeyBinding::default_for(HotkeyAction::ClipboardPanel, platform),
                HotkeyBinding::default_for(HotkeyAction::RewriteSelection, platform),
                HotkeyBinding::default_for(HotkeyAction::ShowMainWindow, platform),
                HotkeyBinding::default_for(HotkeyAction::VoiceRewriteSelection, platform),
                HotkeyBinding::default_for(HotkeyAction::CyclePreset, platform),
                HotkeyBinding::default_for(HotkeyAction::TranslateSelection, platform),
                HotkeyBinding::default_for(HotkeyAction::AssistantOpen, platform),
                HotkeyBinding::default_for(HotkeyAction::AssistantVoice, platform),
            ],
            settings_revision: SETTINGS_REVISION,
        }
    }

    /// 从 data/settings.json 加载：宽容读 + 剥离退役键 + 旧 hotkey 迁移 + 默认值兜底。
    pub fn load(path: &Path, platform: Platform) -> Self {
        json_store::with_resource_lock(path, || {
            let mut object = read_settings_object(path);
            let Some(map) = object.as_object_mut() else {
                return Self::with_platform(platform);
            };
            strip_retired_keys(map);
            migrate_legacy_hotkey(map, platform);
            upgrade_legacy_defaults(map);
            merge_defaults_into(map, platform);
            let mut settings = deserialize_per_key(object, platform);
            settings.assistant.set_legacy_icon(settings.translate_icon_enabled);
            settings.ensure_default_bindings(platform);
            for binding in &mut settings.hotkeys {
                if binding.enabled && !binding.is_valid() {
                    tracing::warn!(
                        action = binding.action.label(),
                        display = %binding.display(platform),
                        modifiers = ?binding.modifiers,
                        hid_key = ?binding.hid_key,
                        "加载时停用不合法的快捷键绑定"
                    );
                    binding.enabled = false;
                }
            }
            // 异常或重复的技能键不能抢已有动作，也不能阻止下次保存。
            let mut taken: Vec<_> = settings.hotkeys.iter().filter(|b| b.enabled).cloned().collect();
            settings.assistant_skill_hotkeys.retain(|id, combo| {
                let binding = combo.binding();
                if id.trim().is_empty() || !binding.is_valid() || taken.iter().any(|b| b.same_combo(&binding)) {
                    return false;
                }
                taken.push(binding);
                true
            });
            settings
        })
    }

    /// 旧数据只有录音绑定：补上后来新增动作的默认绑定（只改内存，下次保存才落盘）。
    pub fn ensure_default_bindings(&mut self, platform: Platform) {
        // 点按录音拆成独立动作之前，录音只有一条绑定、靠 trigger 二选一：
        // 手动设成点按的旧数据挪成「点按录音」，按住录音留空（未启用），行为不变
        if self.binding_of(HotkeyAction::RecordToggle).is_none() {
            if let Some(record) =
                self.hotkeys.iter_mut().find(|b| b.action == HotkeyAction::Record && b.trigger == TriggerMode::Toggle)
            {
                record.action = HotkeyAction::RecordToggle;
                let hold = HotkeyBinding { enabled: false, ..HotkeyBinding::default_binding(platform) };
                self.hotkeys.insert(0, hold);
            }
        }
        if self.binding_of(HotkeyAction::Record).is_none() {
            self.hotkeys.insert(0, HotkeyBinding::default_binding(platform));
        }
        for action in [
            HotkeyAction::RecordToggle,
            HotkeyAction::ClipboardPanel,
            HotkeyAction::RewriteSelection,
            HotkeyAction::ShowMainWindow,
            HotkeyAction::VoiceRewriteSelection,
            HotkeyAction::CyclePreset,
            HotkeyAction::TranslateSelection,
            HotkeyAction::AssistantOpen,
            HotkeyAction::AssistantVoice,
        ] {
            if self.binding_of(action).is_none() {
                let mut binding = HotkeyBinding::default_for(action, platform);
                // 用户早就把这组键给了别的动作：新动作先停用，否则之后任何设置都会因撞键保存失败
                if let Some(taken) = self.hotkeys.iter().find(|b| b.enabled && b.same_combo(&binding)) {
                    if binding.enabled {
                        tracing::warn!("{}的默认快捷键已被{}占用，暂不启用", action.label(), taken.action.label());
                    }
                    binding.enabled = false;
                }
                self.hotkeys.push(binding);
            }
        }
        // 触发方式由动作决定，存盘字段跟着归一（防止手改 / 旧数据里不一致）
        for binding in &mut self.hotkeys {
            binding.trigger = binding.action.trigger();
        }
    }

    /// 原子写回。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        json_store::write_json_atomic(path, self)
    }

    /// 首个指定动作的绑定（前端兼容视图取 Record 绑定）。
    pub fn binding_of(&self, action: HotkeyAction) -> Option<&HotkeyBinding> {
        self.hotkeys.iter().find(|b| b.action == action)
    }

    /// 旧版 hotkey 视图（GET /api/settings 与桌面设置命令都要返回它）。
    pub fn legacy_hotkey_view(&self, platform: Platform) -> Value {
        self.binding_of(HotkeyAction::Record)
            .map(|b| b.to_legacy(platform))
            .unwrap_or_else(|| HotkeyBinding::default_binding(platform).to_legacy(platform))
    }

    /// 用旧版 hotkey 对象更新 Record 绑定（保持触发模式不变）。
    pub fn update_record_binding_from_legacy(&mut self, platform: Platform, value: &Value) {
        self.update_binding_from_legacy(HotkeyAction::Record, platform, value);
    }

    /// 用旧版 `{modifiers, key}` 更新某个动作的组合键：触发模式与开关保持不变，不合法时回落该动作的默认组合。
    pub fn update_binding_from_legacy(&mut self, action: HotkeyAction, platform: Platform, value: &Value) {
        let mut binding =
            self.binding_of(action).cloned().unwrap_or_else(|| HotkeyBinding::default_for(action, platform));
        let (modifiers, hid_key) = hotkey::combo_from_legacy(value).unwrap_or_else(|| {
            let fallback = HotkeyBinding::default_for(action, platform);
            (fallback.modifiers, fallback.hid_key)
        });
        binding.modifiers = modifiers;
        binding.hid_key = hid_key;
        self.set_binding(binding);
    }

    fn set_binding(&mut self, binding: HotkeyBinding) {
        match self.hotkeys.iter_mut().find(|b| b.action == binding.action) {
            Some(slot) => *slot = binding,
            None => self.hotkeys.push(binding),
        }
    }

    /// 写入剪贴板悬浮框尺寸（夹到允许范围；`max_width` ≤ 0 表示铺满屏幕）。
    pub fn set_clipboard_panel_size(&mut self, max_width: i64, height: i64) {
        let (min_h, max_h) = CLIPBOARD_PANEL_HEIGHT_RANGE;
        let (min_w, max_w) = CLIPBOARD_PANEL_WIDTH_RANGE;
        self.clipboard_panel_height = height.clamp(min_h, max_h);
        self.clipboard_panel_max_width = if max_width <= 0 { 0 } else { max_width.clamp(min_w, max_w) };
    }

    /// 写入剪贴板悬浮框离底距离（只保证不为负；上限取决于当时的屏幕，由窗口层夹取）。
    pub fn set_clipboard_panel_offset(&mut self, bottom_offset: i64) {
        self.clipboard_panel_bottom_offset = bottom_offset.max(0);
    }

    pub fn reset_clipboard_panel_position(&mut self) {
        self.clipboard_panel_bottom_offset = Self::default().clipboard_panel_bottom_offset;
    }

    pub fn reset_clipboard_panel_size(&mut self) {
        let defaults = Self::default();
        self.clipboard_panel_height = defaults.clipboard_panel_height;
        self.clipboard_panel_max_width = defaults.clipboard_panel_max_width;
    }

    /// 写入划词翻译悬浮窗尺寸（只保证不小于最小尺寸；上限由窗口层按屏幕夹取）。
    pub fn set_translate_panel_size(&mut self, width: i64, height: i64) {
        self.translate_panel_width = width.max(TRANSLATE_PANEL_MIN_SIZE.0);
        self.translate_panel_height = height.max(TRANSLATE_PANEL_MIN_SIZE.1);
    }

    /// 指定动作的绑定；还没有时给平台默认值。
    fn binding_or_default(&self, action: HotkeyAction, platform: Platform) -> HotkeyBinding {
        self.binding_of(action).cloned().unwrap_or_else(|| HotkeyBinding::default_for(action, platform))
    }

    /// GET /api/settings 响应视图：脱敏（密文 → *_set 布尔）+ 旧 hotkey 兼容字段。
    pub fn public_view(&self, platform: Platform) -> Value {
        let mut view = json!({});
        let object = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(map) = object.as_object() {
            for (key, value) in map {
                // 密文字段绝不外发
                if matches!(
                    key.as_str(),
                    "doubao_asr_api_key_encrypted"
                        | "chatgpt_asr_api_key_encrypted"
                        | "deepseek_asr_api_key_encrypted"
                        | "qwen4_asr_api_key_encrypted"
                        | "api_token_encrypted"
                ) {
                    continue;
                }
                view[key] = value.clone();
            }
        }
        view["doubao_asr_api_key_set"] = json!(self.doubao_asr_api_key_encrypted.is_some());
        view["chatgpt_asr_api_key_set"] = json!(self.chatgpt_asr_api_key_encrypted.is_some());
        view["deepseek_asr_api_key_set"] = json!(self.deepseek_asr_api_key_encrypted.is_some());
        view["qwen4_asr_api_key_set"] = json!(self.qwen4_asr_api_key_encrypted.is_some());
        view["api_token_set"] = json!(self.api_token_encrypted.is_some());
        view["qwen_asr_limits"] = json!({
            "max_new_tokens": {
                "min": att_qwen::QWEN3_ASR_MAX_NEW_TOKENS_RANGE.0,
                "max": att_qwen::QWEN3_ASR_MAX_NEW_TOKENS_RANGE.1,
            },
            "max_audio_seconds": {
                "min": att_qwen::QWEN3_ASR_MAX_AUDIO_SECONDS_RANGE.0,
                "max": att_qwen::QWEN3_ASR_MAX_AUDIO_SECONDS_RANGE.1,
            },
        });
        view["assistant_skill_hotkeys"] = Value::Object(
            self.assistant_skill_hotkeys
                .iter()
                .map(|(id, combo)| (id.clone(), combo.binding().to_legacy(platform)))
                .collect(),
        );
        for &(action, hotkey_key, enabled_key) in EXTRA_HOTKEY_FIELDS {
            let binding = self.binding_or_default(action, platform);
            view[hotkey_key] = binding.to_legacy(platform);
            view[enabled_key] = json!(binding.enabled);
        }
        view
    }
}

/// 设置页以旧版 `{modifiers, key, display}` 形状读写的快捷键：(动作, 快捷键字段, 开关字段)。
/// 开关就是该绑定的 `enabled`；两种录音的「开关为否」在设置页显示为快捷键为空。
const EXTRA_HOTKEY_FIELDS: &[(HotkeyAction, &str, &str)] = &[
    (HotkeyAction::Record, "hotkey", "hotkey_enabled"),
    (HotkeyAction::RecordToggle, "record_toggle_hotkey", "record_toggle_enabled"),
    (HotkeyAction::ClipboardPanel, "clipboard_panel_hotkey", "clipboard_panel_enabled"),
    (HotkeyAction::RewriteSelection, "rewrite_hotkey", "rewrite_enabled"),
    (HotkeyAction::ShowMainWindow, "show_main_window_hotkey", "show_main_window_enabled"),
    (HotkeyAction::VoiceRewriteSelection, "voice_rewrite_hotkey", "voice_rewrite_enabled"),
    (HotkeyAction::CyclePreset, "cycle_preset_hotkey", "cycle_preset_enabled"),
    (HotkeyAction::TranslateSelection, "translate_hotkey", "translate_enabled"),
    (HotkeyAction::AssistantOpen, "assistant_open_hotkey", "assistant_open_enabled"),
    (HotkeyAction::AssistantVoice, "assistant_voice_hotkey", "assistant_voice_enabled"),
];

/// 设置更新结果：值真正变化的运行时键、清理相关的键（供上层触发重载模型 / 清理）。
///
/// 前端自动保存每次都提交整份表单，所以这里只看应用前后的值，不看请求里有没有这个键：
/// 否则改任何一个开关都会把已经空闲释放的本地模型重新载入内存，并多跑两次清理。
#[derive(Debug, Default)]
pub struct SettingsUpdate {
    pub runtime_keys_changed: Vec<&'static str>,
    pub restart_hotkey_backend: bool,
    /// `clipboard_max_items` / `clipboard_retention_days` 的值变了：按新上限清理一次剪贴板历史
    pub clipboard_limits_changed: bool,
    /// `audio_retention_days` 的值变了：按新天数清理一次过期录音
    pub audio_retention_changed: bool,
}

/// 应用前后某个设置键的值是否不同（按落盘的 JSON 形式比较，键名即 settings.json 字段名）。
fn setting_changed(before: &Value, after: &Value, key: &str) -> bool {
    before.get(key) != after.get(key)
}

/// 应用 PUT /api/settings 请求体。
///
/// 契约（与旧版接口一致，必须保真）：
/// - 白名单之外的未知键静默丢弃
/// - `null` = 未提供（跳过）
/// - 类型非法 → 中文错误（HTTP 400）
/// - `doubao_asr_api_key`（明文）→ 加密落盘；`*_clear` → 清除
pub fn apply_settings_update(
    settings: &mut UserSettings,
    body: &Value,
    platform: Platform,
    crypto: &crate::storage::crypto::Crypto,
) -> Result<SettingsUpdate, String> {
    let body = json_store::ensure_object(body.clone());
    let map = body.as_object().ok_or("请求体必须是对象")?;
    let mut outcome = SettingsUpdate::default();
    // 应用前的快照：结尾逐键比较，只有值真正变化的键才算变更
    let before = serde_json::to_value(&*settings).map_err(|e| format!("读取当前设置失败: {e}"))?;

    // 整组绑定先落：前端常把 GET 回来的 hotkeys 原样带回，
    // 若按键名顺序在 hotkey / clipboard_panel_* 之后处理，会把同一请求里的改键覆盖回旧值
    if let Some(value) = map.get("hotkeys").filter(|v| !v.is_null()) {
        let parsed: Vec<HotkeyBinding> =
            serde_json::from_value(value.clone()).map_err(|e| format!("字段 hotkeys 结构非法: {e}"))?;
        settings.hotkeys = parsed;
        settings.ensure_default_bindings(platform);
        outcome.restart_hotkey_backend = true;
    }

    // 通用字段：key → （读取器）逐个显式处理，保证类型契约
    for (key, value) in map {
        if value.is_null() {
            continue; // null = 未提供
        }
        let type_error = |expect: &str| format!("字段 {key} 类型非法，期望 {expect}");

        if let Some(&(action, hotkey_key, _)) =
            EXTRA_HOTKEY_FIELDS.iter().find(|(_, hotkey_key, enabled_key)| key == hotkey_key || key == enabled_key)
        {
            if key == hotkey_key {
                if !value.is_object() {
                    return Err(type_error("对象"));
                }
                settings.update_binding_from_legacy(action, platform, value);
            } else {
                let mut binding = settings.binding_or_default(action, platform);
                binding.enabled = value.as_bool().ok_or_else(|| type_error("布尔值"))?;
                settings.set_binding(binding);
            }
            outcome.restart_hotkey_backend = true;
            continue;
        }

        match key.as_str() {
            // ---- 密钥类（明文入口，只写不读）----
            "doubao_asr_api_key" => {
                let plain = value.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| type_error("字符串"))?;
                settings.doubao_asr_api_key_encrypted = Some(crypto.encrypt(plain.trim()));
            }
            "doubao_asr_api_key_clear" => {
                if value.as_bool().unwrap_or(false) {
                    settings.doubao_asr_api_key_encrypted = None;
                }
            }
            "chatgpt_asr_api_key" => {
                let plain = value.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| type_error("字符串"))?;
                settings.chatgpt_asr_api_key_encrypted = Some(crypto.encrypt(plain.trim()));
            }
            "chatgpt_asr_api_key_clear" => {
                if value.as_bool().unwrap_or(false) {
                    settings.chatgpt_asr_api_key_encrypted = None;
                }
            }
            "deepseek_asr_api_key" => {
                let plain = value.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| type_error("字符串"))?;
                settings.deepseek_asr_api_key_encrypted = Some(crypto.encrypt(plain.trim()));
            }
            "deepseek_asr_api_key_clear" => {
                if value.as_bool().unwrap_or(false) {
                    settings.deepseek_asr_api_key_encrypted = None;
                }
            }
            "qwen4_asr_api_key" => {
                let plain = value.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| type_error("字符串"))?;
                settings.qwen4_asr_api_key_encrypted = Some(crypto.encrypt(plain.trim()));
            }
            "qwen4_asr_api_key_clear" => {
                if value.as_bool().unwrap_or(false) {
                    settings.qwen4_asr_api_key_encrypted = None;
                }
            }
            // ---- 数据面外部访问 ----
            "api_token_enabled" => {
                let enabled = value.as_bool().ok_or_else(|| type_error("布尔值"))?;
                settings.api_token_enabled = enabled;
                // 首次开启（或密文已损坏 / 密钥不匹配）时生成一次；之后重启保持同一令牌
                let usable = settings
                    .api_token_encrypted
                    .as_deref()
                    .and_then(|token| crypto.decrypt(token))
                    .is_some_and(|token| !token.is_empty());
                if enabled && !usable {
                    settings.api_token_encrypted = Some(crypto.encrypt(&new_api_token()));
                }
            }
            "api_token_regenerate" => {
                if value.as_bool().ok_or_else(|| type_error("布尔值"))? {
                    settings.api_token_encrypted = Some(crypto.encrypt(&new_api_token()));
                }
            }
            // 已在循环前处理
            "hotkeys" => {}
            "assistant_skill_hotkeys" => {
                let entries = value.as_object().ok_or_else(|| type_error("对象"))?;
                let mut bindings = std::collections::BTreeMap::new();
                for (id, combo) in entries {
                    if id.trim().is_empty() {
                        return Err("助手技能 ID 不能为空".into());
                    }
                    if let Some(key) = combo.get("key").filter(|v| !v.is_null()) {
                        if !key.as_str().is_some_and(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric()) {
                            return Err("助手技能快捷键的主键只能是字母或数字".into());
                        }
                    }
                    let (modifiers, hid_key) = hotkey::combo_from_legacy(combo).ok_or("助手技能快捷键组合无效")?;
                    bindings.insert(id.clone(), hotkey::SkillHotkey { modifiers, hid_key });
                }
                settings.assistant_skill_hotkeys = bindings;
                outcome.restart_hotkey_backend = true;
            }
            "clipboard_panel_enter_action" => {
                let action = value.as_str().ok_or_else(|| type_error("字符串"))?;
                if !matches!(action, "paste" | "copy") {
                    return Err(format!("字段 clipboard_panel_enter_action 取值非法: {action}"));
                }
                settings.clipboard_panel_enter_action = action.into();
            }
            // 先校验再赋值：出错时整个请求返回错误，但这里不能把越界值留在设置里（之后会照常落盘）
            "clipboard_max_items" => {
                let mut parsed = 0;
                set_i64(&mut parsed, value, &type_error)?;
                if !(0..=CLIPBOARD_MAX_ITEMS_LIMIT).contains(&parsed) {
                    return Err(format!(
                        "字段 clipboard_max_items 必须在 0~{CLIPBOARD_MAX_ITEMS_LIMIT} 之间（0 = 不限）"
                    ));
                }
                settings.clipboard_max_items = parsed;
            }
            "clipboard_retention_days" => {
                let mut parsed = 0;
                set_i64(&mut parsed, value, &type_error)?;
                if !(0..=CLIPBOARD_RETENTION_DAYS_LIMIT).contains(&parsed) {
                    return Err(format!(
                        "字段 clipboard_retention_days 必须在 0~{CLIPBOARD_RETENTION_DAYS_LIMIT} 之间（0 = 永久）"
                    ));
                }
                settings.clipboard_retention_days = parsed;
            }
            "audio_retention_days" => {
                let mut parsed = 0;
                set_i64(&mut parsed, value, &type_error)?;
                if !(0..=AUDIO_RETENTION_DAYS_LIMIT).contains(&parsed) {
                    return Err(format!(
                        "字段 audio_retention_days 必须在 0~{AUDIO_RETENTION_DAYS_LIMIT} 之间（0 = 永久）"
                    ));
                }
                settings.audio_retention_days = parsed;
            }
            "main_window_close_action" => {
                let action = value.as_str().ok_or_else(|| type_error("字符串"))?;
                if !matches!(action, "tray" | "quit") {
                    return Err(format!("字段 main_window_close_action 取值非法: {action}"));
                }
                settings.main_window_close_action = action.into();
            }

            // ---- 字符串键 ----
            "asr_provider" => set_string(&mut settings.asr_provider, value, &type_error)?,
            "asr_language" => set_string(&mut settings.asr_language, value, &type_error)?,
            "models_dir" => {
                let dir = value.as_str().ok_or_else(|| type_error("字符串"))?;
                let dir = dir.trim();
                settings.models_dir = (!dir.is_empty()).then(|| dir.to_string());
            }
            "asr_hotwords" => {
                let words = value.as_array().ok_or_else(|| type_error("字符串数组"))?;
                settings.asr_hotwords = crate::stt::hotwords::normalize(words.iter().filter_map(Value::as_str));
            }
            "whisper_model" => set_string(&mut settings.whisper_model, value, &type_error)?,
            "whisper_device" => set_string(&mut settings.whisper_device, value, &type_error)?,
            "qwen_asr_model" => set_string(&mut settings.qwen_asr_model, value, &type_error)?,
            "qwen_asr_device" => set_string(&mut settings.qwen_asr_device, value, &type_error)?,
            "sense_voice_model" => set_string(&mut settings.sense_voice_model, value, &type_error)?,
            "sense_voice_device" => set_string(&mut settings.sense_voice_device, value, &type_error)?,
            "tinyasr_model" => {
                let model = value.as_str().ok_or_else(|| type_error("字符串"))?;
                if crate::stt::local::catalog::tinyasr_spec(model).is_none() {
                    return Err(format!("字段 tinyasr_model 取值非法: {model}"));
                }
                settings.tinyasr_model = model.trim().into();
            }
            "doubao_asr_resource_id" => set_string(&mut settings.doubao_asr_resource_id, value, &type_error)?,
            "doubao_asr_endpoint" => set_string(&mut settings.doubao_asr_endpoint, value, &type_error)?,
            "chatgpt_asr_endpoint" => set_string(&mut settings.chatgpt_asr_endpoint, value, &type_error)?,
            "deepseek_asr_endpoint" => set_string(&mut settings.deepseek_asr_endpoint, value, &type_error)?,
            "qwen4_asr_region" => {
                let region = value.as_str().ok_or_else(|| type_error("字符串"))?;
                if !crate::stt::qwen4::REGIONS.contains(&region) {
                    return Err(format!("字段 qwen4_asr_region 取值非法: {region}"));
                }
                settings.qwen4_asr_region = region.into();
            }
            "qwen4_asr_workspace_id" => set_string(&mut settings.qwen4_asr_workspace_id, value, &type_error)?,
            "wetype_asr_pid" => {
                let mut parsed = settings.wetype_asr_pid;
                set_i64(&mut parsed, value, &type_error)?;
                if !(0..=i64::from(u32::MAX)).contains(&parsed) {
                    return Err("字段 wetype_asr_pid 必须是 0（自动）或有效的进程 PID".into());
                }
                settings.wetype_asr_pid = parsed;
            }
            "recording_mode" => {
                let mode = value.as_str().ok_or_else(|| type_error("字符串"))?;
                if !matches!(mode, "single" | "multi" | "streaming") {
                    return Err(format!("字段 recording_mode 取值非法: {mode}"));
                }
                settings.recording_mode = mode.into();
            }
            "audio_input_device" => {
                settings.audio_input_device = value.as_str().map(str::to_string);
            }
            "skills" => crate::skills::apply_patch(settings, value)?,
            "default_preset_id" | "last_used_preset_id" => {
                let v = Some(value.as_str().ok_or_else(|| type_error("字符串"))?.to_string());
                if key == "default_preset_id" {
                    settings.default_preset_id = v;
                } else {
                    settings.last_used_preset_id = v;
                }
            }
            // 空串 = 跟随默认预设（设置页下拉框的「跟随默认」选项）
            "rewrite_preset_id" => {
                let id = value.as_str().ok_or_else(|| type_error("字符串"))?.trim();
                settings.rewrite_preset_id = (!id.is_empty()).then(|| id.to_string());
            }

            // ---- 划词翻译 ----
            // 空串 = 跟随默认模型
            "translate_model_id" => {
                let id = value.as_str().ok_or_else(|| type_error("字符串"))?.trim();
                settings.translate_model_id = (!id.is_empty()).then(|| id.to_string());
            }
            "translate_mode" => {
                let mode = value.as_str().ok_or_else(|| type_error("字符串"))?;
                if !matches!(mode, "learn" | "quick") {
                    return Err(format!("字段 translate_mode 取值非法: {mode}"));
                }
                settings.translate_mode = mode.into();
            }
            "translate_source_lang" | "translate_target_lang" | "translate_explain_lang" => {
                let lang = value.as_str().ok_or_else(|| type_error("字符串"))?;
                let auto_source = key == "translate_source_lang" && lang == "auto";
                if !auto_source && crate::translate::language_name(lang).is_none() {
                    return Err(format!("字段 {key} 不支持的语言: {lang}"));
                }
                match key.as_str() {
                    "translate_source_lang" => settings.translate_source_lang = lang.into(),
                    "translate_target_lang" => settings.translate_target_lang = lang.into(),
                    _ => settings.translate_explain_lang = lang.into(),
                }
            }
            "translate_excluded_apps" => {
                let apps: Vec<ExcludedApp> =
                    serde_json::from_value(value.clone()).map_err(|_| type_error("应用列表（id、name）"))?;
                settings.translate_excluded_apps = normalize_excluded_apps(apps);
            }

            // ---- 整数键 ----
            "qwen_asr_max_new_tokens" => {
                let mut tokens = settings.qwen_asr_max_new_tokens;
                set_i64(&mut tokens, value, &type_error)?;
                let (min, max) = att_qwen::QWEN3_ASR_MAX_NEW_TOKENS_RANGE;
                if !(min..=max).contains(&tokens) {
                    return Err(format!("字段 qwen_asr_max_new_tokens 必须在 {min}~{max} 之间"));
                }
                settings.qwen_asr_max_new_tokens = tokens;
            }
            "qwen_asr_max_audio_seconds" => {
                let mut seconds = settings.qwen_asr_max_audio_seconds;
                set_i64(&mut seconds, value, &type_error)?;
                let (min, max) = att_qwen::QWEN3_ASR_MAX_AUDIO_SECONDS_RANGE;
                if !(min..=max).contains(&seconds) {
                    return Err(format!("字段 qwen_asr_max_audio_seconds 必须在 {min}~{max} 秒之间"));
                }
                settings.qwen_asr_max_audio_seconds = seconds;
            }
            "sense_voice_num_threads" => {
                set_i64(&mut settings.sense_voice_num_threads, value, &type_error)?;
                settings.sense_voice_num_threads = settings.sense_voice_num_threads.clamp(0, 16);
            }
            "model_download_source" => {
                let source = value.as_str().ok_or_else(|| type_error("字符串"))?;
                if !matches!(source, "official" | "mirror") {
                    return Err(format!("字段 model_download_source 取值非法: {source}"));
                }
                settings.model_download_source = source.into();
            }
            "local_model_idle_unload_minutes" => {
                set_i64(&mut settings.local_model_idle_unload_minutes, value, &type_error)?;
                if settings.local_model_idle_unload_minutes < 0 {
                    return Err("字段 local_model_idle_unload_minutes 不能为负数".into());
                }
            }
            "doubao_asr_end_window_size" => set_i64(&mut settings.doubao_asr_end_window_size, value, &type_error)?,
            "doubao_web_timeout_seconds" => {
                let mut seconds = settings.doubao_web_timeout_seconds;
                set_i64(&mut seconds, value, &type_error)?;
                let (min, max) =
                    (crate::stt::doubao_web::MIN_TIMEOUT_SECONDS, crate::stt::doubao_web::MAX_TIMEOUT_SECONDS);
                if !(min..=max).contains(&seconds) {
                    return Err(format!("字段 doubao_web_timeout_seconds 必须在 {min}~{max} 秒之间"));
                }
                settings.doubao_web_timeout_seconds = seconds;
            }
            "doubao_ime_timeout_seconds" => {
                let mut seconds = settings.doubao_ime_timeout_seconds;
                set_i64(&mut seconds, value, &type_error)?;
                let (min, max) =
                    (crate::stt::doubao_ime::MIN_TIMEOUT_SECONDS, crate::stt::doubao_ime::MAX_TIMEOUT_SECONDS);
                if !(min..=max).contains(&seconds) {
                    return Err(format!("字段 doubao_ime_timeout_seconds 必须在 {min}~{max} 秒之间"));
                }
                settings.doubao_ime_timeout_seconds = seconds;
            }
            "chatgpt_asr_timeout_seconds" => set_i64(&mut settings.chatgpt_asr_timeout_seconds, value, &type_error)?,
            "deepseek_asr_timeout_seconds" => set_i64(&mut settings.deepseek_asr_timeout_seconds, value, &type_error)?,
            "wetype_asr_timeout_seconds" => {
                set_i64(&mut settings.wetype_asr_timeout_seconds, value, &type_error)?;
                settings.wetype_asr_timeout_seconds = settings.wetype_asr_timeout_seconds.clamp(10, 600);
            }
            "silence_level" => set_i64(&mut settings.silence_level, value, &type_error)?,

            // ---- 浮点键 ----
            "silence_threshold" => {
                let v = value.as_f64().ok_or_else(|| type_error("数字"))?;
                settings.silence_threshold = v.clamp(0.0, 60.0);
            }
            "mouse_shake_rounds" => {
                let rounds = value.as_f64().ok_or_else(|| type_error("数字"))?;
                let (min, max) = MOUSE_SHAKE_ROUNDS_RANGE;
                if !(min..=max).contains(&rounds) {
                    return Err(format!("字段 mouse_shake_rounds 必须在 {min}~{max} 之间"));
                }
                settings.mouse_shake_rounds = rounds;
            }
            "mouse_shake_hold_seconds" => {
                let seconds = value.as_f64().ok_or_else(|| type_error("数字"))?;
                let (min, max) = MOUSE_SHAKE_HOLD_SECONDS_RANGE;
                if !(min..=max).contains(&seconds) {
                    return Err(format!("字段 mouse_shake_hold_seconds 必须在 {min}~{max} 秒之间"));
                }
                settings.mouse_shake_hold_seconds = seconds;
            }

            // ---- 布尔键 ----
            "sense_voice_use_itn" => set_bool(&mut settings.sense_voice_use_itn, value, &type_error)?,
            "pause_audio_on_recording" => set_bool(&mut settings.pause_audio_on_recording, value, &type_error)?,
            "mouse_shake_enabled" => set_bool(&mut settings.mouse_shake_enabled, value, &type_error)?,
            "auto_optimize" => set_bool(&mut settings.auto_optimize, value, &type_error)?,
            "auto_copy_to_clipboard" => set_bool(&mut settings.auto_copy_to_clipboard, value, &type_error)?,
            "auto_download_updates" => set_bool(&mut settings.auto_download_updates, value, &type_error)?,
            "launch_at_login" => set_bool(&mut settings.launch_at_login, value, &type_error)?,
            "translate_icon_enabled" if !map.contains_key("assistant") => {
                set_bool(&mut settings.translate_icon_enabled, value, &type_error)?;
                settings.assistant.set_legacy_icon(settings.translate_icon_enabled);
            }
            "assistant" => {
                settings.assistant = settings.assistant.patched(value)?;
                settings.translate_icon_enabled = settings.assistant.icon_mode != "off";
            }

            // 未知键：静默丢弃（契约如此）
            _ => {}
        }
    }

    // 所有启用的绑定都必须符合设置页录入规则；默认空的动作只能在录入组合键后启用
    for binding in settings.hotkeys.iter().filter(|binding| binding.enabled) {
        if !binding.is_valid() {
            if binding.modifiers.is_empty() && binding.hid_key.is_none() {
                return Err(format!("{}的快捷键不能为空，请先录入组合键", binding.action.label()));
            }
            return Err(format!(
                "{}的快捷键需要至少一个修饰键；只用修饰键时至少两个；主键只能是字母或数字",
                binding.action.label()
            ));
        }
    }

    // 两个全局快捷键撞键时只会触发其中一个：直接拒绝，让用户换一个
    let skills: Vec<_> = settings.assistant_skill_hotkeys.values().map(|combo| combo.binding()).collect();
    let enabled: Vec<_> = settings.hotkeys.iter().filter(|b| b.enabled).chain(&skills).collect();
    for (index, later) in enabled.iter().enumerate() {
        if let Some(earlier) = enabled[..index].iter().find(|b| {
            (b.action != later.action || matches!(later.action, HotkeyAction::AssistantSkill(..)))
                && b.same_combo(later)
        }) {
            if later.action.is_record() && earlier.action.is_record() {
                return Err("按住录音与点按录音的快捷键相同：同一个键只能用一种录音方式，请先清空其中一个".into());
            }
            return Err(format!("{}的快捷键与{}快捷键相同，请换一个", later.action.label(), earlier.action.label()));
        }
    }

    let after = serde_json::to_value(&*settings).map_err(|e| format!("读取更新后的设置失败: {e}"))?;
    outcome.runtime_keys_changed =
        MODEL_RUNTIME_KEYS.iter().copied().filter(|key| setting_changed(&before, &after, key)).collect();
    outcome.clipboard_limits_changed =
        ["clipboard_max_items", "clipboard_retention_days"].iter().any(|key| setting_changed(&before, &after, key));
    outcome.audio_retention_changed = setting_changed(&before, &after, "audio_retention_days");

    Ok(outcome)
}

fn set_string(slot: &mut String, value: &Value, type_error: &dyn Fn(&str) -> String) -> Result<(), String> {
    *slot = value.as_str().ok_or_else(|| type_error("字符串"))?.to_string();
    Ok(())
}

fn set_i64(slot: &mut i64, value: &Value, type_error: &dyn Fn(&str) -> String) -> Result<(), String> {
    // 与反序列化同策略：接受浮点数（取整），兼容前端滑杆/Python 侧写出的 -40.0
    *slot = value.as_i64().or_else(|| value.as_f64().map(|f| f.round() as i64)).ok_or_else(|| type_error("整数"))?;
    Ok(())
}

fn set_bool(slot: &mut bool, value: &Value, type_error: &dyn Fn(&str) -> String) -> Result<(), String> {
    *slot = value.as_bool().ok_or_else(|| type_error("布尔值"))?;
    Ok(())
}

/// 生成持久 API 令牌：两段 UUID v4 拼成 64 位十六进制（约 244 位随机熵）。
fn new_api_token() -> String {
    format!("att_{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// 宽容整数反序列化：Python / 前端可能把整数语义字段写成浮点数
/// （如 `silence_level: -40.0`），严格 i64 反序列化会让 settings.json
/// **整体**解析失败、全部设置回落默认值（真实事故：曾导致用户配置与密钥密文被
/// 默认值覆盖）。这里接受整数与可取整的浮点，仅拒绝非数字。
fn deserialize_i64_lenient<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|f| f.round() as i64))
        .ok_or_else(|| serde::de::Error::custom("期望整数（或可取整的数字）"))
}

/// 热键宽容反序列化：逐条解析，认不出的条目（未知动作、结构异常）跳过。
fn deserialize_hotkeys_lenient<'de, D>(deserializer: D) -> Result<Vec<HotkeyBinding>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let items = value.as_array().cloned().unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| match serde_json::from_value::<HotkeyBinding>(item) {
            Ok(binding) => Some(binding),
            Err(error) => {
                tracing::warn!("跳过无法识别的快捷键绑定: {error}");
                None
            }
        })
        .collect())
}

/// 热词宽容反序列化：只认字符串数组里的字符串项，其余一律忽略（不报错）。
fn deserialize_hotwords_lenient<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let words = value.as_array().map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    Ok(crate::stt::hotwords::normalize(words.unwrap_or_default()))
}

/// 排除应用宽容反序列化：结构不对的条目跳过，不拖垮整份设置。
fn deserialize_excluded_apps_lenient<'de, D>(deserializer: D) -> Result<Vec<ExcludedApp>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let items = value.as_array().cloned().unwrap_or_default();
    Ok(normalize_excluded_apps(items.into_iter().filter_map(|item| serde_json::from_value(item).ok()).collect()))
}

/// 去掉空标识与重复项；没有名称时用标识代替。
fn normalize_excluded_apps(apps: Vec<ExcludedApp>) -> Vec<ExcludedApp> {
    let mut kept: Vec<ExcludedApp> = Vec::new();
    for app in apps {
        let id = app.id.trim().to_string();
        if id.is_empty() || kept.iter().any(|other| other.id.eq_ignore_ascii_case(&id)) {
            continue;
        }
        let name = app.name.trim();
        let name = if name.is_empty() { id.clone() } else { name.to_string() };
        kept.push(ExcludedApp { id, name });
    }
    kept
}

/// 剥离退役键（原地）。
pub fn strip_retired_keys(object: &mut serde_json::Map<String, Value>) {
    for key in RETIRED_SETTINGS_KEYS {
        object.remove(*key);
    }
}

/// 旧 `hotkey` 对象 → `hotkeys[]`（仅在 hotkeys 缺失时转换；完整迁移见 migration 模块）。
fn migrate_legacy_hotkey(object: &mut serde_json::Map<String, Value>, platform: Platform) {
    let has_new = object.get("hotkeys").and_then(|h| h.as_array()).is_some_and(|a| !a.is_empty());
    if has_new {
        object.remove("hotkey");
        return;
    }
    if let Some(legacy) = object.remove("hotkey") {
        let binding = binding_from_legacy(platform, &legacy);
        object.insert("hotkeys".into(), serde_json::to_value(vec![binding]).unwrap_or_default());
    }
}

/// 按修订号把旧默认值升级到新默认值，每步只跑一次（用户之后再改回旧值也不会被覆盖）。
///
/// 必须在合并默认值之前调用：缺修订号的旧数据按 1 算，合并后就分不出来了。
/// 加载时只改内存，下次保存设置才落盘；在那之前每次加载都会重跑，结果相同。
pub(crate) fn upgrade_legacy_defaults(object: &mut serde_json::Map<String, Value>) {
    use crate::stt::sauc::{DEFAULT_ENDPOINT, LEGACY_DEFAULT_ENDPOINT};
    let revision = object.get("settings_revision").and_then(Value::as_i64).unwrap_or(1);
    if revision < 2 {
        if object.get("doubao_asr_endpoint").and_then(Value::as_str).map(str::trim) == Some(LEGACY_DEFAULT_ENDPOINT) {
            object.insert("doubao_asr_endpoint".into(), json!(DEFAULT_ENDPOINT));
        }
        if object.get("doubao_asr_end_window_size").and_then(Value::as_f64) == Some(0.0) {
            object.insert("doubao_asr_end_window_size".into(), json!(800));
        }
    }
    if revision < SETTINGS_REVISION {
        object.insert("settings_revision".into(), json!(SETTINGS_REVISION));
    }
}

/// 读 settings.json 的原始对象。文件不存在 → 空对象（全部用默认值）。
///
/// 文件存在却读不出、不是合法 JSON 或顶层不是对象时，先把原文件另存为同目录的
/// `settings.json.bad-<时间戳>` 再回落默认值：回落后启动流程会立即整份写盘，不留备份的话
/// 凭据密文、持久令牌和全部偏好就被永久覆盖了。读错误（杀软 / 同步盘占用）先短暂重试几次。
fn read_settings_object(path: &Path) -> Value {
    const READ_ATTEMPTS: u32 = 3;
    let mut attempt = 0;
    loop {
        attempt += 1;
        let error = match std::fs::read(path) {
            // Windows 记事本保存会带 UTF-8 BOM，serde_json 不认，先剥掉
            Ok(bytes) => match serde_json::from_slice::<Value>(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)) {
                Ok(value) if value.is_object() => return value,
                Ok(_) => "顶层不是对象".to_string(),
                Err(error) => error.to_string(),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return json!({}),
            Err(error) if attempt < READ_ATTEMPTS => {
                tracing::warn!("读取 settings.json 失败，稍后重试: {error}");
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
            Err(error) => error.to_string(),
        };
        match quarantine_bad_file(path) {
            Ok(backup) => tracing::error!(
                "settings.json 无法读取（{error}），原文件已另存为 {}，本次使用默认设置",
                backup.display()
            ),
            Err(copy_error) => {
                tracing::error!("settings.json 无法读取（{error}），另存原文件也失败（{copy_error}），本次使用默认设置")
            }
        }
        return json!({});
    }
}

/// 把坏掉的设置文件复制成 `<文件名>.bad-<本地时间>`（同一秒内重复时追加序号），返回备份路径。
fn quarantine_bad_file(path: &Path) -> std::io::Result<std::path::PathBuf> {
    let file_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut backup = path.with_file_name(format!("{file_name}.bad-{stamp}"));
    let mut index = 1;
    while backup.exists() {
        backup = path.with_file_name(format!("{file_name}.bad-{stamp}-{index}"));
        index += 1;
    }
    std::fs::copy(path, &backup)?;
    Ok(backup)
}

/// 反序列化设置；整体失败时逐键兜底：从默认值出发逐个套用文件里的键，套上后反序列化失败的键
/// 保留默认值并记下键名，其余键（含 `*_encrypted` 密文）全部保留。
///
/// 以前任一字段类型不对（`"silence_threshold": "1.5"`、`"recording_mode": null`、`"auto_optimize": 1`）
/// 都会整份回落默认值，随后启动写盘把凭据密文和全部偏好覆盖掉。
fn deserialize_per_key(object: Value, platform: Platform) -> UserSettings {
    let error = match serde_json::from_value::<UserSettings>(object.clone()) {
        Ok(settings) => return settings,
        Err(error) => error,
    };
    let defaults = serde_json::to_value(UserSettings::with_platform(platform)).unwrap_or_else(|_| json!({}));
    let (Value::Object(file), Value::Object(mut merged)) = (object, defaults) else {
        return UserSettings::with_platform(platform);
    };
    let mut reset = Vec::new();
    for (key, value) in file {
        let previous = merged.insert(key.clone(), value);
        if serde_json::from_value::<UserSettings>(Value::Object(merged.clone())).is_err() {
            match previous {
                Some(previous) => merged.insert(key.clone(), previous),
                None => merged.remove(&key),
            };
            reset.push(key);
        }
    }
    tracing::warn!("settings.json 有字段类型不对，这些键已重置为默认值（其余设置保留）: {reset:?}（{error}）");
    serde_json::from_value(Value::Object(merged)).unwrap_or_else(|error| {
        tracing::warn!("settings.json 逐键兜底后仍无法解析，回落默认设置: {error}");
        UserSettings::with_platform(platform)
    })
}

fn merge_defaults_into(object: &mut serde_json::Map<String, Value>, platform: Platform) {
    let defaults = serde_json::to_value(UserSettings::with_platform(platform)).unwrap_or_else(|_| json!({}));
    if let Some(default_map) = defaults.as_object() {
        for (key, value) in default_map {
            object.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::crypto::Crypto;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("att-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn 加载_退役键剥离_旧热键迁移_默认值兜底() {
        let dir = temp_dir("load");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "asr_provider": "doubao_asr",
                "selection_toolbar_enabled": true,           // 退役键
                "clipboard_overlay_trigger": "x",            // 退役键
                "hotkey": {"modifiers": ["ctrl", "shift"], "key": "r", "display": "Ctrl+Shift+R"},
                "auto_optimize": true
            })
            .to_string(),
        )
        .unwrap();

        let settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.asr_provider, "doubao_asr");
        assert!(settings.auto_optimize);
        // 默认值兜底：未出现的键全部有值
        assert_eq!(settings.whisper_model, "large-v3");
        assert!(!settings.launch_at_login);
        assert_eq!(settings.main_window_close_action, "tray");
        assert_eq!(settings.local_model_idle_unload_minutes, 15, "旧 settings.json 取 15 分钟默认值");
        assert_eq!(settings.doubao_web_timeout_seconds, 30, "旧 settings.json 补豆包网页默认超时");
        assert_eq!(settings.sense_voice_model, "sense-voice-zh-en-ja-ko-yue-int8");
        assert!(settings.sense_voice_use_itn);
        assert_eq!(settings.sense_voice_num_threads, 2);
        // 旧热键迁移：Ctrl+Shift+R 保持
        let binding = settings.binding_of(HotkeyAction::Record).unwrap();
        assert_eq!(binding.display(Platform::Linux), "Ctrl+Shift+R");
        assert_eq!(binding.trigger, TriggerMode::Hold);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 加载_缺识别引擎时取新默认豆包_已有值保持不变() {
        let dir = temp_dir("provider-default");
        let path = dir.join("settings.json");
        // 新装（没有 settings.json）与缺 asr_provider 的旧文件：都取新默认值
        assert_eq!(UserSettings::load(&path, Platform::Macos).asr_provider, "doubao_asr");
        std::fs::write(&path, json!({ "auto_optimize": true }).to_string()).unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Macos).asr_provider, "doubao_asr");
        // 老用户选过的引擎（含旧默认 whisper）原样保留
        for provider in [
            "whisper",
            "qwen_asr",
            "sense_voice",
            "tinyasr",
            "chatgpt_asr",
            "doubao_asr",
            "doubao_web_asr",
            "deepseek_asr",
            "qwen4_asr",
            "wetype_asr",
        ] {
            std::fs::write(&path, json!({ "asr_provider": provider }).to_string()).unwrap();
            assert_eq!(UserSettings::load(&path, Platform::Windows).asr_provider, provider);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 加载_豆包旧默认接入点升级_自定义的不动() {
        let dir = temp_dir("endpoint");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            json!({ "doubao_asr_endpoint": "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel" }).to_string(),
        )
        .unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Macos).doubao_asr_endpoint, crate::stt::sauc::DEFAULT_ENDPOINT);

        std::fs::write(&path, json!({ "doubao_asr_endpoint": "wss://proxy.example/sauc/bigmodel" }).to_string())
            .unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Macos).doubao_asr_endpoint, "wss://proxy.example/sauc/bigmodel");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 加载_强制断句静音时长旧默认0升级为800_只升一次() {
        let dir = temp_dir("end-window");
        let path = dir.join("settings.json");
        // 旧数据（没有修订号）：0 是旧默认值，升级；用户改过的不动
        std::fs::write(&path, json!({ "doubao_asr_end_window_size": 0 }).to_string()).unwrap();
        let upgraded = UserSettings::load(&path, Platform::Macos);
        assert_eq!(upgraded.doubao_asr_end_window_size, 800);
        assert_eq!(upgraded.settings_revision, SETTINGS_REVISION);
        std::fs::write(&path, json!({ "doubao_asr_end_window_size": 500 }).to_string()).unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Macos).doubao_asr_end_window_size, 500);

        // 升级并保存后，用户主动改回 0：不再被覆盖
        let mut settings = upgraded;
        settings.doubao_asr_end_window_size = 0;
        settings.save(&path).unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Macos).doubao_asr_end_window_size, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 公共视图_密文不外发_set布尔与旧hotkey齐备() {
        let dir = temp_dir("view");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Windows);
        settings.doubao_asr_api_key_encrypted = Some(crypto.encrypt("tok"));

        let view = settings.public_view(Platform::Windows);
        assert!(view.get("doubao_asr_api_key_encrypted").is_none(), "密文字段绝不能出现在 GET 视图");
        assert_eq!(view["doubao_asr_api_key_set"], json!(true));
        assert_eq!(view["chatgpt_asr_api_key_set"], json!(false));
        assert_eq!(view["deepseek_asr_api_key_set"], json!(false));
        assert!(view["hotkey"].is_object(), "旧 hotkey 兼容字段必须存在");
        assert_eq!(view["launch_at_login"], json!(false));
        assert_eq!(view["main_window_close_action"], json!("tray"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 划词翻译_旧数据兜底_保存重读与取值校验() {
        let dir = temp_dir("translate");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        std::fs::write(&path, json!({ "asr_provider": "whisper" }).to_string()).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert!(!settings.translate_icon_enabled, "自动划词默认关闭");
        assert!(settings.binding_of(HotkeyAction::TranslateSelection).unwrap().enabled, "快捷键翻译默认开启");
        assert_eq!((settings.translate_mode.as_str(), settings.translate_source_lang.as_str()), ("learn", "auto"));
        assert_eq!((settings.translate_panel_width, settings.translate_panel_height), (460, 420));

        let body = json!({
            "translate_icon_enabled": true,
            "translate_model_id": "mdl-1",
            "translate_mode": "quick",
            "translate_source_lang": "en",
            "translate_target_lang": "ja",
            "translate_explain_lang": "zh-TW",
            "translate_excluded_apps": [
                { "id": "com.apple.Terminal", "name": "终端" },
                { "id": "COM.apple.terminal", "name": "重复" },
                { "id": " ", "name": "空" },
                { "id": "code.exe", "name": "" }
            ],
            "translate_hotkey": { "modifiers": ["ctrl", "alt"], "key": "t" },
            // 尺寸只由拖动写入，设置页带回来的旧值不能覆盖
            "translate_panel_width": 999
        });
        apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        settings.set_translate_panel_size(520, 100);
        settings.save(&path).unwrap();
        let reloaded = UserSettings::load(&path, Platform::Macos);
        assert!(reloaded.translate_icon_enabled);
        assert_eq!(reloaded.translate_model_id.as_deref(), Some("mdl-1"));
        assert_eq!(reloaded.translate_target_lang, "ja");
        assert_eq!(
            reloaded.translate_excluded_apps,
            vec![
                ExcludedApp { id: "com.apple.Terminal".into(), name: "终端".into() },
                ExcludedApp { id: "code.exe".into(), name: "code.exe".into() },
            ]
        );
        assert_eq!((reloaded.translate_panel_width, reloaded.translate_panel_height), (520, 280), "不小于最小尺寸");
        assert_eq!(reloaded.public_view(Platform::Macos)["translate_hotkey"]["display"], "⌃⌥T");

        apply_settings_update(&mut settings, &json!({ "translate_model_id": "" }), Platform::Macos, &crypto).unwrap();
        assert!(settings.translate_model_id.is_none(), "空串 = 跟随默认模型");
        for bad in [
            json!({ "translate_mode": "deep" }),
            json!({ "translate_target_lang": "auto" }),
            json!({ "translate_source_lang": "xx" }),
            json!({ "translate_excluded_apps": ["a"] }),
        ] {
            assert!(apply_settings_update(&mut settings, &bad, Platform::Macos, &crypto).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 划词翻译默认键已被占用时_先停用新动作_设置仍能保存() {
        let dir = temp_dir("translate-taken");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut old = UserSettings::with_platform(Platform::Windows);
        old.hotkeys.retain(|b| b.action != HotkeyAction::TranslateSelection);
        let cycle = old.hotkeys.iter_mut().find(|b| b.action == HotkeyAction::CyclePreset).unwrap();
        cycle.modifiers = hotkey::ModSet::new(false, true, false, false);
        cycle.hid_key = hotkey::hid_from_char('t');
        cycle.enabled = true;
        old.save(&path).unwrap();

        let mut settings = UserSettings::load(&path, Platform::Windows);
        assert!(!settings.binding_of(HotkeyAction::TranslateSelection).unwrap().enabled);
        apply_settings_update(&mut settings, &json!({ "auto_optimize": true }), Platform::Windows, &crypto).unwrap();
        let error =
            apply_settings_update(&mut settings, &json!({ "translate_enabled": true }), Platform::Windows, &crypto)
                .unwrap_err();
        assert!(error.contains("翻译选中文本") && error.contains("切换优化预设"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 模型下载源_默认官方_接受镜像_拒绝其它值() {
        let dir = temp_dir("model-source");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        // 旧数据没有这个键：默认官方源
        std::fs::write(&path, json!({ "asr_provider": "whisper" }).to_string()).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.model_download_source, "official");

        apply_settings_update(&mut settings, &json!({ "model_download_source": "mirror" }), Platform::Windows, &crypto)
            .unwrap();
        assert_eq!(settings.model_download_source, "mirror");
        assert_eq!(settings.public_view(Platform::Windows)["model_download_source"], "mirror");
        settings.save(&path).unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Windows).model_download_source, "mirror");

        let error = apply_settings_update(
            &mut settings,
            &json!({ "model_download_source": "ftp" }),
            Platform::Windows,
            &crypto,
        )
        .unwrap_err();
        assert!(error.contains("取值非法"), "{error}");
        assert_eq!(settings.model_download_source, "mirror", "非法值不能改动已保存的设置");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 模型目录_旧数据可选_更新空串清空且类型错误拒绝() {
        let dir = temp_dir("models-dir");
        let path = dir.join("settings.json");
        std::fs::write(&path, json!({ "asr_provider": "whisper" }).to_string()).unwrap();
        assert!(UserSettings::load(&path, Platform::Windows).models_dir.is_none());

        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Windows);
        apply_settings_update(&mut settings, &json!({ "models_dir": "  D:/ATT Models  " }), Platform::Windows, &crypto)
            .unwrap();
        assert_eq!(settings.models_dir.as_deref(), Some("D:/ATT Models"));
        settings.save(&path).unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Windows).models_dir.as_deref(), Some("D:/ATT Models"));

        apply_settings_update(&mut settings, &json!({ "models_dir": "   " }), Platform::Windows, &crypto).unwrap();
        assert!(settings.models_dir.is_none(), "空串恢复默认目录");

        let error = apply_settings_update(&mut settings, &json!({ "models_dir": 123 }), Platform::Windows, &crypto)
            .unwrap_err();
        assert!(error.contains("models_dir") && error.contains("字符串"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deepseek_设置_旧数据兜底与密钥只存密文() {
        let dir = temp_dir("deepseek");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();

        // 旧 settings.json 没有 DeepSeek 字段：默认值补齐，原有配置不丢
        std::fs::write(&path, json!({ "asr_provider": "chatgpt_asr", "auto_optimize": true }).to_string()).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.asr_provider, "chatgpt_asr");
        assert!(settings.auto_optimize);
        assert_eq!(settings.deepseek_asr_endpoint, crate::stt::deepseek::DEFAULT_ENDPOINT);
        assert_eq!(settings.deepseek_asr_timeout_seconds, 120);
        assert!(settings.deepseek_asr_api_key_encrypted.is_none());

        // 密钥只以密文落盘；GET 视图只给 *_set
        let body = json!({
            "asr_provider": "deepseek_asr",
            "deepseek_asr_api_key": "sk-deepseek-123",
            "deepseek_asr_endpoint": "https://api.deepseek.com/v1/tools/asr",
            "deepseek_asr_timeout_seconds": 90,
        });
        let outcome = apply_settings_update(&mut settings, &body, Platform::Windows, &crypto).unwrap();
        // 接入点与默认值相同：值没变，不算运行时变更
        assert!(!outcome.runtime_keys_changed.contains(&"deepseek_asr_endpoint"));
        assert!(outcome.runtime_keys_changed.contains(&"deepseek_asr_timeout_seconds"));
        assert_eq!(settings.deepseek_asr_timeout_seconds, 90);
        let cipher = settings.deepseek_asr_api_key_encrypted.clone().unwrap();
        assert_ne!(cipher, "sk-deepseek-123");
        assert_eq!(crypto.decrypt(&cipher).as_deref(), Some("sk-deepseek-123"));
        settings.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-deepseek-123"));
        let view = UserSettings::load(&path, Platform::Windows).public_view(Platform::Windows);
        assert_eq!(view["deepseek_asr_api_key_set"], json!(true));
        assert!(view.get("deepseek_asr_api_key_encrypted").is_none());

        // 清除
        apply_settings_update(&mut settings, &json!({"deepseek_asr_api_key_clear": true}), Platform::Windows, &crypto)
            .unwrap();
        assert!(settings.deepseek_asr_api_key_encrypted.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tinyasr_设置_旧数据默认中文_重启后保留选择_未知模型不写入() {
        let dir = temp_dir("tinyasr");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        std::fs::write(&path, json!({ "asr_provider": "sense_voice" }).to_string()).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!(settings.tinyasr_model, "tinyasr-zh");
        let body = json!({ "asr_provider": "tinyasr", "tinyasr_model": "tinyasr-yue" });
        let outcome = apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        assert!(outcome.runtime_keys_changed.contains(&"tinyasr_model"));
        settings.save(&path).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!((settings.asr_provider.as_str(), settings.tinyasr_model.as_str()), ("tinyasr", "tinyasr-yue"));
        let bad = json!({ "tinyasr_model": "../evil" });
        assert!(apply_settings_update(&mut settings, &bad, Platform::Macos, &crypto).is_err());
        assert_eq!(settings.tinyasr_model, "tinyasr-yue");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 百炼设置_重启后保留引擎地域与密文_旧数据有默认值() {
        let dir = temp_dir("qwen4");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        std::fs::write(&path, json!({ "asr_provider": "qwen_asr" }).to_string()).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!(settings.asr_provider, "qwen_asr", "本地 Qwen3-ASR 的选择不受影响");
        assert_eq!(settings.qwen4_asr_region, "cn-beijing");

        let body = json!({
            "asr_provider": "qwen4_asr",
            "qwen4_asr_api_key": "sk-bailian-123",
            "qwen4_asr_workspace_id": "ws-abc",
            "qwen4_asr_region": "ap-southeast-1",
        });
        apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        settings.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-bailian-123"));

        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!(settings.asr_provider, "qwen4_asr");
        assert_eq!(settings.qwen4_asr_region, "ap-southeast-1");
        assert_eq!(settings.qwen4_asr_workspace_id, "ws-abc");
        let cipher = settings.qwen4_asr_api_key_encrypted.clone().unwrap();
        assert_eq!(crypto.decrypt(&cipher).as_deref(), Some("sk-bailian-123"));
        let view = settings.public_view(Platform::Macos);
        assert_eq!(view["qwen4_asr_api_key_set"], json!(true));
        assert!(view.get("qwen4_asr_api_key_encrypted").is_none());

        let bad = json!({ "qwen4_asr_region": "us-east-1" });
        assert!(apply_settings_update(&mut settings, &bad, Platform::Macos, &crypto).is_err());
        assert_eq!(settings.qwen4_asr_region, "ap-southeast-1");
        let clear = json!({ "qwen4_asr_api_key_clear": true });
        apply_settings_update(&mut settings, &clear, Platform::Macos, &crypto).unwrap();
        assert!(settings.qwen4_asr_api_key_encrypted.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 豆包网页设置_默认30秒_保存重读_范围校验() {
        let dir = temp_dir("doubao-web");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.doubao_web_timeout_seconds, 30);

        let outcome = apply_settings_update(
            &mut settings,
            &json!({ "asr_provider": "doubao_web_asr", "doubao_web_timeout_seconds": 75 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert!(outcome.runtime_keys_changed.contains(&"doubao_web_timeout_seconds"));
        settings.save(&path).unwrap();
        let reloaded = UserSettings::load(&path, Platform::Windows);
        assert_eq!(reloaded.asr_provider, "doubao_web_asr");
        assert_eq!(reloaded.doubao_web_timeout_seconds, 75);
        assert_eq!(reloaded.public_view(Platform::Windows)["doubao_web_timeout_seconds"], json!(75));

        for invalid in [9, 301] {
            let error = apply_settings_update(
                &mut settings,
                &json!({ "doubao_web_timeout_seconds": invalid }),
                Platform::Windows,
                &crypto,
            )
            .unwrap_err();
            assert!(error.contains("doubao_web_timeout_seconds") && error.contains("10~300"), "{error}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 微信输入法语音_旧数据兜底_pid与超时校验() {
        let dir = temp_dir("wetype");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        std::fs::write(&path, json!({ "asr_provider": "doubao_asr" }).to_string()).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.wetype_asr_timeout_seconds, 60);
        assert_eq!(settings.wetype_asr_pid, 0);

        let outcome = apply_settings_update(
            &mut settings,
            &json!({ "asr_provider": "wetype_asr", "wetype_asr_timeout_seconds": 90, "wetype_asr_pid": 20656 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert!(outcome.runtime_keys_changed.contains(&"wetype_asr_timeout_seconds"));
        assert!(outcome.runtime_keys_changed.contains(&"wetype_asr_pid"));
        assert_eq!(settings.asr_provider, "wetype_asr");
        assert_eq!(settings.wetype_asr_timeout_seconds, 90);
        assert_eq!(settings.wetype_asr_pid, 20656);

        assert!(
            apply_settings_update(&mut settings, &json!({ "wetype_asr_pid": -1 }), Platform::Windows, &crypto).is_err()
        );
        assert_eq!(settings.wetype_asr_pid, 20656, "非法 PID 不能留下");

        apply_settings_update(
            &mut settings,
            &json!({ "wetype_asr_timeout_seconds": 1, "wetype_asr_pid": 0 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert_eq!(settings.wetype_asr_timeout_seconds, 10, "超时夹到允许下限");
        assert_eq!(settings.wetype_asr_pid, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 剪贴板上限_默认不限_范围校验() {
        let dir = temp_dir("clipboard-limits");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"asr_provider":"doubao_asr"}"#).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!((settings.clipboard_max_items, settings.clipboard_retention_days), (0, 0), "旧数据 = 不限");

        let crypto = Crypto::load_or_create(&dir).unwrap();
        apply_settings_update(
            &mut settings,
            &json!({ "clipboard_max_items": 50, "clipboard_retention_days": 30.0 }),
            Platform::Macos,
            &crypto,
        )
        .unwrap();
        assert_eq!((settings.clipboard_max_items, settings.clipboard_retention_days), (50, 30));
        for bad in [json!({ "clipboard_max_items": -1 }), json!({ "clipboard_retention_days": 99_999 })] {
            assert!(apply_settings_update(&mut settings, &bad, Platform::Macos, &crypto).is_err(), "{bad}");
        }
        assert_eq!((settings.clipboard_max_items, settings.clipboard_retention_days), (50, 30), "越界值不能留下");
        settings.save(&path).unwrap();
        let reloaded = UserSettings::load(&path, Platform::Macos);
        assert_eq!((reloaded.clipboard_max_items, reloaded.clipboard_retention_days), (50, 30));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 录音音频保留天数_默认永久_范围校验() {
        let dir = temp_dir("audio-retention");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"asr_provider":"doubao_asr"}"#).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!(settings.audio_retention_days, 0, "旧数据 = 永久保留");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        apply_settings_update(&mut settings, &json!({ "audio_retention_days": 30 }), Platform::Macos, &crypto).unwrap();
        assert_eq!(settings.audio_retention_days, 30);
        assert!(apply_settings_update(&mut settings, &json!({ "audio_retention_days": -1 }), Platform::Macos, &crypto)
            .is_err());
        assert_eq!(settings.audio_retention_days, 30, "越界值不能留下");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 持久api令牌_首次开启生成_重启保持_关闭后密文不外发() {
        let dir = temp_dir("api-token");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"asr_provider":"doubao_asr"}"#).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert!(!settings.api_token_enabled, "旧数据默认关闭");
        assert!(settings.api_token_encrypted.is_none());
        let crypto = Crypto::load_or_create(&dir).unwrap();

        apply_settings_update(&mut settings, &json!({ "api_token_enabled": true }), Platform::Macos, &crypto).unwrap();
        let token = crypto.decrypt(settings.api_token_encrypted.as_deref().unwrap()).unwrap();
        assert!(token.starts_with("att_") && token.len() > 40, "持久令牌需要足够随机: {token}");
        settings.save(&path).unwrap();

        // 重启（重新加载 settings.json）后仍是同一令牌
        let reloaded = UserSettings::load(&path, Platform::Macos);
        assert!(reloaded.api_token_enabled);
        assert_eq!(crypto.decrypt(reloaded.api_token_encrypted.as_deref().unwrap()).unwrap(), token);

        // 前端整份设置回存（开关仍是 true）不能换令牌
        apply_settings_update(&mut settings, &json!({ "api_token_enabled": true }), Platform::Macos, &crypto).unwrap();
        assert_eq!(crypto.decrypt(settings.api_token_encrypted.as_deref().unwrap()).unwrap(), token);

        // 显式重新生成会替换密文；开关状态不变，旧明文立即不再存在
        apply_settings_update(&mut settings, &json!({ "api_token_regenerate": true }), Platform::Macos, &crypto)
            .unwrap();
        let regenerated = crypto.decrypt(settings.api_token_encrypted.as_deref().unwrap()).unwrap();
        assert!(settings.api_token_enabled, "重新生成不应改变开关状态");
        assert_ne!(regenerated, token);
        assert!(regenerated.starts_with("att_") && regenerated.len() > 40);

        let view = settings.public_view(Platform::Macos);
        assert_eq!(view["api_token_enabled"], true);
        assert_eq!(view["api_token_set"], true);
        assert!(view.get("api_token_encrypted").is_none(), "密文不能出现在 GET 视图");

        apply_settings_update(&mut settings, &json!({ "api_token_enabled": false }), Platform::Macos, &crypto).unwrap();
        assert!(!settings.api_token_enabled);
        assert!(settings.api_token_encrypted.is_some(), "关闭只停用，不销毁令牌");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 加载_退役数据面与qwen设置_旧文件仍可读取() {
        let dir = temp_dir("retired-fields");
        let path = dir.join("settings.json");
        let retired = [
            "api_transcribe_allowed_dirs",
            "qwen_asr_dtype",
            "qwen_asr_return_timestamps",
            "qwen_asr_use_forced_aligner",
            "qwen_asr_forced_aligner_model",
        ];
        for key in retired {
            assert!(RETIRED_SETTINGS_KEYS.contains(&key), "{key} 应列入退役键");
        }
        std::fs::write(
            &path,
            json!({
                "asr_provider": "deepseek_asr",
                "auto_optimize": true,
                "api_transcribe_allowed_dirs": "旧版异常类型也不能拖垮设置",
                "qwen_asr_dtype": {"legacy": true},
                "qwen_asr_return_timestamps": "legacy",
                "qwen_asr_use_forced_aligner": [],
                "qwen_asr_forced_aligner_model": 42
            })
            .to_string(),
        )
        .unwrap();

        let settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!(settings.asr_provider, "deepseek_asr");
        assert!(settings.auto_optimize);

        settings.save(&path).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for key in retired {
            assert!(saved.get(key).is_none(), "保存后不应继续写入退役键 {key}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 上次运行版本_旧数据为空串_前端保存带回来也不改() {
        let dir = temp_dir("last-run-version");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"asr_provider":"doubao_asr"}"#).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!(settings.last_run_version, "", "旧数据没有该字段 = 空串");

        let crypto = Crypto::load_or_create(&dir).unwrap();
        apply_settings_update(&mut settings, &json!({ "last_run_version": "9.9.9" }), Platform::Macos, &crypto)
            .unwrap();
        assert_eq!(settings.last_run_version, "", "只由启动流程写入，不在 PUT 白名单里");

        settings.last_run_version = "2.9.0".into();
        settings.save(&path).unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Macos).last_run_version, "2.9.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn asr_language_接受自动检测并原样落盘() {
        let dir = temp_dir("asr-language");
        let path = dir.join("settings.json");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Macos);

        let outcome =
            apply_settings_update(&mut settings, &json!({ "asr_language": "auto" }), Platform::Macos, &crypto).unwrap();
        assert_eq!(settings.asr_language, "auto");
        assert!(outcome.runtime_keys_changed.contains(&"asr_language"));

        settings.save(&path).unwrap();
        assert_eq!(UserSettings::load(&path, Platform::Macos).asr_language, "auto");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 单个字段类型不对_只重置这几个键_其余设置与密文保留() {
        let dir = temp_dir("per-key");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            json!({
                "asr_provider": "whisper",
                "auto_copy_to_clipboard": false,
                "silence_level": -30,
                "doubao_asr_api_key_encrypted": "gAAAAB-doubao-cipher",
                "deepseek_asr_api_key_encrypted": "gAAAAB-deepseek-cipher",
                "last_run_version": "2.11.0",
                "silence_threshold": "1.5",
                "recording_mode": null,
                "auto_optimize": 1
            })
            .to_string(),
        )
        .unwrap();
        let defaults = UserSettings::with_platform(Platform::Windows);
        let settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.silence_threshold, defaults.silence_threshold);
        assert_eq!(settings.recording_mode, defaults.recording_mode);
        assert_eq!(settings.auto_optimize, defaults.auto_optimize);
        assert_eq!(settings.asr_provider, "whisper");
        assert!(!settings.auto_copy_to_clipboard);
        assert_eq!(settings.silence_level, -30);
        assert_eq!(settings.doubao_asr_api_key_encrypted.as_deref(), Some("gAAAAB-doubao-cipher"));
        assert_eq!(settings.deepseek_asr_api_key_encrypted.as_deref(), Some("gAAAAB-deepseek-cipher"));
        assert_eq!(settings.last_run_version, "2.11.0", "版本号保留：不会因为回落触发启动写盘");
        assert!(bad_backups(&dir).is_empty(), "合法 JSON 只是个别字段不对，不另存坏文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 带_utf8_bom_的设置文件正常读取() {
        let dir = temp_dir("bom");
        let path = dir.join("settings.json");
        let body = json!({ "asr_provider": "whisper", "doubao_asr_api_key_encrypted": "gAAAAB-cipher" }).to_string();
        std::fs::write(&path, format!("\u{feff}{body}")).unwrap();
        let settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.asr_provider, "whisper");
        assert_eq!(settings.doubao_asr_api_key_encrypted.as_deref(), Some("gAAAAB-cipher"));
        assert!(bad_backups(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn bad_backups(dir: &Path) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("settings.json.bad-"))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn 不是合法_json_时另存原文件_之后保存不覆盖它() {
        let dir = temp_dir("invalid-json");
        let path = dir.join("settings.json");
        let broken = r#"{"asr_provider": "whisper", "doubao_asr_api_key_encrypted": "gAAAAB-cipher""#;
        std::fs::write(&path, broken).unwrap();
        let settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.asr_provider, UserSettings::with_platform(Platform::Windows).asr_provider);
        let backups = bad_backups(&dir);
        assert_eq!(backups.len(), 1, "{backups:?}");
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), broken, "原文件原样保留");

        settings.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), broken, "之后的保存不覆盖备份");

        // 顶层不是对象同样另存；同一秒内再坏一次不覆盖上一份备份
        std::fs::write(&path, "[1, 2]").unwrap();
        UserSettings::load(&path, Platform::Windows);
        let backups = bad_backups(&dir);
        assert_eq!(backups.len(), 2, "{backups:?}");
        assert!(backups.iter().any(|backup| std::fs::read_to_string(backup).unwrap() == broken));
        assert!(backups.iter().any(|backup| std::fs::read_to_string(backup).unwrap() == "[1, 2]"));

        // 文件不存在：直接用默认值，不产生备份
        std::fs::remove_file(&path).unwrap();
        UserSettings::load(&path, Platform::Windows);
        assert_eq!(bad_backups(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 运行时键与清理键都是落盘字段名() {
        let saved = serde_json::to_value(UserSettings::with_platform(Platform::Windows)).unwrap();
        for key in MODEL_RUNTIME_KEYS.iter().chain(&[
            "clipboard_max_items",
            "clipboard_retention_days",
            "audio_retention_days",
        ]) {
            assert!(saved.get(*key).is_some(), "{key} 不在 settings.json 里，按值比较会永远判成没变");
        }
    }

    #[test]
    fn 提交与当前相同的值_不算运行时变更也不触发清理() {
        let dir = temp_dir("unchanged");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Windows);
        settings.asr_provider = "whisper".into();
        // 前端自动保存提交整份表单：运行时键和保留期键全部原样带回
        let current = serde_json::to_value(&settings).unwrap();
        let mut body = serde_json::Map::new();
        for key in MODEL_RUNTIME_KEYS.iter().chain(&[
            "clipboard_max_items",
            "clipboard_retention_days",
            "audio_retention_days",
        ]) {
            body.insert((*key).to_string(), current[*key].clone());
        }
        body.insert("auto_copy_to_clipboard".into(), json!(!settings.auto_copy_to_clipboard));
        let outcome = apply_settings_update(&mut settings, &Value::Object(body), Platform::Windows, &crypto).unwrap();
        assert!(outcome.runtime_keys_changed.is_empty(), "{:?}", outcome.runtime_keys_changed);
        assert!(!outcome.clipboard_limits_changed && !outcome.audio_retention_changed);

        let outcome = apply_settings_update(
            &mut settings,
            &json!({ "whisper_model": "small", "asr_provider": "whisper", "audio_retention_days": 7 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert_eq!(outcome.runtime_keys_changed, vec!["whisper_model"], "只报值真正变化的键");
        assert!(outcome.audio_retention_changed && !outcome.clipboard_limits_changed);

        let outcome = apply_settings_update(
            &mut settings,
            &json!({ "clipboard_retention_days": 30 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert!(outcome.clipboard_limits_changed && !outcome.audio_retention_changed);
        assert!(outcome.runtime_keys_changed.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sensevoice_设置项进入运行时白名单并夹取线程数() {
        let dir = temp_dir("sensevoice");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Windows);
        let outcome = apply_settings_update(
            &mut settings,
            &json!({
                "sense_voice_model": "sense-voice-zh-en-ja-ko-yue-int8",
                "sense_voice_use_itn": false,
                "sense_voice_num_threads": 99
            }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert_eq!(settings.sense_voice_model, "sense-voice-zh-en-ja-ko-yue-int8");
        assert!(!settings.sense_voice_use_itn);
        assert_eq!(settings.sense_voice_num_threads, 16);
        for key in ["sense_voice_use_itn", "sense_voice_num_threads"] {
            assert!(outcome.runtime_keys_changed.contains(&key), "{key}");
        }
        assert!(!outcome.runtime_keys_changed.contains(&"sense_voice_model"), "模型与默认值相同，值没变");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 更新_白名单null与类型契约与密钥加解密() {
        let dir = temp_dir("update");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Windows);

        let body = serde_json::json!({
            "asr_provider": "qwen_asr",
            "recording_mode": "streaming",
            "silence_threshold": 2.5,
            "launch_at_login": true,
            "main_window_close_action": "quit",
            "auto_optimize": null,                 // null = 未提供
            "unknown_future_key": 123,             // 未知键静默丢弃
            "doubao_asr_api_key": "sk-test-token"
        });
        let outcome = apply_settings_update(&mut settings, &body, Platform::Windows, &crypto).unwrap();
        assert_eq!(settings.asr_provider, "qwen_asr");
        assert_eq!(settings.recording_mode, "streaming");
        assert!(settings.launch_at_login);
        assert_eq!(settings.main_window_close_action, "quit");
        assert!(!settings.auto_optimize, "null 未提供 → 保持原值");
        assert!(outcome.runtime_keys_changed.contains(&"asr_provider"));
        let cipher = settings.doubao_asr_api_key_encrypted.clone().unwrap();
        assert_eq!(crypto.decrypt(&cipher).as_deref(), Some("sk-test-token"));

        // 类型非法 → 中文错误
        let bad = serde_json::json!({"auto_optimize": "yes"});
        let err = apply_settings_update(&mut settings, &bad, Platform::Windows, &crypto).unwrap_err();
        assert!(err.contains("auto_optimize") && err.contains("布尔"), "错误信息应包含字段名与期望类型: {err}");
        let bad = serde_json::json!({"main_window_close_action": "sleep"});
        let err = apply_settings_update(&mut settings, &bad, Platform::Windows, &crypto).unwrap_err();
        assert!(err.contains("main_window_close_action") && err.contains("取值非法"), "错误信息应说明非法取值: {err}");

        // 清除密钥
        let clear = serde_json::json!({"doubao_asr_api_key_clear": true});
        apply_settings_update(&mut settings, &clear, Platform::Windows, &crypto).unwrap();
        assert!(settings.doubao_asr_api_key_encrypted.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 时间戳工具_rfc3339() {
        assert!(now_rfc3339().ends_with("Z") || now_rfc3339().contains('+'));
    }

    /// 回归锁：Python/前端写出的浮点数（-40.0）不得让 settings.json 整体解析失败
    /// （曾导致全部设置回落默认值，保存时覆盖用户真实配置）。
    #[test]
    fn 加载_浮点数整数字段_宽容取整不回落默认() {
        let dir = temp_dir("float");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "asr_provider": "chatgpt_asr",
                "silence_level": -40.0,                 // Python 历史数据实况
                "qwen_asr_max_new_tokens": 448.0,       // 同类风险字段
                "chatgpt_asr_timeout_seconds": 90.0,
                "auto_optimize": true
            })
            .to_string(),
        )
        .unwrap();

        let settings = UserSettings::load(&path, Platform::Windows);
        assert_eq!(settings.asr_provider, "chatgpt_asr", "用户配置必须保留，不得回落默认");
        assert_eq!(settings.silence_level, -40, "浮点整数应取整读取");
        assert_eq!(settings.qwen_asr_max_new_tokens, 448);
        assert_eq!(settings.chatgpt_asr_timeout_seconds, 90);
        assert!(settings.auto_optimize);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归锁：PUT 收到浮点数（前端滑杆常见）应取整保存而非报错。
    #[test]
    fn 更新_浮点数整数字段_取整保存() {
        let dir = temp_dir("float-put");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Windows);

        let body = serde_json::json!({ "silence_level": -35.5, "chatgpt_asr_timeout_seconds": 60.0 });
        apply_settings_update(&mut settings, &body, Platform::Windows, &crypto).unwrap();
        assert_eq!(settings.silence_level, -36, "浮点按四舍五入取整");
        assert_eq!(settings.chatgpt_asr_timeout_seconds, 60);

        // 非数字仍是 400 中文错误
        let bad = serde_json::json!({ "silence_level": "loud" });
        let err = apply_settings_update(&mut settings, &bad, Platform::Windows, &crypto).unwrap_err();
        assert!(err.contains("silence_level") && err.contains("整数"), "错误信息应包含字段名与期望类型: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 更新_摇动唤出_阈值限定范围_旧数据默认关闭() {
        let dir = temp_dir("mouse-shake");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings: UserSettings = serde_json::from_value(json!({})).unwrap();
        assert!(!settings.mouse_shake_enabled);
        assert_eq!(settings.mouse_shake_rounds, 1.0);
        assert_eq!(settings.mouse_shake_hold_seconds, 3.0);

        let body = json!({ "mouse_shake_enabled": true, "mouse_shake_rounds": 0.75 });
        apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        assert!(settings.mouse_shake_enabled);
        assert_eq!(settings.mouse_shake_rounds, 0.75);

        for bad in [json!(0.5), json!(5), json!("1")] {
            let body = json!({ "mouse_shake_rounds": bad });
            let error = apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap_err();
            assert!(error.contains("mouse_shake_rounds"), "{error}");
        }
        assert_eq!(settings.mouse_shake_rounds, 0.75);

        let body = json!({ "mouse_shake_hold_seconds": 5 });
        apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        assert_eq!(settings.mouse_shake_hold_seconds, 5.0);
        for bad in [json!(0), json!(31), json!("3")] {
            let body = json!({ "mouse_shake_hold_seconds": bad });
            let error = apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap_err();
            assert!(error.contains("mouse_shake_hold_seconds"), "{error}");
        }
        assert_eq!(settings.mouse_shake_hold_seconds, 5.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 更新_本地模型空闲释放分钟数_支持关闭且拒绝负数() {
        let dir = temp_dir("local-idle-minutes");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Windows);

        apply_settings_update(
            &mut settings,
            &json!({ "local_model_idle_unload_minutes": 0 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert_eq!(settings.local_model_idle_unload_minutes, 0);

        apply_settings_update(
            &mut settings,
            &json!({ "local_model_idle_unload_minutes": 2.6 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap();
        assert_eq!(settings.local_model_idle_unload_minutes, 3);

        let err = apply_settings_update(
            &mut settings,
            &json!({ "local_model_idle_unload_minutes": -1 }),
            Platform::Windows,
            &crypto,
        )
        .unwrap_err();
        assert!(err.contains("local_model_idle_unload_minutes") && err.contains("不能为负数"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 剪贴板悬浮框_旧数据补默认绑定_公共视图带开关与快捷键() {
        let dir = temp_dir("panel-load");
        let path = dir.join("settings.json");
        std::fs::write(&path, serde_json::json!({
            "hotkeys": [{"action": "record", "trigger": "hold", "modifiers": {"alt": true, "meta": true}, "enabled": true}]
        }).to_string()).unwrap();

        let settings = UserSettings::load(&path, Platform::Macos);
        assert!(settings.binding_of(HotkeyAction::ClipboardPanel).is_some_and(|binding| binding.enabled));
        assert_eq!(settings.clipboard_panel_enter_action, "paste");
        assert_eq!(
            (settings.clipboard_panel_height, settings.clipboard_panel_max_width),
            (244, 1280),
            "旧数据补默认尺寸"
        );
        let view = settings.public_view(Platform::Macos);
        assert_eq!(view["clipboard_panel_enabled"], true);
        assert_eq!(view["clipboard_panel_hotkey"]["display"], "⌃⌥V");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 显示主窗口_旧数据补默认绑定_默认为空_改键与撞键() {
        let dir = temp_dir("show-main");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "hotkeys": [{"action": "record", "trigger": "hold", "modifiers": {"alt": true, "meta": true}, "enabled": true}]
            })
            .to_string(),
        )
        .unwrap();

        let mut settings = UserSettings::load(&path, Platform::Macos);
        let binding = settings.binding_of(HotkeyAction::ShowMainWindow).unwrap();
        assert!(!binding.enabled, "旧数据补的默认绑定为空");
        assert_eq!(binding.trigger, TriggerMode::Toggle);
        let view = settings.public_view(Platform::Macos);
        assert_eq!(view["show_main_window_enabled"], false);
        assert!(view["show_main_window_hotkey"]["display"].is_string());

        let crypto = Crypto::load_or_create(&dir).unwrap();
        apply_settings_update(
            &mut settings,
            &serde_json::json!({
                "show_main_window_hotkey": {"modifiers": ["ctrl", "alt"], "key": "m"},
                "show_main_window_enabled": true
            }),
            Platform::Macos,
            &crypto,
        )
        .unwrap();
        let binding = settings.binding_of(HotkeyAction::ShowMainWindow).unwrap();
        assert!(binding.enabled);
        assert_eq!(binding.display(Platform::Macos), "⌃⌥M");

        // 和剪贴板悬浮框默认的 ⌃⌥V 撞键：拒绝保存
        let err = apply_settings_update(
            &mut settings,
            &serde_json::json!({"show_main_window_hotkey": {"modifiers": ["ctrl", "alt"], "key": "v"}}),
            Platform::Macos,
            &crypto,
        )
        .unwrap_err();
        assert_eq!(err, "显示主窗口的快捷键与剪贴板悬浮框快捷键相同，请换一个");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 剪贴板悬浮框_改键开关回车行为_带回旧hotkeys也不覆盖() {
        let dir = temp_dir("panel-update");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Macos);
        let stale_hotkeys = serde_json::to_value(&settings.hotkeys).unwrap();

        let body = serde_json::json!({
            "hotkeys": stale_hotkeys,
            "clipboard_panel_hotkey": {"modifiers": ["cmd", "shift"], "key": "b"},
            "clipboard_panel_enabled": false,
            "clipboard_panel_enter_action": "copy"
        });
        apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        let binding = settings.binding_of(HotkeyAction::ClipboardPanel).unwrap();
        assert_eq!(binding.display(Platform::Macos), "⌘⇧B");
        assert_eq!(binding.trigger, TriggerMode::Toggle, "改键不改触发模式");
        assert!(!settings.binding_of(HotkeyAction::ClipboardPanel).unwrap().enabled);
        assert_eq!(settings.clipboard_panel_enter_action, "copy");

        // 尺寸只由悬浮框拖动写入：设置页 PUT 带回的旧值被忽略
        settings.set_clipboard_panel_size(1600, 300);
        let stale = serde_json::json!({"clipboard_panel_height": 244, "clipboard_panel_max_width": 1280});
        apply_settings_update(&mut settings, &stale, Platform::Macos, &crypto).unwrap();
        assert_eq!((settings.clipboard_panel_max_width, settings.clipboard_panel_height), (1600, 300));
        settings.set_clipboard_panel_size(100, 999);
        assert_eq!(settings.clipboard_panel_height, CLIPBOARD_PANEL_HEIGHT_RANGE.1, "高度夹到范围内");
        assert_eq!(settings.clipboard_panel_max_width, CLIPBOARD_PANEL_WIDTH_RANGE.0, "宽度夹到范围内");
        settings.set_clipboard_panel_size(0, 244);
        assert_eq!(settings.clipboard_panel_max_width, 0, "0 = 铺满屏幕");
        settings.reset_clipboard_panel_size();
        assert_eq!((settings.clipboard_panel_max_width, settings.clipboard_panel_height), (1280, 244));

        // 位置同理：只由拖动写入，PUT 带回的旧值忽略；负数夹成贴底，恢复默认回到贴底
        settings.set_clipboard_panel_offset(320);
        let stale = serde_json::json!({"clipboard_panel_bottom_offset": 0});
        apply_settings_update(&mut settings, &stale, Platform::Macos, &crypto).unwrap();
        assert_eq!(settings.clipboard_panel_bottom_offset, 320);
        settings.set_clipboard_panel_offset(-5);
        assert_eq!(settings.clipboard_panel_bottom_offset, 0);
        settings.set_clipboard_panel_offset(200);
        settings.reset_clipboard_panel_position();
        assert_eq!(settings.clipboard_panel_bottom_offset, 0);

        let bad = serde_json::json!({"clipboard_panel_enter_action": "type"});
        assert!(apply_settings_update(&mut settings, &bad, Platform::Macos, &crypto).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 剪贴板悬浮框_与录音撞键时拒绝_关掉后放行() {
        let dir = temp_dir("panel-conflict");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Macos);
        let same = serde_json::json!({"clipboard_panel_hotkey": {"modifiers": ["cmd", "shift"], "key": "r"}});
        let err = apply_settings_update(&mut settings, &same, Platform::Macos, &crypto).unwrap_err();
        assert!(err.contains("录音快捷键"), "{err}");

        let mut settings = UserSettings::with_platform(Platform::Macos);
        let disabled = serde_json::json!({
            "clipboard_panel_hotkey": {"modifiers": ["cmd", "shift"], "key": "r"},
            "clipboard_panel_enabled": false
        });
        assert!(apply_settings_update(&mut settings, &disabled, Platform::Macos, &crypto).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 助手快捷键_默认为空_按技能保存_拒绝与旧动作和技能互撞() {
        let dir = temp_dir("assistant-hotkeys");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let platform = Platform::Windows;
        let mut settings = UserSettings::with_platform(platform);
        for action in [HotkeyAction::AssistantOpen, HotkeyAction::AssistantVoice] {
            assert!(!settings.binding_of(action).unwrap().enabled);
        }
        assert_eq!(HotkeyAction::AssistantVoice.trigger(), TriggerMode::Hold);
        let body = json!({
            "assistant_open_enabled": true, "assistant_open_hotkey": { "modifiers": ["ctrl", "alt"], "key": "b" },
            "assistant_voice_enabled": true, "assistant_voice_hotkey": { "modifiers": ["ctrl", "alt"], "key": "q" },
            "assistant_skill_hotkeys": { "foo": { "modifiers": ["alt"], "key": "z" }, "bar": { "modifiers": ["alt"], "key": "y" } }
        });
        apply_settings_update(&mut settings, &body, platform, &crypto).unwrap();
        let path = dir.join("settings.json");
        settings.save(&path).unwrap();
        let reloaded = UserSettings::load(&path, platform);
        let view = reloaded.public_view(platform);
        assert_eq!(view["assistant_skill_hotkeys"]["foo"]["display"], "Alt+Z");
        assert_eq!(view["assistant_voice_hotkey"]["display"], "Ctrl+Alt+Q");
        let mut invalid = body.clone();
        for combo in [
            view["assistant_open_hotkey"].clone(),
            view["assistant_voice_hotkey"].clone(),
            view["assistant_skill_hotkeys"]["bar"].clone(),
            view["hotkey"].clone(),
            json!({"modifiers":["alt"], "key":"F12"}),
        ] {
            invalid["assistant_skill_hotkeys"]["foo"] = combo;
            assert!(apply_settings_update(&mut settings.clone(), &invalid, platform, &crypto).is_err());
        }
        apply_settings_update(&mut settings, &json!({"assistant_skill_hotkeys":{}}), platform, &crypto).unwrap();
        assert!(settings.assistant_skill_hotkeys.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 更新快捷键_拒绝所有不合规的启用组合() {
        let dir = temp_dir("hotkey-validation");
        let crypto = Crypto::load_or_create(&dir).unwrap();

        let cases = [
            (
                json!({"action": "record", "trigger": "hold", "modifiers": {}, "enabled": true}),
                "按住录音的快捷键不能为空，请先录入组合键",
            ),
            (
                json!({"action": "record", "trigger": "hold", "modifiers": {"ctrl": true}, "enabled": true}),
                "按住录音的快捷键需要至少一个修饰键；只用修饰键时至少两个；主键只能是字母或数字",
            ),
            (
                json!({"action": "record", "trigger": "hold", "modifiers": {}, "hid_key": 21, "enabled": true}),
                "按住录音的快捷键需要至少一个修饰键；只用修饰键时至少两个；主键只能是字母或数字",
            ),
            (
                json!({"action": "record", "trigger": "hold", "modifiers": {"ctrl": true}, "hid_key": 144, "enabled": true}),
                "按住录音的快捷键需要至少一个修饰键；只用修饰键时至少两个；主键只能是字母或数字",
            ),
        ];

        for (binding, expected) in cases {
            let mut settings = UserSettings::with_platform(Platform::Macos);
            let body = json!({ "hotkeys": [binding] });
            let err = apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap_err();
            assert_eq!(err, expected);
        }

        let mut settings = UserSettings::with_platform(Platform::Macos);
        let disabled = json!({
            "hotkeys": [{"action": "record", "trigger": "hold", "modifiers": {}, "enabled": false}]
        });
        apply_settings_update(&mut settings, &disabled, Platform::Macos, &crypto).unwrap();
        assert!(!settings.binding_of(HotkeyAction::Record).unwrap().enabled, "未启用的非法组合可以保留");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 加载快捷键_停用不合规绑定且保留其他设置() {
        let dir = temp_dir("hotkey-load-validation");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            json!({
                "asr_provider": "doubao_asr",
                "auto_optimize": true,
                "hotkeys": [
                    {"action": "record", "trigger": "hold", "modifiers": {}, "enabled": true}
                ]
            })
            .to_string(),
        )
        .unwrap();

        let settings = UserSettings::load(&path, Platform::Macos);
        let record = settings.binding_of(HotkeyAction::Record).unwrap();
        assert!(!record.enabled);
        assert!(record.modifiers.is_empty() && record.hid_key.is_none(), "只停用，不改原组合");
        assert_eq!(settings.asr_provider, "doubao_asr");
        assert!(settings.auto_optimize);
        assert_eq!(settings.public_view(Platform::Macos)["hotkey_enabled"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 点按录音_旧数据补空绑定_可与按住录音分键_同键只能启用一种() {
        let dir = temp_dir("record-toggle");
        let path = dir.join("settings.json");
        std::fs::write(&path, serde_json::json!({
            "hotkeys": [{"action": "record", "trigger": "hold", "modifiers": {"alt": true, "meta": true}, "enabled": true}]
        }).to_string()).unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        let toggle = settings.binding_of(HotkeyAction::RecordToggle).unwrap();
        assert!(!toggle.enabled, "旧数据补上的点按录音默认为空");
        assert_eq!(toggle.trigger, TriggerMode::Toggle);
        let view = settings.public_view(Platform::Macos);
        assert_eq!(view["hotkey"]["display"], "⌘⌥");
        assert_eq!(view["hotkey_enabled"], true);
        assert_eq!(view["record_toggle_enabled"], false);

        // 分键：两种都启用
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let body = serde_json::json!({
            "record_toggle_hotkey": {"modifiers": ["cmd", "shift"], "key": "t"},
            "record_toggle_enabled": true
        });
        let outcome = apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        assert!(outcome.restart_hotkey_backend);
        let toggle = settings.binding_of(HotkeyAction::RecordToggle).unwrap();
        assert_eq!((toggle.display(Platform::Macos), toggle.enabled), ("⌘⇧T".to_string(), true));
        assert!(settings.binding_of(HotkeyAction::Record).unwrap().enabled);

        // 同键且都启用：拒绝，提示先清空一个
        let same = serde_json::json!({"record_toggle_hotkey": {"modifiers": ["cmd", "alt"]}});
        let err = apply_settings_update(&mut settings.clone(), &same, Platform::Macos, &crypto).unwrap_err();
        assert!(err.contains("先清空"), "{err}");

        // 同键、清空按住录音：放行，只剩点按
        let switch =
            serde_json::json!({"record_toggle_hotkey": {"modifiers": ["cmd", "alt"]}, "hotkey_enabled": false});
        apply_settings_update(&mut settings, &switch, Platform::Macos, &crypto).unwrap();
        assert!(!settings.binding_of(HotkeyAction::Record).unwrap().enabled);
        assert_eq!(
            settings.binding_of(HotkeyAction::Record).unwrap().display(Platform::Macos),
            "⌘⌥",
            "清空只关开关，组合保留"
        );
        assert_eq!(settings.public_view(Platform::Macos)["hotkey_enabled"], false);
        settings.save(&path).unwrap();
        let reloaded = UserSettings::load(&path, Platform::Macos);
        assert!(!reloaded.binding_of(HotkeyAction::Record).unwrap().enabled, "保存后重新读取仍为空");
        assert!(reloaded.binding_of(HotkeyAction::RecordToggle).unwrap().enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 点按录音_旧数据录音绑定为点按时挪成点按录音() {
        let dir = temp_dir("record-toggle-migrate");
        let path = dir.join("settings.json");
        std::fs::write(&path, serde_json::json!({
            "hotkeys": [{"action": "record", "trigger": "toggle", "modifiers": {"alt": true, "meta": true}, "enabled": true}]
        }).to_string()).unwrap();
        let settings = UserSettings::load(&path, Platform::Windows);
        let toggle = settings.binding_of(HotkeyAction::RecordToggle).unwrap();
        assert!(toggle.enabled);
        assert_eq!(toggle.display(Platform::Windows), "Win+Alt");
        let hold = settings.binding_of(HotkeyAction::Record).unwrap();
        assert!(!hold.enabled, "按住录音留空，行为与旧版一致");
        assert_eq!(hold.trigger, TriggerMode::Hold);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 优化选中文本_旧数据补默认绑定_改键开关预设_撞键拒绝() {
        let dir = temp_dir("rewrite");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "asr_provider": "doubao_asr",
                "hotkeys": [
                    {"action": "record", "trigger": "hold", "modifiers": {"alt": true, "meta": true}, "enabled": true},
                    {"action": "future_action", "trigger": "toggle", "modifiers": {"ctrl": true}, "enabled": true}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let mut settings = UserSettings::load(&path, Platform::Macos);
        assert_eq!(settings.asr_provider, "doubao_asr", "认不出的绑定不拖垮整份设置");
        assert_eq!(settings.binding_of(HotkeyAction::Record).unwrap().display(Platform::Macos), "⌘⌥");
        assert!(settings.rewrite_preset_id.is_none(), "默认跟随默认预设");
        assert!(!settings.auto_download_updates, "旧数据没有该字段 = 不自动下载更新");
        let view = settings.public_view(Platform::Macos);
        assert_eq!(view["auto_download_updates"], false);
        assert_eq!(view["rewrite_hotkey"]["display"], "⌥A");
        assert_eq!(view["rewrite_enabled"], true);
        assert_eq!(view["voice_rewrite_hotkey"]["display"], "");
        assert_eq!(view["voice_rewrite_enabled"], false);

        let crypto = Crypto::load_or_create(&dir).unwrap();
        let body = serde_json::json!({
            "rewrite_hotkey": {"modifiers": ["ctrl", "alt"], "key": "p"},
            "rewrite_enabled": false,
            "rewrite_preset_id": "preset-程序员模式"
        });
        let outcome = apply_settings_update(&mut settings, &body, Platform::Macos, &crypto).unwrap();
        assert!(outcome.restart_hotkey_backend);
        let binding = settings.binding_of(HotkeyAction::RewriteSelection).unwrap();
        assert_eq!(binding.display(Platform::Macos), "⌃⌥P");
        assert_eq!(binding.trigger, TriggerMode::Toggle);
        assert!(!binding.enabled);
        assert_eq!(settings.rewrite_preset_id.as_deref(), Some("preset-程序员模式"));
        apply_settings_update(&mut settings, &serde_json::json!({"rewrite_preset_id": ""}), Platform::Macos, &crypto)
            .unwrap();
        assert!(settings.rewrite_preset_id.is_none(), "空串 = 跟随默认");

        // 语音改写默认空；录入并启用后是按住动作，空组合的「已启用」会被拒绝
        let voice = serde_json::json!({
            "voice_rewrite_hotkey": {"modifiers": ["ctrl", "shift"], "key": "y"},
            "voice_rewrite_enabled": true
        });
        apply_settings_update(&mut settings, &voice, Platform::Macos, &crypto).unwrap();
        let voice_binding = settings.binding_of(HotkeyAction::VoiceRewriteSelection).unwrap();
        assert_eq!(voice_binding.display(Platform::Macos), "⌃⇧Y");
        assert_eq!(voice_binding.trigger, TriggerMode::Hold);
        assert!(voice_binding.enabled);
        let empty_disabled = serde_json::json!({
            "voice_rewrite_hotkey": {"modifiers": [], "key": null},
            "voice_rewrite_enabled": false
        });
        apply_settings_update(&mut settings, &empty_disabled, Platform::Macos, &crypto).unwrap();
        assert!(!settings.binding_of(HotkeyAction::VoiceRewriteSelection).unwrap().enabled);
        let mut invalid = settings.clone();
        let err = apply_settings_update(
            &mut invalid,
            &serde_json::json!({"voice_rewrite_enabled": true}),
            Platform::Macos,
            &crypto,
        )
        .unwrap_err();
        assert!(err.contains("快捷键不能为空"), "{err}");

        // 自动下载更新：布尔键，保存后重新读取仍保持
        apply_settings_update(
            &mut settings,
            &serde_json::json!({"auto_download_updates": true}),
            Platform::Macos,
            &crypto,
        )
        .unwrap();
        settings.save(&path).unwrap();
        assert!(UserSettings::load(&path, Platform::Macos).auto_download_updates);
        assert!(apply_settings_update(
            &mut settings,
            &serde_json::json!({"auto_download_updates": "yes"}),
            Platform::Macos,
            &crypto
        )
        .is_err());

        // 关着的时候可以和剪贴板悬浮框同键；打开就拒绝
        let same = serde_json::json!({"rewrite_hotkey": {"modifiers": ["ctrl", "alt"], "key": "v"}});
        apply_settings_update(&mut settings, &same, Platform::Macos, &crypto).unwrap();
        let err = apply_settings_update(
            &mut settings,
            &serde_json::json!({"rewrite_enabled": true}),
            Platform::Macos,
            &crypto,
        )
        .unwrap_err();
        assert_eq!(err, "优化选中文本的快捷键与剪贴板悬浮框快捷键相同，请换一个");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 热词_更新时归一化_旧数据结构异常不拖垮整份设置() {
        let dir = temp_dir("hotwords");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Macos);
        let update = serde_json::json!({"asr_hotwords": [" Tauri ", "tauri", "", 3, "落地页"]});
        apply_settings_update(&mut settings, &update, Platform::Macos, &crypto).unwrap();
        assert_eq!(settings.asr_hotwords, vec!["Tauri".to_string(), "落地页".into()]);
        assert!(apply_settings_update(
            &mut settings,
            &serde_json::json!({"asr_hotwords": "Tauri"}),
            Platform::Macos,
            &crypto
        )
        .is_err());

        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"asr_provider": "doubao_asr", "asr_hotwords": "不是数组"}"#).unwrap();
        let loaded = UserSettings::load(&path, Platform::Macos);
        assert_eq!(loaded.asr_provider, "doubao_asr");
        assert!(loaded.asr_hotwords.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qwen_参数上限公开给界面且越界更新被拒绝() {
        let dir = temp_dir("qwen-limits");
        let crypto = Crypto::load_or_create(&dir).unwrap();
        let mut settings = UserSettings::with_platform(Platform::Macos);

        let limits = settings.public_view(Platform::Macos)["qwen_asr_limits"].clone();
        assert_eq!(limits["max_new_tokens"]["max"], att_qwen::QWEN3_ASR_MAX_NEW_TOKENS_RANGE.1);
        assert_eq!(limits["max_audio_seconds"]["max"], att_qwen::QWEN3_ASR_MAX_AUDIO_SECONDS_RANGE.1);

        let audio_error = apply_settings_update(
            &mut settings,
            &serde_json::json!({"qwen_asr_max_audio_seconds": 600}),
            Platform::Macos,
            &crypto,
        )
        .unwrap_err();
        assert!(audio_error.contains("qwen_asr_max_audio_seconds"), "{audio_error}");
        assert_eq!(settings.qwen_asr_max_audio_seconds, 30, "越界更新不得改动原值");

        let token_error = apply_settings_update(
            &mut settings,
            &serde_json::json!({"qwen_asr_max_new_tokens": 2048}),
            Platform::Macos,
            &crypto,
        )
        .unwrap_err();
        assert!(token_error.contains("qwen_asr_max_new_tokens"), "{token_error}");
        assert_eq!(settings.qwen_asr_max_new_tokens, 256, "越界更新不得改动原值");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

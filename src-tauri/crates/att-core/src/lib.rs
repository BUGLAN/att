//! 落墨领域内核，不依赖 Tauri 或平台 GUI，可独立运行测试。

pub mod assistant;
pub mod audio;
pub mod backup;
pub mod clipboard;
pub mod events;
pub mod llm;
pub mod migration;
pub mod prompts;
pub mod records;
pub mod settings;
pub mod skills;
pub mod state;
pub mod storage;
pub mod stt;
pub mod transcribe;
pub mod translate;
pub mod update;

/// 平台标识：沿用 Electron/Node 的命名（前端 stores/settings.js 按
/// 'win32' | 'darwin' | 'linux' 分支默认热键），保持前端零改动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Macos,
    Linux,
}

impl Platform {
    /// 前端兼容字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::Windows => "win32",
            Platform::Macos => "darwin",
            Platform::Linux => "linux",
        }
    }

    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Macos
        } else {
            Platform::Linux
        }
    }
}

/// 当前时间的 RFC3339 字符串（记录 created_at/updated_at 统一格式）。
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

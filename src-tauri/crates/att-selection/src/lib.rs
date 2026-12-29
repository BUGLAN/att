//! 划词翻译的系统侧能力：读取前台应用的选区、识别鼠标选择手势、摆放窗口、临时保管剪贴板。
//!
//! 选区只走系统原生的辅助功能接口，读取过程不碰剪贴板；要不要退回「模拟复制」由调用方决定，
//! 这里只在 [`Reading`] 里说明当前应用适不适合那样做。
//!
//! 坐标统一用全局坐标：macOS 是点，Windows 是物理像素，原点在主显示器左上角。

pub mod geometry;
pub mod gesture;
pub mod pointer;
pub mod snapshot;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as platform;
#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "macos", windows)))]
use unsupported as platform;

pub use geometry::{Area, Rect};

/// 一个应用：`id` 在 macOS 是 bundle id，Windows 是小写的可执行文件名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub pid: u32,
}

/// 读取选区的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    Selected {
        text: String,
        /// 应用给出的选区位置；很多应用只给文字不给坐标
        area: Option<Area>,
        /// 光标下整块都被选中的元素边框：没有坐标时用它避开已选文字
        block: Option<Rect>,
    },
    /// 接口可用，但没有选中内容。`try_copy`：这类应用的接口会漏报，主动触发时可以再试一次模拟复制
    Empty { try_copy: bool },
    /// 应用没有提供选区接口。`try_copy`：模拟复制在这个应用里没有副作用（终端里 Ctrl+C 会中断程序）
    Unsupported { try_copy: bool },
    /// 密码框等敏感区域
    Protected,
    /// 没有「辅助功能」权限（macOS）
    NoPermission,
}

/// 读取前台应用的选区（阻塞，应用无响应时最多约 1 秒）。`at` 是光标位置，焦点元素没有选区时在那里再找一次。
pub fn read(at: Option<(f64, f64)>) -> Reading {
    platform::read(at)
}

/// 当前前台应用。
pub fn foreground_app() -> Option<AppInfo> {
    platform::foreground_app()
}

/// 正在运行、有界面的应用（设置页「排除的应用」用），按名称排序，不含本应用。
pub fn running_apps() -> Vec<AppInfo> {
    let mut apps = platform::running_apps();
    apps.retain(|app| app.pid != std::process::id());
    apps.sort_by_key(|app| app.name.to_lowercase());
    apps.dedup_by(|a, b| a.id == b.id);
    apps
}

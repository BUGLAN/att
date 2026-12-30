//! 划词翻译的系统侧能力：读取前台应用的选区、识别鼠标选择手势、摆放窗口、临时保管剪贴板。
//!
//! 选区只走系统原生的辅助功能接口，读取过程不碰剪贴板；要不要退回「模拟复制」由调用方决定，
//! [`Probe`] 说明是否有安全的复制途径。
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
    /// 接口可用，但未读到选中文字。`try_copy`：允许调用方按 [`Probe::copy`] 指定的途径尝试复制
    Empty { try_copy: bool },
    /// 应用没有提供选区接口。`try_copy`：见 [`Reading::Empty`]
    Unsupported { try_copy: bool },
    /// 密码框等敏感区域，或系统拒绝访问该控件
    Protected,
    /// 没有「辅助功能」权限（macOS）
    NoPermission,
}

/// 探测到的目标类型。文本控件本身不能证明存在选区。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    Text,
    Unknown,
    NonText,
    Sensitive,
}

/// 经本次探测确认可用的复制途径。实际复制前仍须重新核验焦点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyRoute {
    None,
    StandardEdit,
    Shortcut,
    Menu,
}

/// 实际读到选中文字的接口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Uia,
    Legacy,
    Msaa,
    Ax,
    Marker,
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    pub reading: Reading,
    pub hint: Hint,
    pub copy: CopyRoute,
    pub method: Method,
}

/// 只读探测前台选区（阻塞）。焦点元素没有选区时，在光标位置 `at` 再查一次。
pub fn probe(at: Option<(f64, f64)>) -> Probe {
    platform::probe(at)
}

/// 仅取选区结果，保留原有接口。
pub fn read(at: Option<(f64, f64)>) -> Reading {
    probe(at).reading
}

#[cfg(windows)]
pub use self::windows::standard_edit_focus;

#[cfg(target_os = "macos")]
pub use self::macos::copy_menu;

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

/// 能证明编辑位置未变的系统标识。仅在内存中比较，不跨进程传递。
#[derive(Clone, PartialEq, Eq)]
pub struct EditTarget(platform::EditTarget);

/// 必须是焦点控件自身的单个、可编辑选区，且其文字精确相符。空串只匹配插入点。
/// 不能确认可编辑性或选区位置时返回 None，调用方仍可展示结果。
pub fn edit_target(expected: &str) -> Option<EditTarget> {
    platform::edit_target(expected).map(EditTarget)
}

/// 不能把仅有空格或不可见字符的实际选区当成插入点，改写也不能忽略换行或缩进。
#[cfg(any(test, target_os = "macos", windows))]
fn selection_matches(expected: &str, actual: &str, collapsed: bool) -> bool {
    expected == actual && collapsed == expected.is_empty()
}

#[cfg(test)]
mod tests {
    use super::selection_matches;

    #[test]
    fn 原地替换要求原文逐字相符() {
        let original = "  alpha\r\n  beta\n";
        assert!(selection_matches(original, original, false));
        assert!(!selection_matches(original, original.trim(), false));
        assert!(!selection_matches(original, "  alpha\n  beta\n", false));
        assert!(!selection_matches(original, "  alpha\r\n  beta\n ", false));
        assert!(!selection_matches(original, original, true));
    }

    #[test]
    fn 空选区要求光标确实折叠() {
        assert!(selection_matches("", "", true));
        assert!(!selection_matches("", "", false));
        assert!(!selection_matches("", " ", false));
        assert!(!selection_matches("", " ", true));
    }
}

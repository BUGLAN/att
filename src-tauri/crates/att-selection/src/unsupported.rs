//! 其他平台没有实现：只为让纯逻辑测试能在 CI 上跑。

use crate::{AppInfo, CopyRoute, Hint, Method, Probe, Reading};

pub fn probe(_: Option<(f64, f64)>) -> Probe {
    Probe {
        reading: Reading::Unsupported { try_copy: false },
        hint: Hint::Unknown,
        copy: CopyRoute::None,
        method: Method::None,
    }
}

pub fn foreground_app() -> Option<AppInfo> {
    None
}

pub fn running_apps() -> Vec<AppInfo> {
    Vec::new()
}

#[derive(Clone, PartialEq, Eq)]
pub struct EditTarget;
pub fn edit_target(_: &str) -> Option<EditTarget> {
    None
}

//! 其他平台没有实现：只为让纯逻辑测试能在 CI 上跑。

use crate::{AppInfo, Reading};

pub fn read(_: Option<(f64, f64)>) -> Reading {
    Reading::Unsupported { try_copy: false }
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

//! 取词策略只看当前控件暴露的能力。手势和成功次数均不能作为模拟按键的授权。
use crate::desktop::FocusTarget;
use att_selection::{CopyRoute, Hint, Method, Probe, Reading};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Policy {
    pub smart: bool,
    pub detect: bool,
    pub icons: bool,
    pub translate_only: bool,
}

impl Policy {
    pub fn load(app: &tauri::AppHandle) -> Self {
        use tauri::Manager;
        app.state::<crate::AppState>().core.read_settings(|s| {
            let a = &s.assistant;
            let smart = a.selection_mode == "smart";
            Self {
                smart,
                detect: smart && a.detect_auto_copy,
                icons: s.translate_icon_enabled,
                translate_only: !a.enabled || (a.icon_mode == "single" && a.icon_skill == "translate"),
            }
        })
    }

    pub fn route(self, p: &Probe) -> CopyRoute {
        if self.smart
            && p.hint == Hint::Text
            && matches!(p.reading, Reading::Empty { try_copy: true } | Reading::Unsupported { try_copy: true })
        {
            p.copy
        } else {
            CopyRoute::None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Native,
    Linked,
    Candidate,
    Skip(&'static str),
}

pub(super) fn decide(policy: Policy, p: &Probe, verified: bool, likely: bool) -> Decision {
    if let Reading::NoPermission = p.reading {
        return Decision::Skip("缺少辅助功能权限");
    }
    if p.hint == Hint::Sensitive || matches!(p.reading, Reading::Protected) {
        return Decision::Skip("敏感或受保护区域");
    }
    if p.hint == Hint::NonText {
        return Decision::Skip("非文字对象");
    }
    if let Reading::Selected { text, .. } = &p.reading {
        if text.trim().is_empty() || (policy.translate_only && !text.chars().any(char::is_alphabetic)) {
            return Decision::Skip("没有可处理的文字");
        }
        return Decision::Native;
    }
    if !policy.smart {
        return Decision::Skip("标准模式仅使用原生选区");
    }
    if policy.detect && verified {
        return Decision::Linked;
    }
    if likely {
        Decision::Candidate
    } else {
        Decision::Skip("未确认划词手势")
    }
}

/// 单窗口、短期、无文字。前台、控件能力类型或取词结果变化时重新积累。
/// 每次仍先查敏感属性和原生选区。仅调整是否值得额外等待通知，或跳过反复失败的模拟复制。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Success {
    Native,
    AutoCopy,
    Manual,
    Simulated,
}
#[derive(Clone, Copy)]
struct Sample {
    target: FocusTarget,
    hint: Hint,
    at: Instant,
    result: Success,
    count: u8,
}
const CACHE_TTL: Duration = Duration::from_secs(45);
static LAST: Mutex<Option<Sample>> = Mutex::new(None);

fn fresh(s: Sample, target: FocusTarget, hint: Hint) -> bool {
    s.target == target && s.hint == hint && s.at.elapsed() < CACHE_TTL
}
pub(super) fn learn(target: FocusTarget, hint: Hint, result: Success) {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let count = last.filter(|s| fresh(*s, target, hint) && s.result == result).map_or(1, |v| v.count.saturating_add(1));
    *last = Some(Sample { target, hint, at: Instant::now(), result, count });
}

pub(super) fn preference(target: FocusTarget, hint: Hint) -> Option<Success> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).filter(|s| fresh(*s, target, hint) && s.count >= 2).map(|s| s.result)
}

/// 按需诊断：关闭诊断页后立即停止轮询，短租约过期后不再为诊断单独探测。
static INSPECTED: Mutex<Option<Instant>> = Mutex::new(None);
static REPORT: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

pub(super) fn inspecting() -> bool {
    INSPECTED.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|v| v.elapsed() < Duration::from_secs(2))
}

pub(super) fn diagnostics() -> Value {
    *INSPECTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    REPORT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, v)| v.clone()).unwrap_or(Value::Null)
}

#[derive(Clone)]
pub(super) struct Report {
    pub trace: super::log::Trace,
    pub started: Instant,
    pub app: String,
    pub gesture: &'static str,
    pub native: &'static str,
    pub clipboard: &'static str,
    pub copy: &'static str,
    pub chars: Option<usize>,
}

impl Report {
    pub fn new(gesture: &'static str, policy: Policy, trace: super::log::Trace) -> Self {
        let report = Self {
            trace,
            started: Instant::now(),
            app: crate::desktop::foreground_app().map(|a| a.name).unwrap_or_default(),
            gesture,
            native: "未探测",
            clipboard: if policy.detect { "未确认关联" } else { "未开启" },
            copy: "未尝试",
            chars: None,
        };
        trace.event(
            "开始取词",
            format_args!(
                "应用={:?} 入口={gesture} 智能={} 识别复制={} 自动图标={} 仅翻译={}",
                report.app, policy.smart, policy.detect, policy.icons, policy.translate_only
            ),
        );
        report
    }
    pub fn probed(&mut self, p: &Probe, policy: Policy) {
        self.native = match &p.reading {
            Reading::NoPermission => "缺少权限",
            Reading::Protected => "受保护",
            Reading::Empty { .. } => "未读到文字",
            Reading::Unsupported { .. } if p.hint == Hint::NonText => "非文字对象",
            Reading::Unsupported { .. } => "未提供选区接口",
            Reading::Selected { text, .. } => {
                self.chars = Some(text.chars().count());
                match p.method {
                    Method::Uia => "UI Automation",
                    Method::Legacy => "辅助功能兼容接口",
                    Method::Msaa => "MSAA",
                    Method::Ax => "辅助功能",
                    Method::Marker => "文本标记",
                    Method::None => "已读取",
                }
            }
        };
        self.copy = match policy.route(p) {
            CopyRoute::None => "不模拟复制",
            CopyRoute::StandardEdit => "可用编辑控件复制",
            CopyRoute::Shortcut => "可用受控快捷键",
            CopyRoute::Menu => "可用系统菜单",
        };
        self.trace.event(
            "系统探测",
            format_args!(
                "结果={} 控件={:?} 字符数={:?} 复制策略={} 提供坐标={}",
                self.native,
                p.hint,
                self.chars,
                self.copy,
                matches!(p.reading, Reading::Selected { area: Some(_), .. })
            ),
        );
    }
    pub fn record(&self, strategy: &'static str, reason: &'static str) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        self.trace.event(
            "取词判定",
            format_args!(
                "诊断编号={sequence} 路径={strategy} 原因={reason:?} 关联={} 复制={} 字符数={:?} 耗时={}ms",
                self.clipboard,
                self.copy,
                self.chars,
                self.started.elapsed().as_millis()
            ),
        );
        let mut report = REPORT.lock().unwrap_or_else(|e| e.into_inner());
        if report.as_ref().is_some_and(|(time, _)| *time > self.started) {
            return;
        }
        // 不存窗口标题、坐标、按键、剪贴板内容、上游或系统错误原文。
        *report = Some((
            self.started,
            json!({
                "app":self.app,"gesture":self.gesture,"native":self.native,"clipboard":self.clipboard,
                "copy":self.copy,"strategy":strategy,"reason":reason,"elapsed_ms":self.started.elapsed().as_millis() as u64,
                "chars":self.chars,"sequence":sequence
            }),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SMART: Policy = Policy { smart: true, detect: true, icons: true, translate_only: true };
    fn unknown() -> Probe {
        Probe {
            hint: Hint::Unknown,
            copy: CopyRoute::None,
            method: Method::None,
            reading: Reading::Unsupported { try_copy: false },
        }
    }

    #[test]
    fn 自绘控件有入口但不放行模拟按键() {
        let mut p = unknown();
        assert_eq!(decide(SMART, &p, false, true), Decision::Candidate);
        assert_eq!(decide(SMART, &p, true, true), Decision::Linked);
        assert!(matches!(decide(SMART, &p, false, false), Decision::Skip(_)));
        p.copy = CopyRoute::Shortcut;
        p.reading = Reading::Empty { try_copy: true };
        assert_eq!(SMART.route(&p), CopyRoute::None);
        p.hint = Hint::Text;
        assert_eq!(SMART.route(&p), CopyRoute::Shortcut);
        let standard = Policy { smart: false, detect: false, ..SMART };
        assert_eq!(standard.route(&p), CopyRoute::None);
        assert!(matches!(decide(standard, &p, true, true), Decision::Skip(_)));
    }

    #[test]
    fn 安全拒绝优先于手势和复制证据() {
        for hint in [Hint::Sensitive, Hint::NonText] {
            let p = Probe {
                hint,
                copy: CopyRoute::Shortcut,
                reading: Reading::Unsupported { try_copy: true },
                ..unknown()
            };
            assert!(matches!(decide(SMART, &p, true, true), Decision::Skip(_)));
            assert_eq!(SMART.route(&p), CopyRoute::None);
        }
        for reading in [Reading::NoPermission, Reading::Protected] {
            let p = Probe { reading, ..unknown() };
            assert!(matches!(decide(SMART, &p, true, true), Decision::Skip(_)));
        }
    }

    #[test]
    fn 一次只能授权一个来源() {
        let p = Probe {
            hint: Hint::Text,
            reading: Reading::Selected { text: "hello".into(), area: None, block: None },
            ..unknown()
        };
        assert_eq!(decide(SMART, &p, true, true), Decision::Native);
        assert_eq!(decide(Policy { detect: false, ..SMART }, &unknown(), true, true), Decision::Candidate);
    }
}

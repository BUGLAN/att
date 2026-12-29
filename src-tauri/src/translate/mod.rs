//! 划词翻译和文字助手共用选区读取、划词图标与悬浮窗。
//!
//! 单纯选中文字只在本机读取，不发任何请求；点图标或按快捷键之后，悬浮窗页面才去请求翻译。
//! 自动检测只用系统的辅助功能接口；快捷键在接口读不到时可以模拟复制，读完把剪贴板原样放回。
//! 日志只记字数与应用标识，不记选中的内容。

pub(crate) mod assistant;
pub(crate) mod icon;
pub(crate) mod panel;
mod screen;

use att_core::state::CoreState;
use att_selection::gesture::{area_at, Gesture};
use att_selection::pointer::{self, PointerEvent};
use att_selection::{Area, Reading, Rect};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// 松开鼠标后等这么久再读选区：让应用先更新选区，也等一等可能的第三击。
const SETTLE: Duration = Duration::from_millis(150);
/// 光标离上次选择手势的终点这么近时，用那次手势估计选区位置（逻辑像素）。
const NEAR_GESTURE: f64 = 40.0;
/// 同一段文字再次出现时，手势起止点相差在这以内才算重新选了一遍（逻辑像素）。
const SAME_GESTURE: f64 = 24.0;

/// 读到的一次选区。
#[derive(Clone, PartialEq)]
pub(crate) struct Captured {
    pub(crate) text: String,
    focus: Option<crate::desktop::FocusTarget>,
    edit: Option<att_selection::EditTarget>,
    /// 选区位置：应用给的，或按鼠标手势估计的
    area: Area,
    /// 应用给的坐标（估计的不算），图标据此判断页面滚动过
    native: Option<Area>,
    pid: Option<u32>,
}

/// 读不到选区的原因。
#[derive(Debug, PartialEq)]
enum Refusal {
    NothingSelected,
    Unsupported,
    Protected,
    NoPermission,
    Failed(String),
}

/// 每次按下鼠标、开始新的检查加一：过期的检查不再显示图标。
static CHECK: AtomicU64 = AtomicU64::new(0);
static LAST_GESTURE: Mutex<Option<Gesture>> = Mutex::new(None);
/// 上次显示图标时的文字与手势：拖窗口、拖滚动条时选区还在，不能再冒一个图标出来
static LAST_SHOWN: Mutex<Option<(String, Gesture)>> = Mutex::new(None);
/// 快捷键正在读选区：连按时忽略后来的
static BUSY: AtomicBool = AtomicBool::new(false);

/// 启动时调用：登记监听，按设置预创建窗口。
pub(crate) fn start(app: &AppHandle, core: Arc<CoreState>) {
    let (hotkey, auto) = core.read_settings(|settings| {
        let binding = settings.binding_of(att_core::settings::HotkeyAction::TranslateSelection);
        (binding.is_some_and(|binding| binding.enabled), settings.translate_icon_enabled)
    });
    if hotkey || auto {
        panel::ensure(app);
    }
    if auto {
        icon::ensure(app);
    }
    let key_app = app.clone();
    // 有按键就说明用户在改动或取消选区（含 Esc）；回调在键盘钩子线程上，窗口操作放到别的线程
    att_hotkey::listener::set_key_observer(move || {
        let app = key_app.clone();
        std::thread::spawn(move || icon::hide(&app));
    });
    let auto_enabled = move || core.read_settings(|settings| settings.translate_icon_enabled);
    let watching = auto_enabled.clone();
    let pointer_app = app.clone();
    let started = pointer::watch(
        move || watching() || icon::is_visible() || panel::closes_on_outside_press(),
        move |event| on_pointer(&pointer_app, event, &auto_enabled),
    );
    if let Err(error) = started {
        tracing::error!("鼠标监听线程启动失败，划词图标不可用: {error}");
    }
}

/// 鼠标动作。在监听线程上执行：窗口操作和读选区都放到别的线程。
fn on_pointer(app: &AppHandle, event: PointerEvent, auto_enabled: &impl Fn() -> bool) {
    match event {
        PointerEvent::Down(x, y) => {
            if icon::covers((x, y)) {
                return;
            }
            CHECK.fetch_add(1, Ordering::SeqCst);
            let outside = panel::closes_on_outside_press() && !panel::covers((x, y));
            if outside || icon::is_visible() {
                let app = app.clone();
                std::thread::spawn(move || {
                    icon::hide(&app);
                    if outside {
                        panel::close(&app, false);
                    }
                });
            }
        }
        PointerEvent::Scroll(x, y) => {
            if icon::is_visible() && !panel::covers((x, y)) {
                let app = app.clone();
                std::thread::spawn(move || icon::hide(&app));
            }
        }
        PointerEvent::Up(gesture) => {
            if icon::covers(gesture.to) || panel::covers(gesture.to) || panel::covers(gesture.from) {
                return;
            }
            let app = app.clone();
            let auto = auto_enabled();
            let check = CHECK.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::spawn(move || {
                let unit = unit_at(&app, gesture.to);
                if !gesture.may_select(unit) {
                    return;
                }
                *LAST_GESTURE.lock().unwrap_or_else(|e| e.into_inner()) = Some(gesture);
                if auto {
                    offer_icon(&app, gesture, unit, check);
                }
            });
        }
    }
}

/// 选择手势结束：读一次选区，有内容就显示图标。只走系统接口，不碰剪贴板。
fn offer_icon(app: &AppHandle, gesture: Gesture, unit: f64, check: u64) {
    std::thread::sleep(SETTLE);
    let current = || CHECK.load(Ordering::SeqCst) == check;
    if !current() || is_excluded(app) {
        return;
    }
    let focus = crate::desktop::foreground_target();
    let Reading::Selected { text, area: native, block } = att_selection::read(Some(gesture.to)) else { return };
    // 单独的翻译图标过滤纯数字、符号；其他技能可能需要数字或代码片段。
    let translation_only = app.try_state::<crate::AppState>().is_none_or(|state| {
        state.core.read_settings(|s| {
            !s.assistant.enabled || (s.assistant.icon_mode == "single" && s.assistant.icon_skill == "translate")
        })
    });
    if !current()
        || (translation_only && !text.chars().any(char::is_alphabetic))
        || focus != crate::desktop::foreground_target()
    {
        return;
    }
    if !is_fresh(&text, &gesture, native.as_ref(), unit) {
        return;
    }
    let area = native.unwrap_or_else(|| cover_block(gesture.area(unit), block));
    *LAST_SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some((text.clone(), gesture));
    let pid = att_selection::foreground_app().map(|app| app.pid);
    if current() {
        icon::show(app, Captured { text, area, native, pid, focus, edit: None }, Some(gesture.to));
    }
}

/// 估计的选区位置补上「整块被选中」的元素：三击选段时光标只落在其中一行，按整段避让才不会盖住文字。
fn cover_block(area: Area, block: Option<Rect>) -> Area {
    let Some(block) = block else { return area };
    let end = area.end;
    Area {
        bounds: area.bounds.union(&block),
        end: Rect::new(end.x, block.bottom() - end.height, end.width, end.height),
    }
}

/// 这次手势是不是真的选了这段文字：拖窗口、拖滚动条、拖文件时，之前的选区还在。
fn is_fresh(text: &str, gesture: &Gesture, native: Option<&Area>, unit: f64) -> bool {
    if let Some(area) = native {
        let margin = SAME_GESTURE * unit;
        let bounds = &area.bounds;
        let near =
            Rect::new(bounds.x - margin, bounds.y - margin, bounds.width + margin * 2.0, bounds.height + margin * 2.0);
        return near.contains(gesture.to.0, gesture.to.1) || near.contains(gesture.from.0, gesture.from.1);
    }
    let last = LAST_SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    match last.as_ref() {
        Some((shown, before)) if shown == text => {
            let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1) <= SAME_GESTURE * unit;
            close(before.from, gesture.from) && close(before.to, gesture.to)
        }
        _ => true,
    }
}

fn is_excluded(app: &AppHandle) -> bool {
    let Some(front) = att_selection::foreground_app() else { return false };
    app.try_state::<crate::AppState>().is_some_and(|state| {
        state.core.read_settings(|settings| {
            settings.translate_excluded_apps.iter().any(|excluded| excluded.id.eq_ignore_ascii_case(&front.id))
        })
    })
}

/// 快捷键：没显示就翻译选区；显示着时选了别的内容就原地更新，否则收起。
pub(crate) fn on_hotkey(app: &AppHandle) {
    let Some(_guard) = acquire(app) else { return };
    handle_hotkey(app);
}

struct Release;
impl Drop for Release {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

fn acquire(app: &AppHandle) -> Option<Release> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return None;
    }
    let guard = Release;
    icon::hide(app);
    CHECK.fetch_add(1, Ordering::SeqCst);
    Some(guard)
}

fn handle_hotkey(app: &AppHandle) {
    // 焦点在悬浮窗里：这时没有别的选区可言，直接收起
    if panel::has_focus() {
        return panel::close(app, true);
    }
    let cursor = pointer::position();
    let captured = capture(app, cursor).and_then(|captured| {
        captured.text.chars().any(char::is_alphanumeric).then_some(captured).ok_or(Refusal::NothingSelected)
    });
    if let Err(refusal) = &captured {
        let front = att_selection::foreground_app().map(|app| app.id).unwrap_or_default();
        tracing::info!("翻译选中文本：没有读到选区（{refusal:?}，前台 {front}）");
    }
    if panel::is_visible() {
        return match captured {
            Ok(captured) if panel::current_text().as_deref() != Some(clean(&captured.text).as_str()) => {
                panel::open_text(app, captured)
            }
            _ => panel::close(app, true),
        };
    }
    match captured {
        Ok(captured) => {
            tracing::info!("翻译选中文本（{} 字）", captured.text.chars().count());
            panel::open_text(app, captured);
        }
        Err(Refusal::NothingSelected) => icon::notice(app, "请先选中文字"),
        Err(Refusal::Unsupported) => icon::notice(app, "无法获取当前应用的选中文字"),
        Err(Refusal::Protected) => icon::notice(app, "不读取密码框等敏感区域"),
        Err(Refusal::NoPermission) => {
            let area = area_at(cursor.unwrap_or_default(), 1.0);
            panel::open_permission(app, area, att_selection::foreground_app().map(|app| app.pid));
        }
        Err(Refusal::Failed(message)) => icon::notice(app, &message),
    }
}

/// 主动触发时读选区：先用系统接口，读不到且应用允许时才模拟复制。
fn capture(app: &AppHandle, cursor: Option<(f64, f64)>) -> Result<Captured, Refusal> {
    // 只读的键盘监听吞不掉快捷键的主键，它已经打进前台应用、替换掉了选区
    if !att_hotkey::listener::suppresses_keys() {
        return Err(Refusal::NoPermission);
    }
    let pid = att_selection::foreground_app().map(|app| app.pid);
    let focus = crate::desktop::foreground_target();
    let (text, native, block) = match att_selection::read(cursor) {
        Reading::Selected { text, area, block } => (text, area, block),
        Reading::Protected => return Err(Refusal::Protected),
        Reading::NoPermission => return Err(Refusal::NoPermission),
        Reading::Empty { try_copy: false } => return Err(Refusal::NothingSelected),
        Reading::Unsupported { try_copy: false } => return Err(Refusal::Unsupported),
        Reading::Empty { try_copy: true } => (copy(app, focus)?.ok_or(Refusal::NothingSelected)?, None, None),
        // 接口都没有的应用：复制也拿不到时，说不清是没选中还是不支持
        Reading::Unsupported { try_copy: true } => (copy(app, focus)?.ok_or(Refusal::Unsupported)?, None, None),
    };
    if text.trim().is_empty() {
        return Err(Refusal::NothingSelected);
    }
    let area = native.unwrap_or_else(|| cover_block(estimate(app, cursor.unwrap_or_default()), block));
    let edit = att_selection::edit_target(&text);
    if focus != crate::desktop::foreground_target() {
        return Err(Refusal::Failed("读取时目标窗口已切换".into()));
    }
    Ok(Captured { text, area, native, pid, focus, edit })
}

fn copy(app: &AppHandle, focus: Option<crate::desktop::FocusTarget>) -> Result<Option<String>, Refusal> {
    let focus = focus.ok_or_else(|| Refusal::Failed("无法确认目标窗口，未复制".into()))?;
    crate::desktop::copy_selection_preserving(clipboard_owner(app), focus).map_err(Refusal::Failed)
}

/// Windows 上放回剪贴板要用一个长期存在的窗口做所有者。
fn clipboard_owner(app: &AppHandle) -> isize {
    #[cfg(windows)]
    return app.get_webview_window("main").and_then(|window| window.hwnd().ok()).map_or(0, |hwnd| hwnd.0 as isize);
    #[cfg(not(windows))]
    {
        let _ = app;
        0
    }
}

/// 应用不给坐标时的选区位置：光标还在刚才选字的地方就按那次手势算，否则只看光标。
fn estimate(app: &AppHandle, cursor: (f64, f64)) -> Area {
    let unit = unit_at(app, cursor);
    let last = *LAST_GESTURE.lock().unwrap_or_else(|e| e.into_inner());
    match last {
        Some(gesture) if (gesture.to.0 - cursor.0).hypot(gesture.to.1 - cursor.1) <= NEAR_GESTURE * unit => {
            gesture.area(unit)
        }
        _ => area_at(cursor, unit),
    }
}

/// 复查用：系统接口此刻读到的文字与坐标。
fn read_captured(probe: Option<(f64, f64)>) -> Option<(String, Option<Area>)> {
    match att_selection::read(probe) {
        Reading::Selected { text, area, .. } => Some((text, area)),
        _ => None,
    }
}

fn unit_at(app: &AppHandle, point: (f64, f64)) -> f64 {
    screen::screen_at(app, point).map_or(1.0, |screen| screen.unit)
}

/// 去掉首尾空白与图片占位符；正文里的换行和缩进保留。
fn clean(text: &str) -> String {
    text.replace('\u{FFFC}', "").replace("\r\n", "\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gesture(from: (f64, f64), to: (f64, f64)) -> Gesture {
        Gesture { from, to, clicks: 1, shift: false }
    }

    #[test]
    fn 选区文字清理_只动首尾与占位符() {
        assert_eq!(clean("\n  let a = 1;\r\n  b\u{FFFC}\n"), "let a = 1;\n  b");
    }

    #[test]
    fn 三击选段_按整段避让() {
        let area = area_at((300.0, 210.0), 1.0);
        let covered = cover_block(area, Some(Rect::new(100.0, 200.0, 600.0, 90.0)));
        assert_eq!((covered.bounds.y, covered.bounds.bottom()), (196.0, 290.0));
        assert_eq!((covered.end.x, covered.end.bottom()), (300.0, 290.0), "图标放到整段下面");
        assert_eq!(cover_block(area, None), area);
    }

    #[test]
    fn 拖动别处时旧选区不算新选中() {
        let area = Area { bounds: Rect::new(100.0, 100.0, 200.0, 40.0), end: Rect::new(100.0, 120.0, 80.0, 20.0) };
        assert!(is_fresh("text", &gesture((100.0, 110.0), (180.0, 130.0)), Some(&area), 1.0));
        assert!(!is_fresh("text", &gesture((600.0, 20.0), (700.0, 60.0)), Some(&area), 1.0), "拖窗口标题栏");

        // 应用不给坐标：同一段文字、手势却在别处，是拖滚动条之类
        let first = gesture((100.0, 110.0), (180.0, 130.0));
        *LAST_SHOWN.lock().unwrap() = Some(("same".into(), first));
        assert!(is_fresh("same", &gesture((102.0, 112.0), (178.0, 129.0)), None, 1.0), "又选了一遍");
        assert!(!is_fresh("same", &gesture((900.0, 100.0), (900.0, 400.0)), None, 1.0));
        assert!(is_fresh("other", &gesture((900.0, 100.0), (900.0, 400.0)), None, 1.0));
    }
}

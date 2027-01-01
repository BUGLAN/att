//! 划词翻译和文字助手共用选区读取、划词图标与悬浮窗。
//!
//! 单纯选中文字只在本机读取，不发任何请求；点图标或按快捷键之后，悬浮窗页面才去请求翻译。
//! 自动检测不模拟按键、不读取剪贴板正文。兼容取词只在用户明确点击或按快捷键时执行。
//! 日志记录应用短名、相对手势、取词与图标状态，不记录选中文字或屏幕坐标。

pub(crate) mod assistant;
pub(crate) mod icon;
mod intake;
pub(crate) mod log;
mod observed;
pub(crate) mod panel;
mod policy;
mod screen;
pub(crate) fn waiting_for_copy() -> bool {
    intake::waiting()
}

pub(crate) fn diagnostics() -> serde_json::Value {
    policy::diagnostics()
}

use att_core::state::CoreState;
use att_hotkey::listener::key_generation;
use att_selection::gesture::{area_at, Gesture};
use att_selection::pointer::{self, PointerEvent};
use att_selection::{Area, Reading, Rect};
use policy::{Decision, Policy, Report, Success};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::Instant;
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
    Cancelled,
    Protected,
    NoPermission,
    Failed(String),
}

/// 每次按下鼠标、开始新的检查加一：过期的检查不再显示图标。
static CHECK: AtomicU64 = AtomicU64::new(0);
static LAST_GESTURE: Mutex<Option<Gesture>> = Mutex::new(None);
/// 上次显示图标时的文字与手势：拖窗口、拖滚动条时选区还在，不能再冒一个图标出来
static LAST_SHOWN: Mutex<Option<(u64, Gesture, Instant)>> = Mutex::new(None);
/// 按下时只收集手势信号和剪贴板代次，不读正文。选区读取始终在工作线程执行。
struct Press {
    at: Instant,
    start: att_selection::gesture::Start,
    mark: Option<observed::Mark>,
    focus: Option<crate::desktop::FocusTarget>,
    keys: u64,
}
static PRESS: Mutex<Option<Press>> = Mutex::new(None);

fn fingerprint(text: &str) -> u64 {
    use std::hash::BuildHasher;
    static HASH: std::sync::LazyLock<std::collections::hash_map::RandomState> =
        std::sync::LazyLock::new(Default::default);
    HASH.hash_one(text)
}
/// 快捷键正在读选区：连按时忽略后来的
static BUSY: AtomicBool = AtomicBool::new(false);

/// 启动时调用：登记监听，按设置预创建窗口。
pub(crate) fn start(app: &AppHandle, core: Arc<CoreState>) {
    log::start(&core.data_dir.join("logs"));
    let (hotkey, auto) = core.read_settings(|settings| {
        let binding = settings.binding_of(att_core::settings::HotkeyAction::TranslateSelection);
        (binding.is_some_and(|binding| binding.enabled), settings.translate_icon_enabled)
    });
    log::Trace::begin().event("监听设置", format_args!("翻译快捷键={hotkey} 自动图标={auto} {:?}", Policy::load(app)));
    if hotkey || auto {
        panel::ensure(app);
    }
    if auto {
        icon::ensure(app);
    }
    intake::start();
    let key_app = app.clone();
    // 有按键就说明用户在改动或取消选区（含 Esc）；回调在键盘钩子线程上，窗口操作放到别的线程
    att_hotkey::listener::set_key_observer(move || {
        let app = key_app.clone();
        std::thread::spawn(move || icon::hide(&app, "键盘活动"));
    });
    let auto_enabled = move || core.read_settings(|settings| settings.translate_icon_enabled);
    let watching = auto_enabled.clone();
    let pointer_app = app.clone();
    let started = pointer::watch(
        move || {
            watching()
                || policy::inspecting()
                || intake::waiting()
                || icon::is_visible()
                || panel::closes_on_outside_press()
        },
        move |event| on_pointer(&pointer_app, event, &auto_enabled),
    );
    if let Err(error) = started {
        log::Trace::begin().note("鼠标监听线程启动失败");
        tracing::error!("鼠标监听线程启动失败，划词图标不可用: {error}");
    }
}

/// 鼠标动作。在监听线程上执行：窗口操作和读选区都放到别的线程。
fn on_pointer(app: &AppHandle, event: PointerEvent, auto_enabled: &impl Fn() -> bool) {
    match event {
        PointerEvent::Down(x, y) => {
            crate::desktop::notify_pointer_down();
            if icon::covers((x, y)) {
                return;
            }
            CHECK.fetch_add(1, Ordering::SeqCst);
            intake::forget();
            let track = auto_enabled() || policy::inspecting();
            let press = track.then(|| Press {
                at: Instant::now(),
                start: att_selection::gesture::Start::capture((x, y)),
                mark: Policy::load(app).detect.then(observed::mark),
                focus: crate::desktop::foreground_target(),
                keys: key_generation(),
            });
            *PRESS.lock().unwrap_or_else(|e| e.into_inner()) = press;
            let outside = panel::closes_on_outside_press() && !panel::covers((x, y));
            if outside || icon::is_visible() {
                let app = app.clone();
                std::thread::spawn(move || {
                    icon::hide(&app, "再次按下鼠标");
                    if outside {
                        panel::close(&app, false);
                    }
                });
            }
        }
        PointerEvent::Scroll(x, y) => {
            CHECK.fetch_add(1, Ordering::SeqCst);
            intake::forget();
            PRESS.lock().unwrap_or_else(|e| e.into_inner()).take();
            if icon::is_visible() && !panel::covers((x, y)) {
                let app = app.clone();
                std::thread::spawn(move || icon::hide(&app, "滚动"));
            }
        }
        PointerEvent::Up(gesture) => {
            let press = PRESS.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some(press) = press else {
                return;
            };
            let held = press.at.elapsed();
            let trace = log::Trace::begin();
            if icon::covers(gesture.to) || panel::covers(gesture.to) || panel::covers(gesture.from) {
                if gesture.may_select(1.0) {
                    trace.note("跳过 起止点命中落墨浮窗");
                }
                return;
            }
            let app = app.clone();
            let auto = auto_enabled();
            let check = CHECK.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::spawn(move || {
                let unit = unit_at(&app, gesture.to);
                // 普通点击不逐条留痕。短拖动也记录，便于判断是否没达到初筛阈值。
                let possible = gesture.may_select(unit);
                if possible || (gesture.to.0 - gesture.from.0).hypot(gesture.to.1 - gesture.from.1) >= unit {
                    let dx = (gesture.to.0 - gesture.from.0).abs() / unit;
                    let dy = (gesture.to.1 - gesture.from.1).abs() / unit;
                    trace.event(
                        "手势",
                        format_args!(
                            "按住={}ms 连击={} 横向={dx:.1}px 纵向={dy:.1}px 缩放={unit:.2} 初筛={possible}",
                            held.as_millis(),
                            gesture.clicks
                        ),
                    );
                }
                if !possible {
                    return;
                }
                *LAST_GESTURE.lock().unwrap_or_else(|e| e.into_inner()) = Some(gesture);
                if auto || policy::inspecting() {
                    offer_icon(&app, gesture, unit, check, press, trace);
                } else {
                    trace.note("跳过 自动图标已关闭");
                }
            });
        }
    }
}

/// 一次手势只有一个有效候选。异步读到结果时还要核对代次和前台。
fn offer_icon(app: &AppHandle, gesture: Gesture, unit: f64, check: u64, press: Press, trace: log::Trace) {
    let current = || {
        if CHECK.load(Ordering::SeqCst) != check {
            trace.note("取消 被新手势或快捷键取代");
            false
        } else if key_generation() != press.keys {
            trace.note("取消 键盘活动");
            false
        } else {
            true
        }
    };
    std::thread::sleep(SETTLE);
    if !current() {
        return;
    }
    let Some(front) = crate::desktop::foreground_app() else {
        return trace.note("跳过 无法确认前台应用");
    };
    if front.pid == std::process::id() {
        return trace.note("跳过 落墨自身窗口");
    }
    let policy = Policy::load(app);
    let label = match gesture.clicks {
        2 => "双击",
        3.. => "多击",
        _ if gesture.shift => "扩选",
        _ => "拖选",
    };
    let mut report = Report::new(label, policy, trace);
    if is_excluded(app) {
        return report.record("跳过", "此应用已排除");
    }
    if !policy.icons && !policy::inspecting() {
        return trace.note("跳过 自动图标和诊断均已关闭");
    }
    let Some(focus) = crate::desktop::foreground_target() else { return trace.note("跳过 无法确定焦点窗口") };
    let same = || {
        if !current() {
            return false;
        }
        if crate::desktop::foreground_target() != Some(focus) {
            trace.note("取消 前台或焦点控件变化");
            return false;
        }
        true
    };
    trace.note("原生探测开始");
    let probe = att_selection::probe(Some(gesture.to));
    report.probed(&probe, policy);
    if !same() {
        return;
    }
    let consistent = press.focus == Some(focus);
    let assessment = if !consistent {
        Err("按下与松开时焦点不同")
    } else if !policy.smart {
        Err("标准模式")
    } else {
        press.start.assessment(&gesture, unit, probe.hint == att_selection::Hint::Text)
    };
    let likely = assessment.is_ok();
    trace.event("候选判断", format_args!("{} 原窗口一致={consistent}", assessment.err().unwrap_or("手势通过")));
    let mark = press.mark.filter(|_| consistent && policy.detect && press.at.elapsed() < Duration::from_secs(7));
    let mut ticket = None;
    if let Some(mark) = mark.filter(|_| intake::can_retry(&probe)) {
        ticket = observed::changed(mark, front.pid);
        if ticket.is_none() && policy::preference(focus, probe.hint) == Some(Success::AutoCopy) {
            // 只为有过延迟复制的目标延长等待，绝不因过去命中过而省略本次权限检查。
            for _ in 0..4 {
                if !same() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
                ticket = observed::changed(mark, front.pid);
                if ticket.is_some() {
                    break;
                }
            }
        }
    }
    if !same() {
        return;
    }
    if Policy::load(app) != policy {
        return trace.note("取消 取词设置变化");
    }
    trace.event("关联检查", format_args!("基线={} 新复制匹配={}", mark.is_some(), ticket.is_some()));
    let hint = probe.hint;
    let mut target = Captured {
        text: String::new(),
        native: None,
        area: gesture.area(unit),
        pid: Some(front.pid),
        focus: Some(focus),
        edit: None,
    };
    let source = match policy::decide(policy, &probe, ticket.is_some(), likely) {
        Decision::Skip(reason) => return report.record("跳过", reason),
        Decision::Native => {
            let Reading::Selected { text, area, block } = probe.reading else { return };
            if !is_fresh(&text, &gesture, area.as_ref(), unit) {
                trace.note(if area.is_some() {
                    "选区位置与手势不符"
                } else {
                    "无坐标且与上次文字相同但手势位置不同"
                });
                return report.record("跳过", "坐标与本次手势不符");
            }
            *LAST_SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some((fingerprint(&text), gesture, Instant::now()));
            target.text = text;
            target.native = area;
            target.area = area.unwrap_or_else(|| cover_block(gesture.area(unit), block));
            policy::learn(focus, hint, Success::Native);
            report.record("原生选区", "");
            intake::Source::Native
        }
        Decision::Linked => {
            let Some(ticket) = ticket else { return };
            report.clipboard = "本次划词触发了复制";
            report.record("关联复制", "点击后读取");
            if policy.icons {
                intake::remember(ticket, press.keys);
            }
            intake::Source::Linked(ticket)
        }
        Decision::Candidate => {
            report.record("候选图标", "点击后复查，无法安全取词时等待手动复制");
            intake::Source::Candidate(mark)
        }
    };
    if !policy.icons {
        return trace.note("不展示 仅诊断");
    }
    if same() {
        let offer = intake::Offer { target, point: gesture.to, source, check, keys: press.keys, policy, report };
        icon::show(app, offer, gesture.dragged_up(unit));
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

fn near_selection(area: Area, point: (f64, f64), unit: f64) -> bool {
    let margin = SAME_GESTURE * unit;
    let bounds = area.bounds;
    Rect::new(bounds.x - margin, bounds.y - margin, bounds.width + margin * 2.0, bounds.height + margin * 2.0)
        .contains(point.0, point.1)
}

/// 这次手势是不是真的选了这段文字：拖窗口、拖滚动条、拖文件时，之前的选区还在。
fn is_fresh(text: &str, gesture: &Gesture, native: Option<&Area>, unit: f64) -> bool {
    if let Some(area) = native {
        return near_selection(*area, gesture.from, unit) || near_selection(*area, gesture.to, unit);
    }
    let last = LAST_SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    match last.as_ref() {
        Some((shown, before, at)) if *shown == fingerprint(text) && at.elapsed() < Duration::from_secs(8) => {
            let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1) <= SAME_GESTURE * unit;
            close(before.from, gesture.from) && close(before.to, gesture.to)
        }
        _ => true,
    }
}

fn is_excluded(app: &AppHandle) -> bool {
    let Some(front) = crate::desktop::foreground_app() else { return false };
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
        log::Trace::begin().note("取词忙 忽略重复快捷键");
        return None;
    }
    let guard = Release;
    icon::hide(app, "快捷键接管");
    CHECK.fetch_add(1, Ordering::SeqCst);
    Some(guard)
}

fn handle_hotkey(app: &AppHandle) {
    // 焦点在悬浮窗里：这时没有别的选区可言，直接收起
    if panel::has_focus() {
        return panel::close(app, true);
    }
    let cursor = pointer::position();
    let captured = intake::capture(app, cursor, Some("翻译快捷键")).and_then(|captured| {
        captured.text.chars().any(char::is_alphanumeric).then_some(captured).ok_or(Refusal::NothingSelected)
    });
    if let Err(refusal) = &captured {
        let front = crate::desktop::foreground_app().map(|app| app.id).unwrap_or_default();
        let reason = match refusal {
            Refusal::Protected => "受保护",
            Refusal::NoPermission => "权限",
            Refusal::Unsupported => "不支持",
            Refusal::NothingSelected => "空选区",
            Refusal::Cancelled => "已取消",
            Refusal::Failed(_) => "取词失败",
        };
        tracing::info!(?front, reason, "翻译选中文本：没有读到选区");
    }
    if panel::is_visible() {
        return match captured {
            Ok(captured) if panel::current_text().as_deref() != Some(clean(&captured.text).as_str()) => {
                panel::open_text(app, captured)
            }
            Err(Refusal::Cancelled) => (),
            _ => panel::close(app, true),
        };
    }
    match captured {
        Ok(captured) => {
            tracing::info!("翻译选中文本（{} 字）", captured.text.chars().count());
            panel::open_text(app, captured);
        }
        Err(Refusal::Cancelled) => (),
        Err(Refusal::NothingSelected) => icon::notice(app, "请先选中文字"),
        Err(Refusal::Unsupported) => icon::notice(app, "无法获取当前应用的选中文字"),
        Err(Refusal::Protected) => icon::notice(app, "不读取密码框等敏感区域"),
        Err(Refusal::NoPermission) => {
            let area = area_at(cursor.unwrap_or_default(), 1.0);
            panel::open_permission(app, area, crate::desktop::foreground_app().map(|app| app.pid));
        }
        Err(Refusal::Failed(message)) => icon::notice(app, &message),
    }
}

/// 已有的改写、语音和快捷键入口共用相同的安全策略。
fn capture(app: &AppHandle, cursor: Option<(f64, f64)>) -> Result<Captured, Refusal> {
    intake::capture(app, cursor, None)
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
fn read_captured(probe: Option<(f64, f64)>) -> Result<(String, Option<Area>), &'static str> {
    match att_selection::read(probe) {
        Reading::Selected { text, area, .. } => Ok((text, area)),
        Reading::Empty { .. } => Err("复查选区为空"),
        Reading::Unsupported { .. } => Err("复查无法读取选区"),
        Reading::Protected => Err("复查遇到受保护区域"),
        Reading::NoPermission => Err("复查权限不足"),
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
        *LAST_SHOWN.lock().unwrap() = Some((fingerprint("same"), first, Instant::now()));
        assert!(is_fresh("same", &gesture((102.0, 112.0), (178.0, 129.0)), None, 1.0), "又选了一遍");
        assert!(!is_fresh("same", &gesture((900.0, 100.0), (900.0, 400.0)), None, 1.0));
        assert!(is_fresh("other", &gesture((900.0, 100.0), (900.0, 400.0)), None, 1.0));
    }
}

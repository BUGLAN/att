//! 划词图标（页面 translate-icon.html）：在选区末尾显示单个技能或工具栏。
//! 同一个窗口也用来显示一闪而过的短提示（「请先选中文字」）。
//!
//! 窗口不接收焦点，图标以外的透明部分让点击穿透到下面的应用；悬停状态由这里按系统光标判断后告诉页面——
//! 窗口不在前台时，页面不一定收得到鼠标移动。

use super::screen::{screen_at, set_frame};
use super::{
    intake::{self, Offer, Source},
    read_captured,
};
use att_selection::geometry::place_icon;
use att_selection::Rect;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

pub(crate) const LABEL: &str = "translate-icon";
/// 窗口尺寸与图标在其中的位置（逻辑像素，与 translate-icon.css 一致）
const WIDTH: f64 = 320.0;
const HEIGHT: f64 = 64.0;
const ICON_SIZE: f64 = 28.0;
const ITEM_WIDTH: f64 = 58.0;
const MAX_ITEMS: usize = 4;
const ICON_MARGIN: f64 = 12.0;
/// 图标右侧留给提示文字的宽度，放不下时提示改到左侧
const TOOLTIP_WIDTH: f64 = 120.0;
const GAP: f64 = 8.0;
/// 提示停留时长与离光标的距离
const NOTICE_HOLD: Duration = Duration::from_millis(1800);
const NOTICE_OFFSET: f64 = 14.0;

const HOVER_INTERVAL: Duration = Duration::from_millis(20);
/// 复查前台应用与开关 / 复查选区的间隔
const CONTEXT_INTERVAL: Duration = Duration::from_millis(200);
const SELECTION_INTERVAL: Duration = Duration::from_millis(400);
/// 选区坐标变化超过这么多算滚动过（坐标单位）
const SCROLLED: f64 = 2.0;

/// Native 窗口调用和页面渲染是两个独立阶段。回执只能归到当前的图标代次。
struct Display {
    trace: super::log::Trace,
    since: Instant,
    rendered: Option<bool>,
}

impl Display {
    fn end(&self, sequence: u64, reason: &'static str) {
        self.trace.event(
            "收起图标",
            format_args!(
                "序号={sequence} 原因={reason} 距请求显示={}ms 页面回执={:?}",
                self.since.elapsed().as_millis(),
                self.rendered
            ),
        );
    }
}

struct State {
    display: Option<Display>,
    view: Option<Value>,
    selection: Option<Offer>,
    /// 图标本体的位置（全局坐标）
    rect: Rect,
}

static STATE: Mutex<State> = Mutex::new(State {
    view: None,
    display: None,
    selection: None,
    rect: Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 },
});
/// 每次显示 / 收起加一：旧的监视线程、提示计时据此退出
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn ensure(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(window) = app.get_webview_window(LABEL) {
        return Some(window);
    }
    let built = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("translate-icon.html".into()))
        .title("落墨")
        .inner_size(WIDTH, HEIGHT)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .focusable(false)
        .accept_first_mouse(true)
        .shadow(false)
        .visible(false)
        .build();
    match built {
        Ok(window) => {
            crate::floating::prevent_activation(&window);
            let _ = window.set_ignore_cursor_events(true);
            Some(window)
        }
        Err(error) => {
            tracing::error!("创建划词图标窗口失败: {error}");
            app.get_webview_window(LABEL)
        }
    }
}

/// 图标正显示着（不含短提示）。
pub(super) fn is_visible() -> bool {
    state().selection.is_some()
}

pub(super) fn covers(point: (f64, f64)) -> bool {
    let state = state();
    state.selection.is_some() && state.rect.contains(point.0, point.1)
}

pub(crate) fn view() -> Value {
    state().view.clone().unwrap_or(Value::Null)
}

/// 设置只存技能 ID。禁用或删除的技能不再显示；关掉助手后保留原翻译图标。
fn entries(app: &AppHandle) -> (bool, Vec<Value>) {
    let fallback = || (false, vec![json!({"id":"translate","name":"翻译"})]);
    let Some(state) = app.try_state::<crate::AppState>() else { return fallback() };
    let settings = state.core.read_settings(|s| s.assistant.clone());
    let toolbar = settings.icon_mode == "toolbar";
    if !settings.enabled || (!toolbar && settings.icon_skill == "translate") {
        return fallback();
    }
    let catalog = att_core::skills::catalog(&state.core);
    let chosen = if toolbar { settings.toolbar } else { vec![settings.icon_skill] };
    let mut skills = Vec::new();
    for id in chosen {
        if skills.iter().any(|s: &Value| s["id"] == id) {
            continue;
        }
        if let Some(skill) =
            catalog.iter().find(|s| s.enabled && s.id == id && s.inputs.iter().any(|source| source == "selection"))
        {
            skills.push(json!({"id":skill.id,"name":skill.name,"icon":skill.icon}));
        } else if id == "translate" {
            skills.push(json!({"id":"translate","name":"翻译"}));
        }
        if skills.len() == MAX_ITEMS {
            break;
        }
    }
    if !toolbar && skills.is_empty() {
        skills.push(json!({"id":"","name":"文字助手"}));
    }
    (toolbar, skills)
}

/// 在选区末尾显示图标。`probe` 是读选区时的光标位置，复查时用同一个。
pub(super) fn show(app: &AppHandle, offer: Offer) {
    let trace = offer.report.trace;
    let selection = &offer.target;
    let Some(window) = ensure(app) else { return trace.note("不展示 图标窗口创建失败") };
    let anchor = (selection.area.end.right(), selection.area.end.bottom());
    let Some(screen) = screen_at(app, anchor) else { return trace.note("不展示 无可用显示器") };
    let unit = screen.unit;
    let size = ICON_SIZE * unit;
    let (x, y) = place_icon(&selection.area, size, GAP * unit, &screen.work);
    let (toolbar, skills) = entries(app);
    let width = if toolbar { (skills.len() + 1) as f64 * ITEM_WIDTH * unit } else { size };
    let x = x.min(screen.work.right() - width).max(screen.work.x);
    let flipped = !toolbar && x + size + TOOLTIP_WIDTH * unit > screen.work.right();
    let inset = if flipped { WIDTH - ICON_MARGIN - ICON_SIZE } else { ICON_MARGIN };
    let frame = Rect::new(x - inset * unit, y - (HEIGHT - ICON_SIZE) / 2.0 * unit, WIDTH * unit, HEIGHT * unit);
    if let Some(reason) = offer.invalid_reason(app) {
        return trace.event("不展示", format_args!("展示前复核失败 原因={reason}"));
    }
    let watched = offer.clone();
    let candidate = matches!(offer.source, Source::Candidate(_));
    let sequence = {
        let mut state = state();
        state.rect = Rect::new(x, y, width, size);
        if let Some(old) = state.display.replace(Display { trace, since: Instant::now(), rendered: None }) {
            old.end(SEQUENCE.load(Ordering::SeqCst), "新图标覆盖");
        }
        state.selection = Some(offer);
        publish(
            app,
            &mut state,
            json!({ "kind": "icon", "candidate":candidate, "toolbar":toolbar, "skills":skills, "side": if flipped { "left" } else { "right" } }),
        )
    };
    let positioned = set_frame(&window, &frame);
    let shown = window.show();
    trace.event("窗口显示", format_args!("序号={sequence} 工具栏={toolbar} 候选={candidate} 左翻={flipped} 缩放={unit:.2} 定位成功={positioned} 调用成功={}",shown.is_ok()));
    att_hotkey::listener::observe_keys(true);
    spawn("att-translate-icon", {
        let app = app.clone();
        move || track_hover(&app, sequence)
    });
    spawn("att-translate-check", {
        let app = app.clone();
        move || recheck(&app, sequence, &watched)
    });
}

/// 光标附近的短提示，停留片刻自动消失，不接收点击。
pub(crate) fn notice(app: &AppHandle, text: &str) {
    if let Some(sequence) = show_notice(app, text) {
        let app = app.clone();
        spawn("att-translate-notice", move || {
            std::thread::sleep(NOTICE_HOLD);
            end_notice(&app, Some(sequence));
        });
    }
}

pub(super) fn waiting_notice(app: &AppHandle) -> Option<u64> {
    show_notice(app, "请在原窗口复制选中文字 · Esc 取消")
}

pub(super) fn end_notice(app: &AppHandle, sequence: Option<u64>) {
    if let Some(expected) = sequence {
        clear_if(app, Some(expected), "提示结束");
    }
}

fn show_notice(app: &AppHandle, text: &str) -> Option<u64> {
    let window = ensure(app)?;
    let cursor = att_selection::pointer::position()?;
    let screen = screen_at(app, cursor)?;
    let (width, height) = (WIDTH * screen.unit, HEIGHT * screen.unit);
    let work = &screen.work;
    let x = (cursor.0 - width / 2.0).min(work.right() - width).max(work.x);
    let y = (cursor.1 + NOTICE_OFFSET * screen.unit).min(work.bottom() - height).max(work.y);
    let sequence = {
        let mut state = state();
        if let Some(display) = state.display.take() {
            display.end(SEQUENCE.load(Ordering::SeqCst), "提示消息覆盖");
        }
        state.selection = None;
        publish(app, &mut state, json!({ "kind": "notice", "text": text }))
    };
    att_hotkey::listener::observe_keys(false);
    let _ = window.set_ignore_cursor_events(true);
    set_frame(&window, &Rect::new(x, y, width, height));
    let _ = window.show();
    Some(sequence)
}

/// 收起图标（提示不受影响，由自己的计时收）。
pub(super) fn hide(app: &AppHandle, reason: &'static str) {
    if is_visible() {
        clear_if(app, None, reason);
    }
}

fn clear_if(app: &AppHandle, expected: Option<u64>, reason: &'static str) {
    let (old, sequence) = {
        let mut state = state();
        let sequence = SEQUENCE.load(Ordering::SeqCst);
        if expected.is_some_and(|id| id != sequence) {
            return;
        }
        let old = state.display.take();
        if let Some(display) = &old {
            display.end(sequence, reason);
        }
        state.selection = None;
        state.view = None;
        SEQUENCE.fetch_add(1, Ordering::SeqCst);
        let sent = app.emit_to(LABEL, "translate-icon:view", Value::Null);
        if sent.is_err() {
            if let Some(display) = &old {
                display.trace.note("通知页面收起失败");
            }
        }
        (old, sequence)
    };
    att_hotkey::listener::observe_keys(false);
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.set_ignore_cursor_events(true);
        let hidden = window.hide();
        if let Some(display) = old {
            let newer = sequence.wrapping_add(1) != SEQUENCE.load(Ordering::SeqCst);
            if hidden.is_err() || newer {
                display.trace.event(
                    "窗口收起异常",
                    format_args!("序号={sequence} 调用失败={} 已有新窗口={newer}", hidden.is_err()),
                );
            }
        }
    }
}

pub(crate) fn rendered(sequence: u64, visible: bool, has_box: bool) {
    let mut state = state();
    if SEQUENCE.load(Ordering::SeqCst) != sequence {
        return super::log::Trace::begin().event("页面回执迟到", format_args!("序号={sequence}"));
    }
    if let Some(display) = state.display.as_mut() {
        display.rendered = Some(visible && has_box);
        display.trace.event("页面渲染回执", format_args!("序号={sequence} 页面可见={visible} 图标有尺寸={has_box}"));
    }
}

fn publish(app: &AppHandle, state: &mut State, mut view: Value) -> u64 {
    let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
    view["sequence"] = json!(sequence);
    let result = app.emit_to(LABEL, "translate-icon:view", &view);
    if let Some(display) = &state.display {
        display.trace.event("通知页面", format_args!("序号={sequence} 成功={}", result.is_ok()));
    }
    state.view = Some(view);
    sequence
}

/// 延迟到达的旧图标点击不能取走新手势，也不能执行该图标未提供的技能。
pub(crate) fn click(app: &AppHandle, skill: &str, sequence: u64) {
    let offer = {
        let mut state = state();
        if SEQUENCE.load(Ordering::SeqCst) != sequence {
            return super::log::Trace::begin().event("忽略过期点击", format_args!("序号={sequence}"));
        }
        let Some(view) = &state.view else { return };
        let listed = view["skills"].as_array().is_some_and(|v| v.iter().any(|s| s["id"] == skill));
        if !(listed || (skill.is_empty() && view["toolbar"] == true)) {
            return;
        }
        state.selection.take()
    };
    clear_if(app, Some(sequence), "点击图标");
    if let Some(offer) = offer {
        intake::click(app, offer, skill);
    }
}

/// 光标在图标上才接收点击，其余部分穿透；悬停变化告诉页面。
fn track_hover(app: &AppHandle, sequence: u64) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let mut hovered = None;
    let mut index = None;
    while SEQUENCE.load(Ordering::SeqCst) == sequence {
        let position = att_selection::pointer::position();
        let item = position.and_then(|(x, y)| {
            let state = state();
            if !state.rect.contains(x, y) {
                return None;
            }
            let view = state.view.as_ref()?;
            if !view["toolbar"].as_bool().unwrap_or(false) {
                return Some(0);
            }
            let count = view.get("skills")?.as_array()?.len() + 1;
            Some((((x - state.rect.x) / state.rect.width * count as f64) as i32).min(count as i32 - 1))
        });
        let inside = item.is_some();
        if index != item {
            let _ = app.emit_to(LABEL, "translate-icon:index", item.unwrap_or(-1));
            index = item;
        }
        if hovered != Some(inside) {
            let _ = window.set_ignore_cursor_events(!inside);
            let _ = app.emit_to(LABEL, "translate-icon:hover", inside);
            hovered = Some(inside);
        }
        std::thread::sleep(HOVER_INTERVAL);
    }
}

/// 显示期间复查：切了应用、关了开关、选区没了或变了、页面滚动过，图标就过期了。
fn recheck(app: &AppHandle, sequence: u64, offer: &Offer) {
    let selection = &offer.target;
    let mut selection_checked = Instant::now();
    // 有的应用读选区要先建无障碍树，坐标会晚一点才准：以第一次复查的坐标为基准
    let mut native = selection.native;
    let mut checks = 0u32;
    let trace = offer.report.trace;
    loop {
        std::thread::sleep(CONTEXT_INTERVAL);
        if SEQUENCE.load(Ordering::SeqCst) != sequence {
            return;
        }
        if let Some(reason) = offer.invalid_reason(app) {
            clear_if(app, Some(sequence), reason);
            return;
        }
        if matches!(offer.source, Source::Native) && selection_checked.elapsed() >= SELECTION_INTERVAL {
            selection_checked = Instant::now();
            checks += 1;
            let (failure, has_area) = match read_captured(Some(offer.point)) {
                Ok((text, area)) => {
                    let moved = matches!((native,area),(Some(before),Some(now)) if
                        (before.end.x-now.end.x).abs()>SCROLLED || (before.end.y-now.end.y).abs()>SCROLLED);
                    native = native.or(area);
                    let reason = if text != selection.text {
                        Some("选中文字变化")
                    } else if moved {
                        Some("选区坐标移动")
                    } else {
                        None
                    };
                    (reason, area.is_some())
                }
                Err(reason) => (Some(reason), false),
            };
            if checks == 1 || failure.is_some() {
                trace.event(
                    "原生选区复查",
                    format_args!(
                        "序号={sequence} 第{checks}次 有坐标={has_area} 耗时={}ms 结果={}",
                        selection_checked.elapsed().as_millis(),
                        failure.unwrap_or("通过")
                    ),
                );
            }
            if let Some(reason) = failure {
                clear_if(app, Some(sequence), reason);
                return;
            }
        }
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(work) {
        tracing::error!("启动线程 {name} 失败: {error}");
    }
}

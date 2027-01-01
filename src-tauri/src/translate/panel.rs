//! 翻译悬浮窗（页面 translate-panel.html）：显示在选区旁边，出现时不抢焦点。
//!
//! - 焦点：窗口平时不接收键盘焦点，点按钮也不会把本应用带到前台；只有用户去点追问输入框、
//!   在译文里选字时，页面才来要焦点（[`focus`]），收起时把焦点还给原来的应用；
//! - 收起：点窗口外、切换应用、Esc、✕、再按一次快捷键。固定后只剩 ✕、快捷键和窗口内的 Esc；
//! - 会话内容只在页面和这里的 `session` 里，收起即清空，不落盘。

use super::screen::{screen_at, set_frame, Screen};
use super::Captured;
use crate::clipboard_panel::{frontmost_app, AppRef};
use crate::overlay::{release_keyboard, take_keyboard};
use att_core::settings::{HotkeyAction, HotkeySpec, TRANSLATE_PANEL_DEFAULT_SIZE, TRANSLATE_PANEL_MIN_SIZE};
use att_selection::geometry::place_panel;
use att_selection::{Area, Rect};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

pub(crate) const LABEL: &str = "translate-panel";
/// 窗口四周留给阴影的透明边（与 translate-panel.css 的 #app padding 一致，逻辑像素）
const SHADOW_EDGE: f64 = 16.0;
/// 与选区、屏幕边缘的距离（逻辑像素）
const GAP: f64 = 8.0;
const SCREEN_EDGE: f64 = 8.0;
/// 拖动时至少留这么多在屏幕里，免得拖出去找不回来（逻辑像素）
const KEEP_VISIBLE: f64 = 80.0;
/// 检查「前台换了应用」的间隔
const WATCH_INTERVAL: Duration = Duration::from_millis(150);
/// 把光标位置告诉页面的间隔
const POINTER_INTERVAL: Duration = Duration::from_millis(33);

struct State {
    visible: bool,
    pinned: bool,
    /// 正持有键盘焦点（用户点了输入框）
    focused: bool,
    /// 唤起时的前台应用（进程号）：据此判断切换应用
    origin: Option<u32>,
    /// 同上，收起时还焦点用（macOS 进程号 / Windows 窗口句柄）
    previous: Option<AppRef>,
    /// 面板本体的位置（全局坐标，不含阴影边）
    frame: Rect,
    /// 面板尺寸（逻辑像素）；跨到不同缩放的屏幕时按它重算 `frame`
    size: (f64, f64),
    area: Option<Area>,
    /// 用户拖过位置
    moved: bool,
    session: Option<Value>,
    target: Option<Captured>,
    sequence: u64,
    drag: Option<Drag>,
}

struct Drag {
    edges: Option<Edges>,
    cursor: (f64, f64),
    frame: Rect,
}

/// 拖的是哪几条边；都没有 = 移动窗口
#[derive(Debug, Clone, Copy, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Edges {
    left: bool,
    right: bool,
    top: bool,
    bottom: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    visible: false,
    pinned: false,
    focused: false,
    origin: None,
    previous: None,
    frame: Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 },
    size: (0.0, 0.0),
    area: None,
    moved: false,
    session: None,
    target: None,
    sequence: 0,
    drag: None,
});
/// 键盘钩子线程每次按键都要看，单独放一个原子量
static ESC_CLOSES: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static TRACKING: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn sync_escape(&self) {
        // 持有焦点时 Esc 由页面处理：输入法正在组字时 Esc 是取消组字
        ESC_CLOSES.store(self.visible && !self.pinned && !self.focused, Ordering::SeqCst);
    }
}

/// 预创建隐藏的窗口（首次唤起不等页面加载）；已存在时什么都不做。
pub(super) fn ensure(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(window) = app.get_webview_window(LABEL) {
        return Some(window);
    }
    let backend = app.try_state::<crate::AppState>()?;
    let init_script = format!(
        "window.__ATT_BACKEND_PORT__ = {}; window.__ATT_BACKEND_TOKEN__ = \"{}\"; window.__ATT_IS_DESKTOP__ = true;",
        backend.backend_port, backend.backend_token
    );
    let (width, height) = TRANSLATE_PANEL_DEFAULT_SIZE;
    let built = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("translate-panel.html".into()))
        .title("落墨")
        .inner_size(width as f64 + 2.0 * SHADOW_EDGE, height as f64 + 2.0 * SHADOW_EDGE)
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
        .initialization_script(&init_script)
        .build();
    match built {
        Ok(window) => {
            crate::overlay::prepare(&window);
            Some(window)
        }
        Err(error) => {
            tracing::error!("创建翻译悬浮窗失败: {error}");
            app.get_webview_window(LABEL)
        }
    }
}

pub(super) fn is_visible() -> bool {
    state().visible
}

/// 键盘在这扇窗里。
pub(crate) fn has_focus() -> bool {
    let state = state();
    state.visible && state.focused
}

/// 需要监听鼠标来判断「点了窗口外」。
pub(super) fn closes_on_outside_press() -> bool {
    let state = state();
    state.visible && !state.pinned
}

/// 面板上（含阴影边以内）的点。
pub(super) fn covers(point: (f64, f64)) -> bool {
    let state = state();
    state.visible && state.frame.contains(point.0, point.1)
}

/// 正在翻译的原文。
pub(super) fn current_text() -> Option<String> {
    state()
        .session
        .as_ref()
        .filter(|s| s["kind"] == "text")
        .and_then(|session| session["text"].as_str())
        .map(str::to_string)
}

/// 页面挂载时拉取当前会话（窗口第一次创建时，页面加载晚于推送）。
pub(crate) fn session() -> Value {
    state().session.clone().unwrap_or(Value::Null)
}

pub(super) fn is_current(id: u64) -> bool {
    let state = state();
    state.visible && state.sequence == id
}

/// 面板曾接收文字输入时，只能从面板本身让回焦点。用户切到其他应用时绝不再激活旧窗口。
pub(super) fn prepare_output(app: &AppHandle, id: u64, action: &str) -> Result<Captured, String> {
    let window = app.get_webview_window(LABEL).ok_or("助手窗口已关闭")?;
    let focused = window.is_focused().unwrap_or(false);
    let (target, restore) = {
        let mut state = state();
        if !state.visible || state.sequence != id {
            return Err("助手会话已更新".into());
        }
        let target =
            state.target.as_ref().filter(|t| t.allows(action)).cloned().ok_or("无法确认原来的编辑位置，请复制结果")?;
        let restore = if focused && state.focused {
            state.focused = false;
            state.sync_escape();
            state.previous
        } else {
            None
        };
        (target, restore)
    };
    if let Some(previous) = restore {
        if window.is_focused().unwrap_or(false) && is_current(id) {
            release_keyboard(&window, previous);
            for _ in 0..15 {
                // macOS 上前台一直是原来的应用，还要等键盘真的离开这扇窗
                if !window.is_focused().unwrap_or(false) && crate::desktop::focus_matches(target.focus) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    Ok(target)
}

pub(super) fn consume_target(id: u64) {
    let mut state = state();
    if state.sequence == id {
        state.target = None;
        if let Some(session) = state.session.as_mut() {
            session["can_replace"] = json!(false);
            session["can_insert"] = json!(false);
        }
    }
}

/// 面板显示期间追加的 Esc 绑定：只在没固定、没拿焦点时生效，并吞掉这次按键。
pub(crate) fn escape_binding() -> Option<HotkeySpec> {
    (super::waiting_for_copy() || ESC_CLOSES.load(Ordering::SeqCst)).then(|| HotkeySpec {
        action: HotkeyAction::DismissTranslation,
        modifiers: Default::default(),
        hid_key: Some(att_hotkey::HID_ESCAPE),
    })
}

/// 翻译一段选中的文字：已显示就在原窗口更新，固定的窗口位置和尺寸都不动。
pub(super) fn open_text(app: &AppHandle, captured: Captured) {
    let text = super::clean(&captured.text);
    open(
        app,
        json!({"kind":"text", "text": text, "original_text":captured.text, "source": "selection"}),
        captured.area,
        captured.pid,
        Some(captured),
    );
}

/// 助手与翻译共用同一扇窗。材料入口没有原地写回权限。
pub(super) fn open_assistant(
    app: &AppHandle,
    session: Value,
    target: Option<Captured>,
    area: Area,
    origin: Option<u32>,
) -> Result<(), String> {
    open(app, session, area, origin, target).then_some(()).ok_or_else(|| "无法打开文字助手窗口".into())
}

/// 缺少「辅助功能」权限：在同一个窗口里说明，并给出系统设置入口。
pub(super) fn open_permission(app: &AppHandle, area: Area, pid: Option<u32>) {
    open(app, json!({ "kind": "permission", "permission": "accessibility" }), area, pid, None);
}

fn open(app: &AppHandle, mut session: Value, area: Area, origin: Option<u32>, target: Option<Captured>) -> bool {
    let Some(backend) = app.try_state::<crate::AppState>() else { return false };
    let options = backend.core.read_settings(|settings| {
        json!({
            "assistant_enabled": settings.assistant.enabled,
            "mode": settings.translate_mode,
            "source_lang": settings.translate_source_lang,
            "target_lang": settings.translate_target_lang,
            "explain_lang": settings.translate_explain_lang,
            "model_id": settings.translate_model_id,
        })
    });
    session["can_replace"] = json!(target.as_ref().is_some_and(|t| t.allows("replace")));
    session["can_insert"] = json!(target.as_ref().is_some_and(|t| t.allows("insert")));
    if let (Some(session), Some(options)) = (session.as_object_mut(), options.as_object()) {
        session.extend(options.clone());
    }
    let Some(window) = ensure(app) else { return false };
    // 键盘在这扇窗里时取到的来源是本应用；「切换应用」要按真正的前台判断（macOS 上前台一直没变）
    let origin = match origin {
        Some(pid) if pid == std::process::id() => att_selection::foreground_app().map(|app| app.pid),
        origin => origin,
    };
    let stay = {
        let state = state();
        state.visible && state.pinned
    };
    // 取屏幕信息要等主线程，主线程也会来拿这把锁：一律在锁外算好
    let saved = saved_size(app);
    let placed = if stay {
        None
    } else {
        let Some(placed) = place(app, &area, saved) else { return false };
        Some(placed)
    };
    // 建窗期间切换应用时，不把刚切到的窗口当作选区所属窗口。
    let previous = frontmost_app().filter(|_| target.as_ref().is_none_or(|t| crate::desktop::focus_matches(t.focus)));
    {
        let mut state = state();
        state.sequence += 1;
        session["id"] = json!(state.sequence);
        session["pinned"] = json!(stay);
        if !stay {
            state.pinned = false;
            state.moved = false;
        }
        state.origin = origin;
        state.previous = previous;
        state.target = target;
        if let Some((frame, unit)) = placed {
            state.frame = frame;
            state.size = (frame.width / unit, frame.height / unit);
        }
        state.area = Some(area);
        state.drag = None;
        state.visible = true;
        state.session = Some(session.clone());
        state.sync_escape();
        // 先让页面换成新内容再显示，不闪上一次的结果；持锁推送保证顺序与状态一致
        let _ = app.emit_to(LABEL, "translate-panel:open", session);
    }
    if let Some((frame, _)) = placed {
        apply(app, &window, &frame);
        let _ = window.show();
    }
    watch_foreground(app);
    track_pointer(app);
    true
}

/// 面板该放的位置与那块屏幕的坐标单位：选区所在的屏幕上，按下、上、右、左找放得下的一侧。
fn place(app: &AppHandle, area: &Area, size: (f64, f64)) -> Option<(Rect, f64)> {
    let anchor = (area.end.x + area.end.width / 2.0, area.end.y + area.end.height / 2.0);
    let Screen { work, unit } = screen_at(app, anchor)?;
    let edge = SCREEN_EDGE * unit;
    let width = (size.0 * unit).min(work.width - 2.0 * edge);
    let height = (size.1 * unit).min(work.height - 2.0 * edge);
    let (x, y) = place_panel(area, (width, height), GAP * unit, edge, &work);
    Some((Rect::new(x, y, width, height), unit))
}

/// 面板本体的位置换成窗口的位置（四周多出阴影边）。
fn apply(app: &AppHandle, window: &tauri::WebviewWindow, frame: &Rect) {
    let unit = screen_at(app, center(frame)).map_or(1.0, |screen| screen.unit);
    let edge = SHADOW_EDGE * unit;
    set_frame(window, &Rect::new(frame.x - edge, frame.y - edge, frame.width + 2.0 * edge, frame.height + 2.0 * edge));
}

fn center(frame: &Rect) -> (f64, f64) {
    (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0)
}

fn saved_size(app: &AppHandle) -> (f64, f64) {
    app.try_state::<crate::AppState>()
        .map(|state| {
            state.core.read_settings(|settings| (settings.translate_panel_width, settings.translate_panel_height))
        })
        .map(|(width, height)| {
            (width.max(TRANSLATE_PANEL_MIN_SIZE.0) as f64, height.max(TRANSLATE_PANEL_MIN_SIZE.1) as f64)
        })
        .unwrap_or((TRANSLATE_PANEL_DEFAULT_SIZE.0 as f64, TRANSLATE_PANEL_DEFAULT_SIZE.1 as f64))
}

/// 收起并清空本次会话。`give_back`：焦点在这里时还给原来的应用（Esc、✕、快捷键）；
/// 点了别处、切了应用时焦点已经在用户要去的地方，不再抢回来。
pub(crate) fn close(app: &AppHandle, give_back: bool) {
    let (focused, previous) = {
        let mut state = state();
        if !state.visible {
            return;
        }
        let focused = std::mem::take(&mut state.focused);
        state.visible = false;
        state.pinned = false;
        state.session = None;
        state.target = None;
        state.area = None;
        state.drag = None;
        state.origin = None;
        state.sync_escape();
        let _ = app.emit_to(LABEL, "translate-panel:close", ());
        (focused, state.previous.take())
    };
    // 先还焦点再隐藏：反过来系统会先激活本应用的主窗口，看起来闪一下
    if let Some(window) = app.get_webview_window(LABEL) {
        if let Some(previous) = previous.filter(|_| focused && give_back) {
            release_keyboard(&window, previous);
        }
        let _ = window.hide();
        if focused {
            let _ = window.set_focusable(false);
        }
        // 隐藏途中又翻译了新的选区：它的 show 可能排在这次 hide 前面，补一次
        if state().visible {
            let _ = window.show();
        }
    }
}

/// 用户去点了输入框或在内容里选了字：这时才接收键盘焦点。
pub(crate) fn focus(app: &AppHandle) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    {
        let mut state = state();
        if !state.visible || state.focused {
            return;
        }
        state.focused = true;
        state.sync_escape();
    }
    take_keyboard(&window);
}

/// 窗口失去键盘焦点：没固定就收起，固定的恢复成不接收焦点。
pub(crate) fn on_blur(app: &AppHandle) {
    let pinned = {
        let mut state = state();
        if !state.visible || !std::mem::take(&mut state.focused) {
            return;
        }
        state.sync_escape();
        state.pinned
    };
    if pinned {
        if let Some(window) = app.get_webview_window(LABEL) {
            let _ = window.set_focusable(false);
        }
    } else {
        close(app, false);
    }
}

pub(crate) fn set_pinned(app: &AppHandle, pinned: bool) {
    let front = att_selection::foreground_app().map(|app| app.pid);
    {
        let mut state = state();
        if !state.visible {
            return;
        }
        state.pinned = pinned;
        if !pinned {
            // 取消固定时用户多半已经换过应用：以现在的前台为准，免得一取消就被当成「切换应用」收起
            state.origin = front;
        }
        state.sync_escape();
    }
    watch_foreground(app);
}

/// 显示期间定时看前台应用：换了就收起（固定时不看）。
fn watch_foreground(app: &AppHandle) {
    if WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    let spawned = std::thread::Builder::new().name("att-translate-watch".into()).spawn(move || {
        // 刚拿到焦点时，本应用已在前台而窗口还没记成有焦点：连续两次才算
        let mut strikes = 0;
        loop {
            std::thread::sleep(WATCH_INTERVAL);
            let (visible, pinned, focused, origin) = {
                let state = state();
                (state.visible, state.pinned, state.focused, state.origin)
            };
            if !visible {
                break;
            }
            let current = att_selection::foreground_app().map(|app| app.pid);
            let own = Some(std::process::id());
            let stayed = pinned || current.is_none() || current == origin || (current == own && focused);
            strikes = if stayed { 0 } else { strikes + 1 };
            if strikes >= 2 {
                close(&app, false);
                break;
            }
        }
        WATCHING.store(false, Ordering::SeqCst);
        // 退出途中又打开了：补上
        if state().visible {
            watch_foreground(&app);
        }
    });
    if let Err(error) = spawned {
        WATCHING.store(false, Ordering::SeqCst);
        tracing::error!("翻译悬浮窗的前台监视线程启动失败: {error}");
    }
}

/// 显示期间把光标在页面里的位置（CSS px，移出为 null）推给页面，由页面决定谁处于悬停态。
///
/// 不能靠 CSS 的 `:hover`：这扇窗平时不是关键窗口，WebKit 对非活动页面的鼠标移动只更新滚动条，
/// 按钮既没有悬停反馈，点过之后又一直停在悬停态。
fn track_pointer(app: &AppHandle) {
    if TRACKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    let spawned = std::thread::Builder::new().name("att-translate-pointer".into()).spawn(move || {
        let mut last = None;
        while state().visible {
            let point = att_selection::pointer::position().and_then(page_point);
            if point != last {
                let _ = app.emit_to(LABEL, "translate-panel:pointer", point);
                last = point;
            }
            std::thread::sleep(POINTER_INTERVAL);
        }
        TRACKING.store(false, Ordering::SeqCst);
        if state().visible {
            track_pointer(&app);
        }
    });
    if let Err(error) = spawned {
        TRACKING.store(false, Ordering::SeqCst);
        tracing::error!("翻译悬浮窗的光标跟踪线程启动失败: {error}");
    }
}

/// 全局坐标换成页面坐标；不在面板上返回 None。缩放用面板的逻辑尺寸反推，不用去问主线程。
fn page_point(point: (f64, f64)) -> Option<(f64, f64)> {
    let state = state();
    if !state.frame.contains(point.0, point.1) || state.size.0 <= 0.0 {
        return None;
    }
    let unit = state.frame.width / state.size.0;
    Some(((point.0 - state.frame.x) / unit + SHADOW_EDGE, (point.1 - state.frame.y) / unit + SHADOW_EDGE))
}

/// 开始拖动：`edges` 为空是移动窗口，否则是调整尺寸。位移按系统光标算，不依赖页面坐标。
pub(crate) fn drag_start(edges: Option<Edges>) {
    let Some(cursor) = att_selection::pointer::position() else { return };
    let mut state = state();
    if state.visible {
        state.drag = Some(Drag { edges, cursor, frame: state.frame });
    }
}

pub(crate) fn drag_update(app: &AppHandle) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let Some(cursor) = att_selection::pointer::position() else { return };
    let Some(Screen { work, unit }) = screen_at(app, cursor) else { return };
    let frame = {
        let mut state = state();
        let Some(drag) = &state.drag else { return };
        let delta = (cursor.0 - drag.cursor.0, cursor.1 - drag.cursor.1);
        let frame = match drag.edges {
            None => moved(&drag.frame, delta, state.size, &work, unit),
            Some(edges) => resized(&drag.frame, delta, edges, &work, unit),
        };
        match drag.edges {
            None => state.moved = true,
            Some(_) => state.size = (frame.width / unit, frame.height / unit),
        }
        state.frame = frame;
        frame
    };
    apply(app, &window, &frame);
}

/// 松手：尺寸记进设置，位置只影响当前这个窗口。
pub(crate) fn drag_end(app: &AppHandle) {
    drag_update(app);
    let resized = {
        let mut state = state();
        state.drag.take().filter(|drag| drag.edges.is_some()).map(|_| state.size)
    };
    if let Some((width, height)) = resized {
        save_settings(app, |settings| settings.set_translate_panel_size(width.round() as i64, height.round() as i64));
    }
}

/// 移动后的位置：跨到不同缩放的屏幕时按逻辑尺寸重算大小，并至少留一截在屏幕里。
fn moved(start: &Rect, delta: (f64, f64), size: (f64, f64), work: &Rect, unit: f64) -> Rect {
    let (width, height) = (size.0 * unit, size.1 * unit);
    let keep = KEEP_VISIBLE * unit;
    let x = (start.x + delta.0).min(work.right() - keep).max(work.x + keep - width);
    // 顶部是拖动把手，必须留在工作区里
    let y = (start.y + delta.1).min(work.bottom() - keep / 2.0).max(work.y);
    Rect::new(x, y, width, height)
}

/// 调整尺寸：对边不动，不小于最小尺寸，拖动的边不出工作区。
fn resized(start: &Rect, delta: (f64, f64), edges: Edges, work: &Rect, unit: f64) -> Rect {
    let (min_width, min_height) = (TRANSLATE_PANEL_MIN_SIZE.0 as f64 * unit, TRANSLATE_PANEL_MIN_SIZE.1 as f64 * unit);
    let (mut left, mut right, mut top, mut bottom) = (start.x, start.right(), start.y, start.bottom());
    if edges.left {
        left = (left + delta.0).max(work.x.min(start.x)).min(right - min_width);
    } else if edges.right {
        right = (right + delta.0).min(work.right().max(start.right())).max(left + min_width);
    }
    if edges.top {
        top = (top + delta.1).max(work.y.min(start.y)).min(bottom - min_height);
    } else if edges.bottom {
        bottom = (bottom + delta.1).min(work.bottom().max(start.bottom())).max(top + min_height);
    }
    Rect::new(left, top, right - left, bottom - top)
}

/// 设置页显示用：记住的尺寸、窗口现在有没有被拖离选区。
pub(crate) fn layout(app: &AppHandle) -> Value {
    let (width, height) = saved_size(app);
    let state = state();
    json!({
        "width": width,
        "height": height,
        "default_width": TRANSLATE_PANEL_DEFAULT_SIZE.0,
        "default_height": TRANSLATE_PANEL_DEFAULT_SIZE.1,
        "moved": state.visible && state.moved,
    })
}

/// 恢复默认尺寸；窗口正显示着就当场调整（左上角不动）。
pub(crate) fn reset_size(app: &AppHandle) {
    save_settings(app, |settings| {
        settings.set_translate_panel_size(TRANSLATE_PANEL_DEFAULT_SIZE.0, TRANSLATE_PANEL_DEFAULT_SIZE.1)
    });
    let size = (TRANSLATE_PANEL_DEFAULT_SIZE.0 as f64, TRANSLATE_PANEL_DEFAULT_SIZE.1 as f64);
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let current = state().frame;
    let unit = screen_at(app, center(&current)).map_or(1.0, |screen| screen.unit);
    let frame = {
        let mut state = state();
        if !state.visible {
            return;
        }
        state.size = size;
        state.frame = Rect::new(state.frame.x, state.frame.y, size.0 * unit, size.1 * unit);
        state.frame
    };
    apply(app, &window, &frame);
}

/// 恢复默认位置：被拖走的窗口回到选区旁边。
pub(crate) fn reset_position(app: &AppHandle) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let (area, size) = {
        let state = state();
        let Some(area) = state.area.filter(|_| state.visible) else { return };
        (area, state.size)
    };
    let Some((frame, unit)) = place(app, &area, size) else { return };
    {
        let mut state = state();
        state.frame = frame;
        state.size = (frame.width / unit, frame.height / unit);
        state.moved = false;
    }
    apply(app, &window, &frame);
}

fn save_settings(app: &AppHandle, change: impl FnOnce(&mut att_core::settings::UserSettings)) {
    if let Some(state) = app.try_state::<crate::AppState>() {
        if let Err(error) = state.core.update_settings(change) {
            tracing::warn!("保存翻译悬浮窗尺寸失败: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect { x: 0.0, y: 30.0, width: 1440.0, height: 870.0 };
    const START: Rect = Rect { x: 300.0, y: 200.0, width: 460.0, height: 420.0 };

    fn edges(left: bool, right: bool, top: bool, bottom: bool) -> Edges {
        Edges { left, right, top, bottom }
    }

    #[test]
    fn 调整尺寸_对边不动_不小于最小尺寸_不出屏幕() {
        let wider = resized(&START, (50.0, 30.0), edges(false, true, false, true), &WORK, 1.0);
        assert_eq!(wider, Rect::new(300.0, 200.0, 510.0, 450.0));
        let corner = resized(&START, (400.0, 400.0), edges(true, false, true, false), &WORK, 1.0);
        assert_eq!(corner, Rect::new(400.0, 340.0, 360.0, 280.0), "拖过头停在最小尺寸，右下角不动");
        let huge = resized(&START, (9000.0, 9000.0), edges(false, true, false, true), &WORK, 1.0);
        assert_eq!((huge.right(), huge.bottom()), (WORK.right(), WORK.bottom()));
        let scaled = resized(&START, (-900.0, 0.0), edges(false, true, false, false), &WORK, 1.25);
        assert_eq!(scaled.width, 450.0, "Windows 125% 缩放下最小 360 逻辑像素");
    }

    #[test]
    fn 移动_顶部把手留在屏幕里_换缩放时按逻辑尺寸重算() {
        let size = (460.0, 420.0);
        assert_eq!(moved(&START, (10.0, -20.0), size, &WORK, 1.0), Rect::new(310.0, 180.0, 460.0, 420.0));
        let up = moved(&START, (0.0, -900.0), size, &WORK, 1.0);
        assert_eq!(up.y, WORK.y);
        let away = moved(&START, (5000.0, 5000.0), size, &WORK, 1.0);
        assert!(away.x <= WORK.right() - 80.0 && away.y <= WORK.bottom() - 40.0);
        let bigger = moved(&START, (0.0, 0.0), size, &WORK, 2.0);
        assert_eq!((bigger.width, bigger.height), (920.0, 840.0));
    }
}

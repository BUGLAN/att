//! 录音悬浮窗（屏幕底部居中的极简胶囊：一枚与托盘同源的印章 + 至多一行文字）。
//!
//! 由录音 Actor 直接驱动（不经过主窗口前端：主窗口在后台/隐藏时同样可见）。
//! 页面 floating.html 里的 `window.floatingAPI` 由 floating.js 在 Tauri 下垫片实现：
//! 订阅 `floating:state`、挂载时 `get_floating_state` 拉取最近状态、关闭走 `hide_floating_window`。
//!
//! 摇动唤出（设置里开启）：左右摇鼠标时在摇动处出现「錄」印章（[`summon`]），点一下在原地开始录音、
//! 再点一下结束；点别处、或过了设置的秒数还没点就消失。其余方式开始的录音仍在屏幕底部居中。
//! 点击不能让本应用变成前台：录音的输出目标是「开始时的前台应用」，被抢走焦点文字就进不了原输入框。
//!
//! 点击穿透：窗口比胶囊大一圈（给入场位移和生长留位置），透明的部分不能挡住下面应用的点击——
//! 用户多半正对着屏幕底部的输入框说话。页面上报胶囊所在区域（`floating_hit_rect`），
//! 窗口显示期间按光标是否落在胶囊上切换 `set_ignore_cursor_events`。

use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

pub(crate) const LABEL: &str = "floating";
/// 窗口按胶囊最大尺寸（约 342×42，单行）再留一点边；胶囊在窗口内贴底居中、按内容横向生长
const WIDTH: f64 = 360.0;
const HEIGHT: f64 = 64.0;
const BOTTOM_OFFSET: f64 = 28.0;
/// 回到待命后等胶囊淡完（floating.css .capsule.leaving 的 opacity 180ms / transform 200ms）再隐藏窗口
const HIDE_AFTER_FADE: Duration = Duration::from_millis(240);
/// 点击穿透的光标检查间隔
const HIT_POLL: Duration = Duration::from_millis(40);
/// 命中区域向外放宽的余量（CSS px）：贴着胶囊边缘也能点到 ✕
const HIT_MARGIN: f64 = 4.0;

static LAST_STATE: Mutex<Option<Value>> = Mutex::new(None);
/// 胶囊在窗口里的区域 [x, y, 宽, 高]（CSS px，相对窗口左上角）；None = 胶囊不可见，整窗穿透
static HIT_RECT: Mutex<Option<[f64; 4]>> = Mutex::new(None);

/// 只有一枚印章时，胶囊中心离窗口顶边多远：窗口高 − 贴底边距 8 − 胶囊 42 的一半（floating.css）
const SEAL_CENTER_Y: f64 = HEIGHT - 8.0 - 21.0;
/// 摇动唤出的位置（全局坐标：macOS 为点，Windows 为物理像素）；None = 屏幕底部居中
static ANCHOR: Mutex<Option<(f64, f64)>> = Mutex::new(None);
/// 点了唤出的印章：接下来开始的这段录音留在原地
static STAY: AtomicBool = AtomicBool::new(false);

/// 窗口显示时唤醒点击穿透循环（Notify 会留住一次唤醒，不怕循环还没开始等）
fn shown_signal() -> &'static Notify {
    static SIGNAL: OnceLock<Notify> = OnceLock::new();
    SIGNAL.get_or_init(Notify::new)
}

/// 预创建隐藏的悬浮窗（首次录音时立即可显示，不等页面加载）。
pub(crate) fn create(app: &AppHandle) -> tauri::Result<()> {
    if app.get_webview_window(LABEL).is_some() {
        tracing::debug!("悬浮窗已存在，复用（label={LABEL}）");
        return Ok(());
    }
    let builder = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("floating.html".into()))
        .title("落墨")
        .inner_size(WIDTH, HEIGHT)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        // 不抢焦点的窗口上，✕ 第一下点击就要生效
        .accept_first_mouse(true)
        .shadow(false)
        // 永远不接收键盘焦点：点唤出的印章时，输入光标要留在原来的输入框里
        .focusable(false)
        .visible(false);
    // Windows：tao 0.37.1 起，用 `.focused(false)` 创建的窗口在后续 `show()` 时会被激活（tao PR #1342），
    // 悬浮窗一出现就抢走前台焦点，输出阶段复核「前台窗口仍是录音开始时的那个」必然失败（#100），
    // 结果只写剪贴板、进不了原输入框。上面的 `.focusable(false)` 让 tao 给窗口加 `WS_EX_NOACTIVATE`，
    // 显示（`ShowWindow(SW_SHOW)`）不再激活窗口；显隐仍走 `window.show()` / `hide()`，
    // 保证 tao 的可见性缓存与点击穿透循环一致。
    let window = builder.build()?;
    prevent_activation(&window);
    tracing::debug!(
        "悬浮窗创建成功：label={LABEL} size={:?} visible={:?}",
        window.outer_size().ok(),
        window.is_visible().ok()
    );
    tauri::async_runtime::spawn(click_through_loop(app.clone()));
    Ok(())
}

/// macOS：点这个窗口不激活本应用。`focusable(false)` 只管键盘焦点，普通窗口被点一下仍会把应用带到前台；
/// 系统只给 NSPanel 开放了「点击不激活」，而 tao 建的是 NSWindow，这里直接设面板内部用的同一个开关
/// （2026-12 实测：不设时点击后前台变成本应用，设了以后前台不变、点击照常收到）。
#[cfg(target_os = "macos")]
pub(crate) fn prevent_activation(window: &tauri::WebviewWindow) {
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};
    let Ok(ns_window) = window.ns_window() else { return };
    let ns_window = ns_window as *mut AnyObject;
    unsafe {
        let supported: bool = msg_send![ns_window, respondsToSelector: sel!(_setPreventsActivation:)];
        if supported {
            let _: () = msg_send![ns_window, _setPreventsActivation: true];
        } else {
            tracing::error!("系统不支持「点击不激活」，点悬浮窗会抢走前台焦点");
        }
    }
}

/// Windows 上 `focusable(false)`（WS_EX_NOACTIVATE）已经同时管住了激活。
#[cfg(not(target_os = "macos"))]
pub(crate) fn prevent_activation(_: &tauri::WebviewWindow) {}

/// 页面上报胶囊区域（尺寸变化、进入 / 退出淡出时）。
pub(crate) fn set_hit_rect(rect: Option<[f64; 4]>) {
    if let Ok(mut slot) = HIT_RECT.lock() {
        *slot = rect;
    }
}

fn hits(rect: [f64; 4], x: f64, y: f64) -> bool {
    let [left, top, width, height] = rect;
    x >= left - HIT_MARGIN && x <= left + width + HIT_MARGIN && y >= top - HIT_MARGIN && y <= top + height + HIT_MARGIN
}

/// 光标相对窗口左上角的 CSS px 坐标。
fn cursor_in_window(window: &tauri::WebviewWindow, primary_scale: f64) -> Option<(f64, f64)> {
    let cursor = window.cursor_position().ok()?;
    // macOS：tao 把光标按主显示器缩放放大成了物理像素，先除回点；Windows 本来就是全局物理像素
    let unit = if cfg!(target_os = "macos") { primary_scale } else { 1.0 };
    point_in_window(window, (cursor.x / unit, cursor.y / unit))
}

/// 全局坐标（macOS 为点，Windows 为物理像素）换成相对窗口左上角的 CSS px。
fn point_in_window(window: &tauri::WebviewWindow, point: (f64, f64)) -> Option<(f64, f64)> {
    let origin = window.inner_position().ok()?;
    let scale = window.scale_factor().ok()?;
    // macOS：窗口位置按所在屏缩放放大过，除回点（= CSS px）再相减；Windows：先相减再按窗口缩放换成 CSS px
    Some(if cfg!(target_os = "macos") {
        (point.0 - origin.x as f64 / scale, point.1 - origin.y as f64 / scale)
    } else {
        ((point.0 - origin.x as f64) / scale, (point.1 - origin.y as f64) / scale)
    })
}

/// 窗口显示期间轮询光标：落在胶囊上才接收鼠标，其余透明部分让点击穿透到下面的应用。
async fn click_through_loop(app: AppHandle) {
    loop {
        shown_signal().notified().await;
        let Some(window) = app.get_webview_window(LABEL) else { continue };
        let primary_scale = window.primary_monitor().ok().flatten().map(|m| m.scale_factor()).unwrap_or(1.0);
        let mut ignoring = None;
        while window.is_visible().unwrap_or(false) {
            let rect = HIT_RECT.lock().ok().and_then(|r| *r);
            let inside = match (rect, cursor_in_window(&window, primary_scale)) {
                (Some(rect), Some((x, y))) => hits(rect, x, y),
                // 量不到光标：宁可接收点击，别让 ✕ 点不到
                (Some(_), None) => true,
                (None, _) => false,
            };
            if ignoring != Some(!inside) {
                let _ = window.set_ignore_cursor_events(!inside);
                if !inside && ignoring.is_some() {
                    // 穿透后页面收不到 mouseleave：补一个，免得悬停态卡住（结果态的收起会一直暂停）
                    let _ = app.emit_to(LABEL, "floating:pointer-out", ());
                }
                ignoring = Some(!inside);
            }
            tokio::time::sleep(HIT_POLL).await;
        }
    }
}

/// 放到鼠标所在显示器的底部居中（多屏时跟着用户正在看的那块屏），取不到再退回主显示器。
fn position_bottom_center(window: &tauri::WebviewWindow) {
    let Some(monitor) = monitor_under_cursor(window).or_else(|| window.primary_monitor().ok().flatten()) else {
        tracing::warn!("悬浮窗定位：取不到任何显示器，跳过");
        return;
    };
    // 先在该显示器的物理像素里算好（窗口的物理尺寸按它落到的那块屏的缩放算）
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    let x = area.position.x as f64 + (area.size.width as f64 - WIDTH * scale) / 2.0;
    let y = area.position.y as f64 + area.size.height as f64 - (HEIGHT + BOTTOM_OFFSET) * scale;
    tracing::debug!(
        "悬浮窗定位：monitor={:?} scale={scale} work_area=({},{} {}x{}) → ({x:.0}, {y:.0})",
        monitor.name(),
        area.position.x,
        area.position.y,
        area.size.width,
        area.size.height
    );
    // macOS 的全局坐标是点：各显示器的物理坐标是按各自缩放放大的，除回该屏缩放才是全局坐标；
    // Windows 的物理坐标本身就是全局虚拟桌面坐标（逻辑坐标会按窗口当前所在屏的缩放换算，跨屏混合缩放时算偏）
    #[cfg(target_os = "macos")]
    let _ = window.set_position(tauri::LogicalPosition::new(x / scale, y / scale));
    #[cfg(not(target_os = "macos"))]
    let _ = window.set_position(tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32));
}

/// 放到该在的位置：摇动唤出的在摇动处，其余在屏幕底部居中。
fn place(window: &tauri::WebviewWindow) {
    let anchor = ANCHOR.lock().ok().and_then(|anchor| *anchor);
    match anchor {
        Some(point) => place_at(window, point, false),
        None => position_bottom_center(window),
    }
}

/// 让印章中心落在 `point`；`fit` 时整个窗口收进屏幕（录音后胶囊要向两侧展开，靠边时不能伸出去）。
fn place_at(window: &tauri::WebviewWindow, point: (f64, f64), fit: bool) {
    let Some(monitor) = window.monitor_from_point(point.0, point.1).ok().flatten() else {
        tracing::warn!("悬浮窗定位：({:.0}, {:.0}) 不在任何显示器上，改到屏幕底部", point.0, point.1);
        return position_bottom_center(window);
    };
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    // 与 position_bottom_center 同一套坐标换算：macOS 的全局坐标是点，Windows 是物理像素
    let (unit, to_global) = if cfg!(target_os = "macos") { (1.0, 1.0 / scale) } else { (scale, 1.0) };
    let area = [
        area.position.x as f64 * to_global,
        area.position.y as f64 * to_global,
        area.size.width as f64 * to_global,
        area.size.height as f64 * to_global,
    ];
    let (x, y) = anchored_origin(point, unit, fit.then_some(area));
    tracing::debug!("悬浮窗定位：摇动处 ({:.0}, {:.0}) → ({x:.0}, {y:.0})", point.0, point.1);
    #[cfg(target_os = "macos")]
    let _ = window.set_position(tauri::LogicalPosition::new(x, y));
    #[cfg(not(target_os = "macos"))]
    let _ = window.set_position(tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32));
}

/// 印章中心在 `point` 时窗口左上角的位置；`unit` 是一个 CSS 像素对应几个坐标单位，`area` 给了就收进去。
fn anchored_origin(point: (f64, f64), unit: f64, area: Option<[f64; 4]>) -> (f64, f64) {
    let (x, y) = (point.0 - WIDTH / 2.0 * unit, point.1 - SEAL_CENTER_Y * unit);
    let Some([left, top, width, height]) = area else { return (x, y) };
    (x.min(left + width - WIDTH * unit).max(left), y.min(top + height - HEIGHT * unit).max(top))
}

fn monitor_under_cursor(window: &tauri::WebviewWindow) -> Option<tauri::Monitor> {
    let cursor = window.cursor_position().ok()?;
    // macOS：tao 把光标坐标按主显示器缩放放大成了物理像素，查显示器却按点比（CGDisplayBounds），先除回去
    #[cfg(target_os = "macos")]
    let cursor = {
        let scale = window.primary_monitor().ok()??.scale_factor();
        tauri::PhysicalPosition::new(cursor.x / scale, cursor.y / scale)
    };
    window.monitor_from_point(cursor.x, cursor.y).ok().flatten()
}

fn idle_state() -> Value {
    json!({ "phase": "idle", "text": "", "duration": 0 })
}

fn phase_of(state: Option<&Value>) -> &str {
    state.and_then(|s| s["phase"].as_str()).unwrap_or("idle")
}

/// 会话已结束（待命 / 成 / 敗 / 切换预设的提示）：只有这时才允许悬浮窗自己收起。
fn is_settled(state: Option<&Value>) -> bool {
    matches!(phase_of(state), "idle" | "complete" | "error" | "notice")
}

/// 摇动鼠标唤出：在摇动处显示一枚「錄」印章，等用户点，`hold` 这么久没点就收起。会话进行中、或已经唤出时忽略。
pub(crate) fn summon(app: &AppHandle, x: f64, y: f64, hold: Duration) {
    if !is_settled(Some(&last_state())) {
        return;
    }
    if let Ok(mut anchor) = ANCHOR.lock() {
        *anchor = Some((x, y));
    }
    if let Some(window) = app.get_webview_window(LABEL).filter(|window| window.is_visible().unwrap_or(false)) {
        // 上一段的结果还没收起：直接挪过来
        place(&window);
    }
    update(app, json!({ "phase": "summon", "hold_ms": hold.as_millis() as u64 }), true);
}

/// 正显示着摇动唤出、还没点的印章。
pub(crate) fn is_summoned() -> bool {
    phase_of(Some(&last_state())) == "summon"
}

/// 唤出的印章还没点时，在 `(x, y)`（全局坐标）按下了左键或右键：点的是别处就收起，点在印章上由页面处理。
pub(crate) fn press_elsewhere(app: &AppHandle, x: f64, y: f64) {
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let rect = HIT_RECT.lock().ok().and_then(|rect| *rect);
    let on_seal = match (rect, point_in_window(&window, (x, y))) {
        (Some(rect), Some((x, y))) => hits(rect, x, y),
        _ => false,
    };
    // 取坐标要等主线程，期间印章可能已被点开始录音：收起只对仍在等点的印章生效
    if !on_seal && publish(app, |last| (phase_of(last) == "summon").then(idle_state)) {
        hide_after_fade(app);
    }
}

/// 点了唤出的印章：马上要开始的录音留在原地。
pub(crate) fn stay() {
    STAY.store(true, Ordering::SeqCst);
}

/// 新一段录音开始时的位置：点印章开始的留在原地（收进屏幕），别的方式开始的回到屏幕底部。
fn settle_position(app: &AppHandle) {
    let stay = STAY.swap(false, Ordering::SeqCst);
    let Some(point) = ANCHOR.lock().ok().and_then(|mut anchor| if stay { *anchor } else { anchor.take() }) else {
        return;
    };
    let Some(window) = app.get_webview_window(LABEL) else { return };
    if stay {
        place_at(&window, point, true);
    } else {
        position_bottom_center(&window);
    }
}

/// 切换优化预设的提示：会话进行中不打断；空闲时弹出一枚「潤」+ 预设名，
/// 停留片刻后收起（与成 / 敗同样由页面计时发起收起）。
pub(crate) fn preset_notice(app: &AppHandle, name: &str) {
    if !is_settled(Some(&last_state())) {
        return;
    }
    update(app, json!({ "phase": "notice", "text": name, "duration": 0 }), true);
}

/// 建连成功（connecting → recording）在悬浮窗里是同一个状态：沿用已经出来的字，
/// 否则 Actor 补发的这条不带文字的「录音中」会把识别中间结果清空，字重新墨晕一遍。
fn carry_live_text(mut next: Value, last: Option<&Value>) -> Value {
    if let Some(last) = last.filter(|last| phase_of(Some(last)) == "recording" && last["mode"] == next["mode"]) {
        if phase_of(Some(&next)) == "recording" && next["text"].as_str().unwrap_or("").is_empty() {
            next["text"] = last["text"].clone();
            next["pending"] = last["pending"].clone();
        }
    }
    next
}

/// 悬浮窗状态的唯一写入口：在锁内读最近状态、决定新状态并推送。
/// 持锁推送保证页面收到的顺序与这里写入的顺序一致（emit 只投递脚本，不等主线程，持锁无死锁风险；
/// 窗口显隐要等主线程，一律放到锁外）。`decide` 返回 None 表示放弃这次写入。
fn publish(app: &AppHandle, decide: impl FnOnce(Option<&Value>) -> Option<Value>) -> bool {
    let Ok(mut last) = LAST_STATE.lock() else { return false };
    let Some(next) = decide(last.as_ref()) else { return false };
    *last = Some(next.clone());
    let _ = app.emit_to(LABEL, "floating:state", next);
    true
}

fn show_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(LABEL) else {
        tracing::warn!("悬浮窗 show：找不到窗口（label={LABEL}），可能未创建成功");
        return;
    };
    if !window.is_visible().unwrap_or(false) {
        place(&window);
        tracing::debug!(
            "悬浮窗 show 前：pos={:?} size={:?} scale={:?}",
            window.outer_position().ok(),
            window.outer_size().ok(),
            window.scale_factor().ok()
        );
        let _ = window.show();
        shown_signal().notify_one();
        tracing::debug!("悬浮窗 show 后：visible={:?}", window.is_visible().ok());
    } else {
        tracing::debug!("悬浮窗已可见，跳过 show");
    }
}

/// 推送状态；`show=true` 时同时显示（不抢焦点，避免打断用户正在输入的窗口）。
pub(crate) fn update(app: &AppHandle, state: Value, show: bool) {
    if !show {
        publish(app, |last| Some(carry_live_text(state, last)));
        return;
    }
    // 先写状态、后判断可见性：与 [`dismiss`] 的复查配合，新会话不会被并发的收起藏掉。
    // 但要等窗口显示出来再推给页面：页面在隐藏期间收到新会话就会提前重建胶囊、播入场动效，
    // 窗口出现那一下会闪一帧；显示时页面仍是透明的待命态，胶囊才从透明淡入
    let mut starting = false;
    if let Ok(mut last) = LAST_STATE.lock() {
        let was_idle = is_settled(last.as_ref()) || phase_of(last.as_ref()) == "summon";
        let next = carry_live_text(state, last.as_ref());
        starting = was_idle && phase_of(Some(&next)) == "recording";
        *last = Some(next);
    }
    if starting {
        settle_position(app);
    }
    show_window(app);
    // 推此刻最新的状态：期间若有更新的写入（中间结果 / 收起），以它为准，页面不会收到倒序的旧状态
    publish(app, |last| last.cloned());
}

/// 识别中间结果（流式 / 多段）：只在悬浮窗仍处于「聽」时生效。
/// 识别回调与录音 Actor 不在同一线程，松开后 Actor 已推「轉」，晚到的中间结果不能再把它推回「聽」。
pub(crate) fn update_partial(app: &AppHandle, state: Value) {
    publish(app, |last| (phase_of(last) == "recording").then_some(state));
}

/// 收起（取消 / 没说话 / 托盘切换）：页面先回到待命淡出胶囊，淡完再隐藏窗口。
///
/// 不能当场隐藏：系统会留着窗口隐藏前的最后一帧，下次显示时先露出这张旧胶囊（比如「聽」），
/// 页面随后换成新会话、胶囊从透明重新淡入，看起来就是闪一下。
/// 淡出期间若已开始新一次录音，[`dismiss`] 见会话未结束就不再隐藏。
pub(crate) fn hide(app: &AppHandle) {
    publish(app, |_| Some(idle_state()));
    hide_after_fade(app);
}

/// 已推待命态：等胶囊淡完隐藏窗口，期间有了新会话就不藏。
fn hide_after_fade(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(HIDE_AFTER_FADE).await;
        // 与收起命令一样在主线程上跑：判断、隐藏、复查之间不会插进窗口的显示
        let main = app.clone();
        let _ = app.run_on_main_thread(move || dismiss_when(&main, is_settled));
    });
}

/// 结果态停留到点后由页面发起的收起：只收已结束的会话。
/// 页面的计时器与新一次录音是并发的——收起请求晚到时，新会话的悬浮窗不能被一起藏掉。
pub(crate) fn dismiss(app: &AppHandle) {
    dismiss_when(app, |last| is_settled(last) || phase_of(last) == "summon");
}

fn dismiss_when(app: &AppHandle, allowed: impl FnOnce(Option<&Value>) -> bool) {
    if !publish(app, |last| allowed(last).then(idle_state)) {
        return;
    }
    let Some(window) = app.get_webview_window(LABEL) else { return };
    let _ = window.hide();
    // 隐藏途中新会话已经写入状态（它若在隐藏之前查过可见性就不会再 show）：恢复显示并补推最新状态。
    // 与 update 同序：先显示、再推给页面，免得页面在隐藏期间提前重建胶囊、显示时闪一帧
    if !is_settled(Some(&last_state())) {
        place(&window);
        let _ = window.show();
        shown_signal().notify_one();
        publish(app, |last| last.cloned());
    } else {
        STAY.store(false, Ordering::SeqCst);
        if let Ok(mut anchor) = ANCHOR.lock() {
            *anchor = None;
        }
    }
}

/// 这次按键没生效（收尾中 / 单段优化中按了录音键）：让印章摇一下，免得用户以为热键坏了。
/// 胶囊已收起（或正在淡出）时不必提示。
pub(crate) fn nudge(app: &AppHandle) {
    if !is_settled(Some(&last_state())) {
        let _ = app.emit_to(LABEL, "floating:nudge", ());
    }
}

pub(crate) fn last_state() -> Value {
    LAST_STATE.lock().ok().and_then(|s| s.clone()).unwrap_or_else(idle_state)
}

/// 录音 Actor 状态 → 悬浮窗状态（悬浮窗页面的相位词表：recording/transcribing/optimizing/complete/error）。
///
/// optimizing：载荷里的是转写原文，放进 `draft`，整个「轉」阶段照常显示；
/// 优化稿不回填悬浮窗（停留很短，一闪而过反而突兀），优化增量也不再推过来。
///
/// complete 带 `ok`：有结果且优化、输出都没出错才算「成」，否则「敗」并把原因放进 text。
/// 没说话 / 误触（载荷带 `silent`）不算失败，取消优化也不算完成：返回 None，由调用方直接收起悬浮窗。
pub(crate) fn from_recording_state(payload: &Value) -> Option<(Value, bool)> {
    let mode = payload["mode"].as_str().unwrap_or("single");
    let message = payload["message"].as_str().unwrap_or("");
    let state = |phase: &str, text: &str| json!({ "phase": phase, "mode": mode, "text": text, "duration": 0 });
    match payload["phase"].as_str()? {
        "connecting" | "recording" => Some((state("recording", ""), true)),
        "finalizing" => Some((state("transcribing", ""), true)),
        "optimizing" => {
            let mut optimizing = state("optimizing", "");
            optimizing["draft"] = json!(payload["text"].as_str().unwrap_or(""));
            Some((optimizing, true))
        }
        "completed" if payload["silent"].as_bool() == Some(true) => None,
        // 用户点 ✕ 取消了优化：和取消录音一样直接收起，不报「成」（这次并没有把结果交出去）
        "completed" if payload["optimization_cancelled"].as_bool() == Some(true) => None,
        "completed" => {
            let text = payload["text"].as_str().unwrap_or("");
            let problem = ["optimize_error", "copy_error"]
                .iter()
                .find_map(|key| payload[*key].as_str().filter(|e| !e.is_empty()));
            let ok = !text.is_empty() && problem.is_none() && payload["degraded"].as_bool() != Some(true);
            let shown = if ok { text } else { problem.unwrap_or(message) };
            let mut complete = state("complete", shown);
            complete["ok"] = json!(ok);
            Some((complete, true))
        }
        "error" => Some((state("error", message), true)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{anchored_origin, carry_live_text, from_recording_state, hits, is_settled};
    use serde_json::json;

    #[test]
    fn 建连成功补发的录音中_沿用已出的字() {
        let last = json!({ "phase": "recording", "mode": "streaming", "text": "你好世界", "pending": 2 });
        let connected = json!({ "phase": "recording", "mode": "streaming", "text": "" });
        let next = carry_live_text(connected, Some(&last));
        assert_eq!(next["text"], "你好世界");
        assert_eq!(next["pending"], 2);

        // 新会话的起点（上一次是成 / 敗 / 待命）不沿用
        let done = json!({ "phase": "complete", "mode": "streaming", "text": "上一段" });
        let fresh = carry_live_text(json!({ "phase": "recording", "mode": "streaming", "text": "" }), Some(&done));
        assert_eq!(fresh["text"], "");

        // 带字的中间结果照常覆盖
        let partial =
            carry_live_text(json!({ "phase": "recording", "mode": "streaming", "text": "你好" }), Some(&last));
        assert_eq!(partial["text"], "你好");
    }

    #[test]
    fn 预设名_不再随录音状态带出() {
        let (state, _) =
            from_recording_state(&json!({ "phase": "recording", "mode": "streaming", "preset": "程序员模式" }))
                .unwrap();
        assert!(state.get("preset").is_none());
        let (optimizing, _) =
            from_recording_state(&json!({ "phase": "optimizing", "text": "原文", "preset": "会议记录" })).unwrap();
        assert!(optimizing.get("preset").is_none());
        // 切换预设的提示与成 / 敗一样算已结束，页面计时到了可以收起
        assert!(is_settled(Some(&json!({ "phase": "notice", "text": "程序员模式" }))));
    }

    #[test]
    fn 点击穿透_胶囊区域含边缘余量() {
        let rect = [193.0, 18.0, 54.0, 54.0];
        assert!(hits(rect, 220.0, 45.0));
        assert!(hits(rect, 190.0, 16.0), "贴边余量内");
        assert!(!hits(rect, 100.0, 45.0), "左侧透明区");
        assert!(!hits(rect, 220.0, 80.0), "胶囊下方阴影区");
    }

    #[test]
    fn 摇动唤出_印章正中落在摇动处_录音时收进屏幕() {
        // 窗口 360×64，印章中心在 (180, 35)
        assert_eq!(anchored_origin((600.0, 400.0), 1.0, None), (420.0, 365.0));
        assert_eq!(anchored_origin((1200.0, 800.0), 2.0, None), (840.0, 730.0), "Windows 200% 缩放按物理像素");
        let area = [0.0, 30.0, 1440.0, 870.0];
        assert_eq!(anchored_origin((600.0, 400.0), 1.0, Some(area)), (420.0, 365.0), "放得下就不动");
        assert_eq!(anchored_origin((20.0, 40.0), 1.0, Some(area)), (0.0, 30.0));
        assert_eq!(anchored_origin((1435.0, 898.0), 1.0, Some(area)), (1080.0, 836.0));
    }

    #[test]
    fn 只有已结束的会话允许自行收起() {
        assert!(is_settled(None));
        for phase in ["idle", "complete", "error"] {
            assert!(is_settled(Some(&json!({ "phase": phase }))), "{phase}");
        }
        for phase in ["recording", "transcribing", "optimizing", "summon"] {
            assert!(!is_settled(Some(&json!({ "phase": phase }))), "{phase}");
        }
    }

    fn complete(payload: serde_json::Value) -> serde_json::Value {
        from_recording_state(&payload).expect("completed 应映射").0
    }

    #[test]
    fn 完成态_有结果且无错为成_否则敗并带原因() {
        let ok = complete(
            json!({ "phase": "completed", "mode": "streaming", "text": "优化文", "message": "录音已完成，已优化" }),
        );
        assert_eq!(ok["phase"], "complete");
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["text"], "优化文");

        let partial = complete(json!({
            "phase":"completed", "text":"半截", "degraded":true, "message":"豆包语音识别不完整"
        }));
        assert_eq!(partial["ok"], false);
        assert_eq!(partial["text"], "豆包语音识别不完整");

        let empty = complete(json!({ "phase": "completed", "text": "", "message": "没有识别到语音内容" }));
        assert_eq!(empty["ok"], false);
        assert_eq!(empty["text"], "没有识别到语音内容");

        let optimize = complete(
            json!({ "phase": "completed", "text": "原文", "optimize_error": "鉴权失败", "message": "优化失败" }),
        );
        assert_eq!(optimize["ok"], false);
        assert_eq!(optimize["text"], "鉴权失败");

        let output = complete(
            json!({ "phase": "completed", "text": "原文", "copy_error": "自动输入需要「辅助功能」权限", "optimize_error": null }),
        );
        assert_eq!(output["ok"], false);
        assert_eq!(output["text"], "自动输入需要「辅助功能」权限");
    }

    #[test]
    fn 进入优化_原文作为草稿_不当成优化结果() {
        let (state, show) =
            from_recording_state(&json!({ "phase": "optimizing", "mode": "streaming", "text": "原文" })).unwrap();
        assert!(show);
        assert_eq!(state["phase"], "optimizing");
        assert_eq!(state["text"], "");
        assert_eq!(state["draft"], "原文");
    }

    #[test]
    fn 取消与没说话都不映射_由调用方隐藏悬浮窗() {
        assert!(from_recording_state(&json!({ "phase": "cancelled" })).is_none());
        let cancelled_optimize = json!({ "phase": "completed", "text": "原文", "optimization_cancelled": true, "message": "已取消优化，保留原始文本" });
        assert!(from_recording_state(&cancelled_optimize).is_none());
        assert!(from_recording_state(
            &json!({ "phase": "completed", "text": "", "message": "没有检测到说话", "silent": true })
        )
        .is_none());
        assert!(from_recording_state(
            &json!({ "phase": "completed", "text": "", "message": "录音时间过短", "silent": true })
        )
        .is_none());
    }
}

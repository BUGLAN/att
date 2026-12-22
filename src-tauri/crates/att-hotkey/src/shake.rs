//! 左右摇动鼠标的检测：设置里开启后，摇一摇就在摇动处唤出录音图标。
//!
//! 判据与 PowerToys「查找我的鼠标」、KDE「摇动光标」相同：一小段时间内光标走过的路程，
//! 除以这段轨迹包围盒的对角线——直着移动约等于 1，来回一趟约等于 2，来回越多越大。另要求以左右为主。
//! 时间窗口和最短路程跟着阈值（来回数）等比变化：阈值越低需要摇得越少，快慢要求不变。
//!
//! 光标从哪来：
//! - macOS：只读的鼠标事件监听（只在开启时存在），系统有移动才回调，平时零开销；
//! - Windows：开启时定时读光标位置，静止时放慢。不用 WH_MOUSE_LL：那个钩子串在系统的鼠标输入路径上，
//!   本进程一卡，整个系统的光标跟着卡。
//!
//! 其他平台没有监听实现，判定逻辑只在单元测试里用到。
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 每个来回最多用这么久：慢慢挪过去再挪回来不算摇。
const TIME_PER_ROUND: Duration = Duration::from_millis(700);
/// 每个来回至少走这么远（逻辑像素）：手抖、小范围微调不算。
const PATH_PER_ROUND: f64 = 350.0;
/// 左右幅度至少是上下幅度的几倍才算「左右摇」。
const HORIZONTAL_RATIO: f64 = 1.5;
/// 读一次设置的间隔：开关与阈值改了以后最多这么久生效。
const SETTINGS_INTERVAL: Duration = Duration::from_secs(1);

/// 轨迹判定（纯逻辑，时间与坐标由调用方给）。
#[derive(Default)]
struct ShakeDetector {
    trail: VecDeque<(Instant, f64, f64)>,
}

impl ShakeDetector {
    /// 按下鼠标键：在点击或拖拽，之前的轨迹作废。
    fn clear(&mut self) {
        self.trail.clear();
    }

    /// 光标移到 `(x, y)`；`scale` 是一个逻辑像素对应几个坐标单位。摇够了返回轨迹中心并重新计。
    fn moved(&mut self, at: Instant, x: f64, y: f64, rounds: f64, scale: f64) -> Option<(f64, f64)> {
        self.trail.push_back((at, x, y));
        let window = TIME_PER_ROUND.mul_f64(rounds);
        while self.trail.front().is_some_and(|(then, ..)| at.duration_since(*then) > window) {
            self.trail.pop_front();
        }
        let mut path = 0.0;
        let (mut left, mut right, mut top, mut bottom) = (x, x, y, y);
        for (from, to) in self.trail.iter().zip(self.trail.iter().skip(1)) {
            path += (to.1 - from.1).hypot(to.2 - from.2);
        }
        for (_, x, y) in &self.trail {
            (left, right) = (left.min(*x), right.max(*x));
            (top, bottom) = (top.min(*y), bottom.max(*y));
        }
        let (width, height) = (right - left, bottom - top);
        let shaken = path >= PATH_PER_ROUND * rounds * scale
            && width > height * HORIZONTAL_RATIO
            && path / width.hypot(height) > 2.0 * rounds;
        shaken.then(|| {
            self.clear();
            ((left + right) / 2.0, (top + bottom) / 2.0)
        })
    }
}

/// 监听到的鼠标动作；坐标是全局坐标（macOS 为点，Windows 为物理像素）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MouseAction {
    /// 摇够了：摇动的中心
    Shake(f64, f64),
    /// 按下左键或右键（点别处时收起唤出的图标用）
    Press(f64, f64),
}

/// 在后台线程上监听鼠标。`rounds` 返回当前阈值（来回数），`None` = 功能关闭；
/// `on_action` 在监听线程上调用，不要阻塞。
pub fn watch(
    rounds: impl Fn() -> Option<f64> + Send + 'static,
    on_action: impl Fn(MouseAction) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new().name("att-shake".into()).spawn(move || platform::run(rounds, on_action)).map(|_| ())
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{MouseAction, ShakeDetector, SETTINGS_INTERVAL};
    use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop};
    use core_graphics::event::{
        CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType, CallbackResult,
    };
    use std::cell::{Cell, RefCell};
    use std::time::Instant;

    pub fn run(rounds: impl Fn() -> Option<f64>, on_action: impl Fn(MouseAction)) {
        let mut reported = false;
        loop {
            let Some(initial) = rounds() else {
                std::thread::sleep(SETTINGS_INTERVAL);
                continue;
            };
            let threshold = Cell::new(initial);
            let detector = RefCell::new(ShakeDetector::default());
            // 系统会停用回调超时的监听：退出这一轮重建，否则摇动从此没反应
            let disabled = Cell::new(false);
            // 按住键移动时系统发的是「拖拽」事件，不会进 MouseMoved；按下会作废之前的轨迹
            let events = vec![CGEventType::MouseMoved, CGEventType::LeftMouseDown, CGEventType::RightMouseDown];
            let listened = CGEventTap::with_enabled(
                CGEventTapLocation::Session,
                CGEventTapPlacement::TailAppendEventTap,
                CGEventTapOptions::ListenOnly,
                events,
                |_, event_type, event| {
                    match event_type {
                        CGEventType::MouseMoved => {
                            let point = event.location();
                            let shaken =
                                detector.borrow_mut().moved(Instant::now(), point.x, point.y, threshold.get(), 1.0);
                            if let Some((x, y)) = shaken {
                                on_action(MouseAction::Shake(x, y));
                            }
                        }
                        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => disabled.set(true),
                        _ => {
                            detector.borrow_mut().clear();
                            let point = event.location();
                            on_action(MouseAction::Press(point.x, point.y));
                        }
                    }
                    CallbackResult::Keep
                },
                || {
                    tracing::info!("摇动鼠标唤出录音：已开启");
                    while let Some(current) = rounds().filter(|_| !disabled.get()) {
                        threshold.set(current);
                        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, SETTINGS_INTERVAL, false);
                    }
                    tracing::info!(
                        "摇动鼠标唤出录音：{}",
                        if disabled.get() { "监听被系统停用，重建" } else { "已关闭" }
                    );
                },
            );
            if listened.is_err() {
                if !std::mem::replace(&mut reported, true) {
                    tracing::warn!("鼠标移动监听创建失败，摇动唤出录音不可用（检查「输入监控」权限）");
                }
                std::thread::sleep(SETTINGS_INTERVAL);
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{MouseAction, ShakeDetector, SETTINGS_INTERVAL};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    /// 光标在动时的读取间隔；停下来超过 [`SETTLED`] 后放慢到 [`IDLE_INTERVAL`]
    const ACTIVE_INTERVAL: Duration = Duration::from_millis(10);
    const IDLE_INTERVAL: Duration = Duration::from_millis(60);
    const SETTLED: Duration = Duration::from_millis(400);
    /// 摇出图标后一直快读这么久（盖过图标最长的停留时间 30 秒）：点别处要马上收起
    const AWAIT_PRESS: Duration = Duration::from_secs(35);

    fn cursor() -> Option<(i32, i32)> {
        let mut point = POINT { x: 0, y: 0 };
        (unsafe { GetCursorPos(&mut point) } != 0).then_some((point.x, point.y))
    }

    /// 左键或右键正按着，或上次读取之后按过（最低位）：静止时读得慢，快速点一下可能两次读取之间就松开了。
    fn pressed() -> [bool; 2] {
        [VK_LBUTTON, VK_RBUTTON].map(|vk| unsafe { GetAsyncKeyState(i32::from(vk)) } != 0)
    }

    pub fn run(rounds: impl Fn() -> Option<f64>, on_action: impl Fn(MouseAction)) {
        loop {
            let Some(mut threshold) = rounds() else {
                std::thread::sleep(SETTINGS_INTERVAL);
                continue;
            };
            tracing::info!("摇动鼠标唤出录音：已开启");
            let scale = f64::from(unsafe { GetDpiForSystem() }) / 96.0;
            let mut detector = ShakeDetector::default();
            let mut last = cursor();
            let mut was_pressed = pressed();
            let mut moved_at = Instant::now();
            let mut checked_at = Instant::now();
            let mut shaken_at: Option<Instant> = None;
            loop {
                if checked_at.elapsed() >= SETTINGS_INTERVAL {
                    checked_at = Instant::now();
                    match rounds() {
                        Some(current) => threshold = current,
                        None => break,
                    }
                }
                let now = cursor();
                let [left, right] = pressed();
                let [was_left, was_right] = std::mem::replace(&mut was_pressed, [left, right]);
                if left || right {
                    detector.clear();
                    if let Some((x, y)) = now.filter(|_| (left && !was_left) || (right && !was_right)) {
                        on_action(MouseAction::Press(f64::from(x), f64::from(y)));
                    }
                } else if let Some((x, y)) = now.filter(|_| now != last) {
                    moved_at = Instant::now();
                    if let Some((x, y)) = detector.moved(moved_at, f64::from(x), f64::from(y), threshold, scale) {
                        shaken_at = Some(Instant::now());
                        on_action(MouseAction::Shake(x, y));
                    }
                }
                last = now;
                let fast = moved_at.elapsed() < SETTLED || shaken_at.is_some_and(|at| at.elapsed() < AWAIT_PRESS);
                std::thread::sleep(if fast { ACTIVE_INTERVAL } else { IDLE_INTERVAL });
            }
            tracing::info!("摇动鼠标唤出录音：已关闭");
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub fn run(_: impl Fn() -> Option<f64>, _: impl Fn(super::MouseAction)) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 从 (500, 400) 起依次移到各个横坐标，每段用 `leg` 毫秒、每 10ms 一个点；返回第几段触发与中心。
    fn drive(stops: &[f64], leg: u64, drift: f64, rounds: f64) -> Option<(usize, (f64, f64))> {
        let mut detector = ShakeDetector::default();
        let start = Instant::now();
        let (mut at, mut from, mut y) = (0u64, 500.0, 400.0);
        for (index, to) in stops.iter().enumerate() {
            let steps = leg / 10;
            for step in 1..=steps {
                at += 10;
                y += drift / steps as f64;
                let x = from + (to - from) * step as f64 / steps as f64;
                if let Some(center) = detector.moved(start + Duration::from_millis(at), x, y, rounds, 1.0) {
                    return Some((index + 1, center));
                }
            }
            from = *to;
        }
        None
    }

    const SHAKE: [f64; 8] = [700.0, 500.0, 700.0, 500.0, 700.0, 500.0, 700.0, 500.0];

    #[test]
    fn 左右来回_摇够阈值就触发_中心在轨迹正中() {
        let (leg, center) = drive(&SHAKE, 150, 0.0, 1.0).expect("应触发");
        assert_eq!(leg, 3, "一个来回之后再一动就触发");
        assert!((center.0 - 600.0).abs() < 1.0 && (center.1 - 400.0).abs() < 1.0, "{center:?}");
        assert_eq!(drive(&SHAKE, 150, 0.0, 2.0).expect("应触发").0, 5, "阈值翻倍，要摇的也翻倍");
    }

    #[test]
    fn 日常移动不触发() {
        assert_eq!(drive(&[1400.0], 300, 0.0, 1.0), None, "一路甩过去");
        assert_eq!(drive(&[900.0, 520.0], 200, 0.0, 1.0), None, "过去又回来，只有一趟");
        assert_eq!(drive(&SHAKE, 600, 0.0, 1.0), None, "慢慢来回挪");
        assert_eq!(drive(&[540.0, 500.0, 540.0, 500.0, 540.0], 100, 0.0, 1.0), None, "小范围抖动");
        assert_eq!(drive(&SHAKE, 150, 200.0, 1.0), None, "以上下为主，不算左右摇");
    }

    #[test]
    fn 按下鼠标键_之前的轨迹作废() {
        let mut detector = ShakeDetector::default();
        let start = Instant::now();
        for (step, x) in [0.0, 200.0, 0.0].into_iter().enumerate() {
            assert_eq!(detector.moved(start + Duration::from_millis(step as u64 * 100), x, 0.0, 1.0, 1.0), None);
        }
        detector.clear();
        assert_eq!(detector.moved(start + Duration::from_millis(300), 200.0, 0.0, 1.0, 1.0), None);
    }

    #[test]
    fn 高分屏按缩放放大最短路程() {
        let mut detector = ShakeDetector::default();
        let start = Instant::now();
        // 物理像素走了 450：100% 缩放够一个来回（350），200% 缩放只相当于 225，不够
        let points = [0.0, 150.0, 0.0, 150.0];
        let fired = |detector: &mut ShakeDetector, scale: f64| {
            points.iter().enumerate().any(|(step, x)| {
                detector.moved(start + Duration::from_millis(step as u64 * 100), *x, 0.0, 1.0, scale).is_some()
            })
        };
        assert!(fired(&mut detector, 1.0));
        detector.clear();
        assert!(!fired(&mut detector, 2.0));
    }
}

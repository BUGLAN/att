//! 鼠标选择手势：哪些操作可能选中了文字，以及应用不给坐标时按手势估计选区位置。

use crate::geometry::{Area, Rect};
use std::cell::Cell;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    pub(super) fn window(_: (f64, f64)) -> Option<super::Window> {
        None
    }
}

/// 按下到松开移动超过这么远（逻辑像素）算拖选。
const DRAG_DISTANCE: f64 = 4.0;
/// 估计选区时一行文字的半高（逻辑像素）。
const HALF_LINE: f64 = 14.0;

/// 一次按下到松开；坐标是全局坐标。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gesture {
    pub from: (f64, f64),
    pub to: (f64, f64),
    /// 连击次数：1 单击、2 双击选词、3 三击选段
    pub clicks: u32,
    /// 按着 Shift 点击会扩展选区
    pub shift: bool,
}

impl Gesture {
    /// 可能选中了文字：拖选、双击、三击、Shift 点击。`unit` 是一个逻辑像素对应几个坐标单位。
    pub fn may_select(&self, unit: f64) -> bool {
        self.clicks >= 2 || self.shift || self.distance() >= DRAG_DISTANCE * unit
    }

    fn distance(&self) -> f64 {
        (self.to.0 - self.from.0).hypot(self.to.1 - self.from.1)
    }

    /// 与估计选区使用相同的跨行阈值，避免同行拖选时轻微抖动让图标跳到上方。
    pub fn dragged_up(&self, unit: f64) -> bool {
        self.from.1 - self.to.1 >= HALF_LINE * unit
    }

    /// 按起止点估计选区：起止点就是选区两端，末尾取靠下的那一端（同一行取靠右的）。
    pub fn area(&self, unit: f64) -> Area {
        let half = HALF_LINE * unit;
        let (from, to) = (self.from, self.to);
        let one_line = (from.1 - to.1).abs() < half;
        let end = match (one_line, from.1 > to.1) {
            (true, _) => (from.0.max(to.0), (from.1 + to.1) / 2.0),
            (false, true) => from,
            (false, false) => to,
        };
        let (left, right) = (from.0.min(to.0), from.0.max(to.0));
        let (top, bottom) = (from.1.min(to.1) - half, from.1.max(to.1) + half);
        Area {
            bounds: Rect::new(left, top, right - left, bottom - top),
            end: Rect::new(end.0, end.1 - half, 0.0, half * 2.0),
        }
    }
}

/// 窗口和客户区都用屏幕坐标。只保留标识和几何信息，不读内容。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Window {
    id: usize,
    frame: Rect,
    client: Rect,
    text_cursor: bool,
}

#[cfg(windows)]
pub(crate) use platform::interrupted;

#[cfg(target_os = "macos")]
pub(crate) use platform::set_window;

/// 按下时的环境，仅用于评估是否值得展示候选图标，不能据此模拟复制。
#[derive(Clone, Debug)]
pub struct Start {
    at: Instant,
    point: (f64, f64),
    window: Option<Window>,
    release: Arc<OnceLock<(Gesture, Duration)>>,
}

thread_local! {
    // 每个监听线程只有一次在途的按下。松开时先封存时长，再开始异步原生探测。
    static PENDING: Cell<Option<Start>> = const { Cell::new(None) };
}

pub(crate) fn cancel() {
    PENDING.set(None);
}

pub(crate) fn release(gesture: Gesture) {
    if let Some(start) = PENDING.take() {
        let _ = start.release.set((gesture, start.at.elapsed()));
    }
}

impl Start {
    /// 在 pointer::watch 的 Down 回调中同步调用。只查系统窗口元数据。
    pub fn capture(point: (f64, f64)) -> Self {
        let start = Self { at: Instant::now(), point, window: platform::window(point), release: Arc::default() };
        PENDING.set(Some(start.clone()));
        start
    }

    /// 在对应的 Up 之后调用。调用方应先排除敏感区域和已知的非文字对象。
    pub fn assess(&self, gesture: &Gesture, unit: f64, text_hint: bool) -> bool {
        self.assessment(gesture, unit, text_hint).is_ok()
    }

    /// 与 assess 使用同一份判定。拒绝原因只描述手势特征，不包含屏幕坐标。
    pub fn assessment(&self, gesture: &Gesture, unit: f64, text_hint: bool) -> Result<(), &'static str> {
        let Some(&(released, held)) = self.release.get() else { return Err("按下后被中断或没有松开记录") };
        if released != *gesture || gesture.from != self.point {
            return Err("按下和松开不匹配");
        }
        let before = self.window.ok_or("起点窗口或光标不支持候选")?;
        let after = platform::window(gesture.to).ok_or("终点窗口或光标不支持候选")?;
        before.assessment(&after, gesture, unit, held, text_hint)
    }
}

impl Window {
    #[cfg(test)]
    fn accepts(&self, end: &Self, gesture: &Gesture, unit: f64, held: Duration, text_hint: bool) -> bool {
        self.assessment(end, gesture, unit, held, text_hint).is_ok()
    }

    fn assessment(
        &self,
        end: &Self,
        gesture: &Gesture,
        unit: f64,
        held: Duration,
        text_hint: bool,
    ) -> Result<(), &'static str> {
        if self.id != end.id {
            return Err("跨窗口");
        }
        if self.frame != end.frame || self.client != end.client {
            return Err("窗口位置或尺寸变化");
        }
        if !unit.is_finite() || unit <= 0.0 || !gesture.may_select(unit) {
            return Err("缩放或手势不符合条件");
        }
        // 自绘滚动条、窗口边缘：即使系统报告在客户区，也不猜测这里有文字。
        let text = text_hint || self.text_cursor;
        // 自绘标题栏可能与窗口上沿齐平。
        let top = if text { self.client.y } else { self.client.y.max(self.frame.y + 24.0 * unit) };
        let inside = |(x, y): (f64, f64)| {
            x >= self.client.x + 5.0 * unit
                && x < self.client.right() - 14.0 * unit
                && y >= top + 5.0 * unit
                && y < self.client.bottom() - 14.0 * unit
        };
        if !inside(gesture.from) || !inside(gesture.to) {
            return Err("位于标题栏或窗口边缘");
        }
        let distance = gesture.distance() / unit;
        if distance < DRAG_DISTANCE {
            // 单独的 Shift 点击也常用于多选文件，需要额外的文字信号。
            if held > Duration::from_millis(550) {
                return Err("连击或扩选按住过久");
            }
            return (if gesture.shift { text } else { matches!(gesture.clicks, 2 | 3) })
                .then_some(())
                .ok_or("缺少文本或连击依据");
        }

        let dx = (gesture.from.0 - gesture.to.0).abs() / unit;
        let dy = (gesture.from.1 - gesture.to.1).abs() / unit;
        if text {
            // 有文字依据才接受跨行拖选；仅竖向移动的动作仍很像拖滑块。
            if held > Duration::from_secs(6) {
                return Err("文本拖选超过6秒");
            }
            if distance < 7.0 {
                return Err("文本拖选不足7px");
            }
            return (self.text_cursor || dx >= 5.0_f64.max(dy * 0.2)).then_some(()).ok_or("疑似竖向拖动");
        }
        if gesture.shift {
            return Err("自绘控件扩选缺少文本依据");
        }
        if !(Duration::from_millis(70)..=Duration::from_secs(3)).contains(&held) {
            return Err("自绘拖选时长不在70至3000ms");
        }
        if dx < 24.0 {
            return Err("自绘横向不足24px");
        }
        if dy > HALF_LINE {
            return Err("自绘纵向超过半行");
        }
        (dx >= dy * 3.0).then_some(()).ok_or("自绘拖选角度过大")
    }
}

/// 只知道光标位置时的选区估计。
pub fn area_at(point: (f64, f64), unit: f64) -> Area {
    Gesture { from: point, to: point, clicks: 1, shift: false }.area(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gesture(from: (f64, f64), to: (f64, f64), clicks: u32) -> Gesture {
        Gesture { from, to, clicks, shift: false }
    }

    fn window() -> Window {
        Window {
            id: 1,
            frame: Rect::new(0.0, 0.0, 600.0, 400.0),
            client: Rect::new(0.0, 30.0, 600.0, 370.0),
            text_cursor: false,
        }
    }

    const NORMAL: Duration = Duration::from_millis(160);

    #[test]
    fn 自绘表面只接受短连击或明确横向拖选() {
        let w = window();
        let from = (120.0, 100.0);
        for clicks in 1..=4 {
            let g = gesture(from, (122.0, 101.0), clicks);
            assert_eq!(w.accepts(&w, &g, 1.0, NORMAL, false), matches!(clicks, 2 | 3));
            assert!(!w.accepts(&w, &g, 1.0, Duration::from_secs(1), false));
        }
        let drag = |x, y| gesture(from, (x, y), 1);
        for g in [drag(180.0, 104.0), drag(60.0, 102.0)] {
            assert!(w.accepts(&w, &g, 2.0, NORMAL, false));
            assert!(!w.accepts(&w, &g, 1.0, Duration::from_millis(40), false));
            assert!(!w.accepts(&w, &g, 1.0, Duration::from_secs(4), false));
        }
        assert!(w.accepts(&w, &drag(150.0, 100.0), 1.0, NORMAL, false));
        assert!(!w.accepts(&w, &drag(150.0, 100.0), 2.0, NORMAL, false));
        for g in [drag(129.0, 100.0), drag(120.0, 150.0), drag(180.0, 160.0), drag(150.0, 113.0)] {
            assert!(!w.accepts(&w, &g, 1.0, NORMAL, false));
        }
    }

    #[test]
    fn 扩选和跨行拖选需要文字依据() {
        let w = window();
        let beam = Window { text_cursor: true, ..w };
        let from = (100.0, 100.0);
        let shift = Gesture { shift: true, ..gesture(from, from, 1) };
        for g in [shift, gesture(from, (160.0, 250.0), 1)] {
            assert!(!w.accepts(&w, &g, 1.0, NORMAL, false));
            assert!(w.accepts(&w, &g, 1.0, NORMAL, true));
            assert!(beam.accepts(&w, &g, 1.0, NORMAL, false));
        }
        assert!(!w.accepts(&w, &gesture(from, (111.0, 250.0), 1), 1.0, NORMAL, true));
    }

    #[test]
    fn 换窗口移动缩放或拖滚动条时即使有文字提示也不猜测() {
        let w = window();
        let g = gesture((100.0, 100.0), (240.0, 100.0), 1);
        for after in [
            Window { id: 2, ..w },
            Window { frame: Rect { x: 90.0, ..w.frame }, ..w },
            Window { frame: Rect { height: 420.0, ..w.frame }, ..w },
            Window { client: Rect { width: 590.0, ..w.client }, ..w },
        ] {
            assert!(!w.accepts(&after, &g, 1.0, NORMAL, true));
        }
        let borderless = Window { client: w.frame, ..w };
        let title = gesture((80.0, 14.0), (80.0, 14.0), 2);
        assert!(!borderless.accepts(&borderless, &title, 1.0, NORMAL, false));
        for point in [(180.0, 24.0), (595.0, 100.0), (300.0, 390.0)] {
            assert!(!w.accepts(&w, &gesture(point, g.to, 1), 1.0, NORMAL, true));
            assert!(!w.accepts(&w, &gesture(g.from, point, 1), 1.0, NORMAL, true));
        }
    }

    #[test]
    fn 中途取消不封存松开事件_后续操作互不影响() {
        let g = gesture((100.0, 100.0), (240.0, 100.0), 1);
        let start = || {
            let s = Start { at: Instant::now(), point: g.from, window: Some(window()), release: Arc::default() };
            PENDING.set(Some(s.clone()));
            s
        };
        let first = start();
        cancel();
        release(g);
        assert!(!first.assess(&g, 1.0, true));
        let second = start();
        release(g);
        assert_eq!(second.release.get().unwrap().0, g);
        assert!(!second.assess(&Gesture { shift: true, ..g }, 1.0, true));
        assert!(first.release.get().is_none());
    }

    #[test]
    fn 拖选双击三击可能选中文字_单击不算() {
        assert!(gesture((10.0, 10.0), (60.0, 10.0), 1).may_select(1.0));
        assert!(gesture((10.0, 10.0), (10.0, 10.0), 2).may_select(1.0));
        assert!(gesture((10.0, 10.0), (10.0, 10.0), 3).may_select(1.0));
        assert!(!gesture((10.0, 10.0), (12.0, 11.0), 1).may_select(1.0), "点一下手抖");
        assert!(!gesture((10.0, 10.0), (16.0, 10.0), 1).may_select(2.0), "200% 缩放按物理像素放大");
        assert!(Gesture { shift: true, ..gesture((10.0, 10.0), (10.0, 10.0), 1) }.may_select(1.0));
    }

    #[test]
    fn 估计选区_反向拖选末尾仍在下方那一端() {
        let down = gesture((300.0, 100.0), (120.0, 180.0), 1).area(1.0);
        let up = gesture((120.0, 180.0), (300.0, 100.0), 1).area(1.0);
        assert_eq!(down, up);
        assert_eq!((down.end.right(), down.end.bottom()), (120.0, 194.0));
        assert_eq!((down.bounds.y, down.bounds.bottom()), (86.0, 194.0));
    }

    #[test]
    fn 估计选区_同一行末尾取靠右的() {
        let area = gesture((300.0, 100.0), (120.0, 103.0), 1).area(1.0);
        assert_eq!(area.end.right(), 300.0);
        assert_eq!(area_at((50.0, 60.0), 2.0).end.bottom(), 88.0);
    }
}

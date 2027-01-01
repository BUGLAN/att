//! 选区来源与使用时的核验。被动事件不能授权复制按键，手动续接只接受本次新复制。
use super::{
    assistant, clipboard_owner, estimate, icon, is_excluded, observed,
    policy::{self, Policy, Report, Success},
    Captured, Refusal, CHECK,
};
use crate::desktop::{self, FocusTarget};
use att_hotkey::listener::{self, key_generation};
use att_selection::{Area, CopyRoute, Hint, Probe, Reading};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};
use tauri::AppHandle;

const WAIT: Duration = Duration::from_secs(8);
const LINK_WINDOW: Duration = Duration::from_millis(1200);
static WAITING: AtomicBool = AtomicBool::new(false);
static COPY_KEY: Mutex<Option<(u64, observed::Mark)>> = Mutex::new(None);
static RECENT: Mutex<Option<(observed::Ticket, u64, Instant)>> = Mutex::new(None);

pub(super) fn start() {
    if let Err(error) = observed::start() {
        tracing::warn!("复制通知不可用：{error}");
    }
    listener::set_copy_observer(|generation| {
        if waiting() {
            if let Ok(mut key) = COPY_KEY.try_lock() {
                *key = Some((generation, observed::mark()));
            }
        }
    });
}

pub(super) fn waiting() -> bool {
    WAITING.load(Ordering::Acquire)
}
pub(super) fn forget() {
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).take();
}
pub(super) fn remember(ticket: observed::Ticket, keys: u64) {
    *RECENT.lock().unwrap_or_else(|e| e.into_inner()) = Some((ticket, keys, Instant::now()));
}

pub(super) fn can_retry(p: &Probe) -> bool {
    matches!(p.reading, Reading::Empty { .. } | Reading::Unsupported { .. })
        && matches!(p.hint, Hint::Unknown | Hint::Text)
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Native,
    Linked(observed::Ticket),
    Candidate(Option<observed::Mark>),
}

#[derive(Clone)]
pub(super) struct Offer {
    pub target: Captured,
    pub point: (f64, f64),
    pub source: Source,
    pub check: u64,
    pub keys: u64,
    pub policy: Policy,
    pub report: Report,
}

impl Offer {
    pub fn invalid_reason(&self, app: &AppHandle) -> Option<&'static str> {
        if self.check != CHECK.load(Ordering::SeqCst) {
            return Some("新手势或快捷键取代");
        }
        if self.keys != key_generation() {
            return Some("键盘活动");
        }
        if self.policy != Policy::load(app) {
            return Some("设置变化");
        }
        if self.target.focus.is_none() || desktop::foreground_target() != self.target.focus {
            return Some("焦点或窗口变化");
        }
        if crate::desktop::foreground_app().map(|a| a.pid) != self.target.pid {
            return Some("前台应用变化");
        }
        if is_excluded(app) {
            return Some("已排除应用");
        }
        match self.source {
            Source::Native => None,
            _ if self.report.started.elapsed() >= WAIT => Some("候选或复制凭据过期"),
            Source::Linked(ticket) if !observed::valid(ticket) => Some("剪贴板凭据失效"),
            _ => None,
        }
    }
}

pub(super) fn message(refusal: Refusal) -> String {
    match refusal {
        Refusal::NothingSelected => "请先选中文字".into(),
        Refusal::Protected => "不读取密码框等敏感区域".into(),
        Refusal::NoPermission => "需要辅助功能权限，请授权后重启落墨".into(),
        Refusal::Unsupported => "当前控件未提供可用的文字选区".into(),
        Refusal::Failed(reason) => reason,
        Refusal::Cancelled => "取词已取消".into(),
    }
}

fn guard(p: &Probe) -> Result<(), Refusal> {
    match p.reading {
        Reading::NoPermission => Err(Refusal::NoPermission),
        Reading::Protected => Err(Refusal::Protected),
        _ if p.hint == Hint::Sensitive => Err(Refusal::Protected),
        _ if p.hint == Hint::NonText => Err(Refusal::NothingSelected),
        _ => Ok(()),
    }
}

/// 记录一次主动请求的原窗口和输入代次，任何跨应用结果均失效。
struct Request<'a> {
    app: &'a AppHandle,
    focus: FocusTarget,
    pid: u32,
    point: Option<(f64, f64)>,
    policy: Policy,
    check: u64,
    keys: u64,
    from_icon: bool,
    report: Report,
}

impl Request<'_> {
    fn current(&self) -> bool {
        self.check == CHECK.load(Ordering::SeqCst)
            && desktop::foreground_target() == Some(self.focus)
            && self.policy == Policy::load(self.app)
            && (!self.from_icon || !is_excluded(self.app))
    }
    fn verify(&self) -> Result<(), Refusal> {
        if self.current() && self.keys == key_generation() {
            Ok(())
        } else {
            Err(Refusal::Cancelled)
        }
    }
    fn finish(
        &mut self,
        text: String,
        area: Area,
        native: Option<Area>,
        method: Success,
        hint: Hint,
    ) -> Result<Captured, Refusal> {
        if text.contains('\0') {
            return Err(Refusal::Failed("选中文字含有无效字符，请重新选择".into()));
        }
        if text.trim().is_empty() {
            return Err(Refusal::NothingSelected);
        }
        self.verify()?;
        // 复制所得内容不能证明有可写选区；只有系统原生重读成功才可能授权自动替换。
        let edit = if method == Success::Native { att_selection::edit_target(&text) } else { None };
        self.verify()?;
        policy::learn(self.focus, hint, method);
        self.report.chars = Some(text.chars().count());
        self.report.record(
            match method {
                Success::Native => "原生选区",
                Success::AutoCopy => "关联复制",
                Success::Manual => "用户复制",
                Success::Simulated => "受控复制",
            },
            "取词成功",
        );
        Ok(Captured { text, focus: Some(self.focus), pid: Some(self.pid), edit, area, native })
    }

    fn resolve(&mut self, offer: Option<&Offer>, wait: bool) -> Result<Captured, Refusal> {
        self.verify()?;
        self.report.trace.note("主动复核开始");
        let p = att_selection::probe(self.point);
        self.report.probed(&p, self.policy);
        self.verify()?;
        guard(&p)?;
        let area =
            || offer.map(|o| o.target.area).unwrap_or_else(|| estimate(self.app, self.point.unwrap_or_default()));
        if let Reading::Selected { text, area: native, block } = p.reading {
            if let Some(o) = offer {
                if matches!(o.source, Source::Native) && o.target.text != text {
                    return Err(Refusal::Failed("选区已改变，请重新选择".into()));
                }
                // 迟到的原生响应可能属于原有焦点控件，不能用它替代其他位置的手势。
                if let Some(rect) = native {
                    if !super::near_selection(rect, o.point, super::unit_at(self.app, o.point))
                        && !matches!(o.source, Source::Native)
                    {
                        return Err(Refusal::Failed("选区位置已变化，请重新选择".into()));
                    }
                }
            }
            return self.finish(
                text,
                native.unwrap_or_else(|| super::cover_block(area(), block)),
                native,
                Success::Native,
                p.hint,
            );
        }
        if offer.is_some_and(|o| matches!(o.source, Source::Native)) {
            // 已经确认过的原生选区在复核时消失，不能借用旧文本或别的剪贴板内容。
            return Err(Refusal::Failed("选区已改变，请重新选择".into()));
        }
        let placement = area();
        if self.policy.detect {
            let ticket = match offer.map(|o| o.source) {
                Some(Source::Linked(t)) => Some(t),
                Some(Source::Candidate(Some(mark))) if self.report.started.elapsed() <= LINK_WINDOW => {
                    observed::changed(mark, self.pid)
                }
                None => RECENT
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .filter(|(t, k, at)| k.wrapping_add(1) == self.keys && at.elapsed() < WAIT && observed::valid(*t))
                    .map(|(t, _, _)| t),
                _ => None,
            };
            if let Some(ticket) = ticket {
                self.report.clipboard = "已核验选择期间的新复制";
                let text = observed::read(ticket).map_err(Refusal::Failed)?;
                return self.finish(text, placement, None, Success::AutoCopy, p.hint);
            }
        }
        let route = self.policy.route(&p);
        self.report.trace.event("兼容取词", format_args!("允许等待={wait} 复制途径={route:?}"));
        let manual_first = wait && policy::preference(self.focus, p.hint) == Some(Success::Manual);
        if route != CopyRoute::None && !manual_first {
            self.verify()?;
            match desktop::copy_selection_preserving(clipboard_owner(self.app), self.focus, route) {
                Ok(Some(text)) => return self.finish(text, placement, None, Success::Simulated, p.hint),
                Ok(None) => self.report.copy = "复制未返回文字",
                Err(reason) => {
                    self.report.copy = "受控复制失败";
                    if !wait {
                        return Err(Refusal::Failed(reason));
                    }
                    // 模拟复制失败后仅允许实际用户复制按键引起的新变化。
                    tracing::debug!("主动取词未取得文本，等待用户复制");
                }
            }
        } else if manual_first {
            self.report.copy = "近期使用手动复制";
        }
        let missing = matches!(p.reading, Reading::Unsupported { .. });
        if wait
            && self.policy.smart
            && (offer.is_some() || missing || route != CopyRoute::None || p.hint == Hint::Unknown)
        {
            self.verify()?;
            let text = self.await_copy()?;
            return self.finish(text, placement, None, Success::Manual, p.hint);
        }
        Err(if missing { Refusal::Unsupported } else { Refusal::NothingSelected })
    }

    fn await_copy(&mut self) -> Result<String, Refusal> {
        if self.pid == std::process::id() {
            return Err(Refusal::Unsupported);
        }
        observed::start().map_err(Refusal::Failed)?;
        if WAITING.swap(true, Ordering::AcqRel) {
            return Err(Refusal::Cancelled);
        }
        let _lease = Waiting;
        self.report.record("等待手动复制", "请使用原应用的复制操作");
        let notice = icon::waiting_notice(self.app).ok_or_else(|| Refusal::Failed("无法显示复制提示".into()))?;
        let started = Instant::now();
        let result = loop {
            if !self.current() {
                break Err(Refusal::Cancelled);
            }
            let key = key_generation();
            let mark = *COPY_KEY.lock().unwrap_or_else(|e| e.into_inner());
            // 只认主动按下复制组合之后的序号变化，忽略后台写入和先前模拟复制的迟到通知。
            let ticket = match wait_step(self.keys, key, mark.map(|v| v.0), started.elapsed()) {
                WaitStep::Listening => None,
                WaitStep::Read => mark.and_then(|(_, m)| observed::manual(m, self.pid)),
                WaitStep::Expired => {
                    self.report.trace.note("等待用户复制超时");
                    break Err(Refusal::Failed("等待复制超时，可在助手中手动添加文字".into()));
                }
                WaitStep::Cancel => {
                    // 按键代次先更新，钩子返回前稍后才有已确认的复制意图。
                    std::thread::sleep(Duration::from_millis(20));
                    let key_event = COPY_KEY.lock().unwrap_or_else(|e| e.into_inner()).map(|v| v.0);
                    if wait_step(self.keys, key_generation(), key_event, started.elapsed()) == WaitStep::Read {
                        continue;
                    }
                    break Err(Refusal::Cancelled);
                }
            };
            if let Some(t) = ticket {
                self.keys = key;
                break self.read_manual(t);
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        icon::end_notice(self.app, Some(notice));
        result
    }

    fn read_manual(&mut self, ticket: observed::Ticket) -> Result<String, Refusal> {
        self.verify()?;
        let probe = att_selection::probe(self.point);
        guard(&probe)?;
        self.verify()?;
        self.report.clipboard = "已确认本次复制";
        observed::read(ticket).map_err(Refusal::Failed)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WaitStep {
    Listening,
    Read,
    Expired,
    Cancel,
}

fn wait_step(before: u64, now: u64, physical_copy: Option<u64>, elapsed: Duration) -> WaitStep {
    if elapsed >= WAIT {
        return WaitStep::Expired;
    }
    if now == before {
        return WaitStep::Listening;
    }
    if now == before.wrapping_add(1) && physical_copy == Some(now) {
        return WaitStep::Read;
    }
    WaitStep::Cancel
}

struct Waiting;
impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING.store(false, Ordering::Release);
        COPY_KEY.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

pub(super) fn click(app: &AppHandle, offer: Offer, skill: &str) {
    if let Some(reason) = offer.invalid_reason(app) {
        offer.report.trace.event("点击取消", format_args!("原因={reason}"));
        return icon::notice(app, "选区已变化，请重新选择");
    }
    let (Some(focus), Some(pid)) = (offer.target.focus, offer.target.pid) else { return };
    let mut request = Request {
        app,
        focus,
        pid,
        point: Some(offer.point),
        policy: offer.policy,
        check: offer.check,
        keys: offer.keys,
        from_icon: true,
        report: offer.report.clone(),
    };
    match request.resolve(Some(&offer), true) {
        Ok(target) => {
            if let Err(reason) = assistant::open_skill(app, target, skill) {
                request.report.trace.note("启动技能失败");
                icon::notice(app, &reason);
            } else {
                request.report.trace.note("已转交面板");
            }
        }
        Err(e) => {
            report_failure(&request.report, &e);
            if e != Refusal::Cancelled {
                icon::notice(app, &message(e));
            }
        }
    }
}

pub(super) fn capture(
    app: &AppHandle,
    point: Option<(f64, f64)>,
    trigger: Option<&'static str>,
) -> Result<Captured, Refusal> {
    let trace = super::log::Trace::begin();
    if !listener::suppresses_keys() {
        trace.note("主动取词失败 缺少快捷键权限");
        return Err(Refusal::NoPermission);
    }
    let keys = key_generation();
    let check = CHECK.load(Ordering::SeqCst);
    let (Some(focus), Some(front)) = (desktop::foreground_target(), crate::desktop::foreground_app()) else {
        trace.note("主动取词失败 未取得窗口");
        return Err(Refusal::Unsupported);
    };
    let pid = front.pid;
    let policy = Policy::load(app);
    let mut request = Request {
        app,
        focus,
        pid,
        point,
        policy,
        check,
        keys,
        from_icon: false,
        report: Report::new(trigger.unwrap_or("主动取词"), policy, trace),
    };
    let result = request.resolve(None, trigger.is_some());
    if let Err(e) = &result {
        report_failure(&request.report, e);
    }
    result
}

fn report_failure(report: &Report, e: &Refusal) {
    report.record(
        "未取词",
        match e {
            Refusal::Protected => "受保护区域",
            Refusal::NoPermission => "缺少辅助功能权限",
            Refusal::NothingSelected => "未选中文字或为非文本",
            Refusal::Unsupported => "控件未提供可用选区",
            Refusal::Failed(_) => "取词失败或内容已变化",
            Refusal::Cancelled => "用户取消或目标发生变化",
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 等待用户复制只接受本次真实复制操作() {
        let now = Duration::from_millis(25);
        assert_eq!(wait_step(5, 5, Some(5), now), WaitStep::Listening);
        assert_eq!(wait_step(5, 6, None, now), WaitStep::Cancel);
        assert_eq!(wait_step(5, 6, Some(6), now), WaitStep::Read);
        assert_eq!(wait_step(5, 7, Some(6), now), WaitStep::Cancel);
        assert_eq!(wait_step(5, 7, Some(7), now), WaitStep::Cancel);
        assert_eq!(wait_step(5, 6, Some(6), WAIT), WaitStep::Expired);
    }
    #[test]
    fn 无权限与非文字对象都不能通过其他路径读取() {
        for (hint, reading) in [
            (Hint::Unknown, Reading::Protected),
            (Hint::Sensitive, Reading::NoPermission),
            (Hint::NonText, Reading::Empty { try_copy: true }),
        ] {
            let probe = Probe { hint, reading, method: att_selection::Method::None, copy: CopyRoute::Shortcut };
            assert!(guard(&probe).is_err());
            assert!(!can_retry(&probe));
        }
    }
}

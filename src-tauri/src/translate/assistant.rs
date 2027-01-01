//! 文字助手的桌面入口。用于写回的窗口、控件与选区凭据只保留在 Rust 内存里。
//! 材料、指令和技能可从页面传来，页面不能指定目标窗口或把一次会话的授权用到另一次。
pub(crate) use super::Captured as Target;
use super::{capture, clipboard_owner, estimate, icon, panel, Refusal};
use crate::desktop;
use att_selection::pointer;
use serde_json::{json, Value};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

static OUTPUT: Mutex<()> = Mutex::new(());

pub(crate) fn enabled(app: &AppHandle) -> bool {
    app.try_state::<crate::AppState>().is_some_and(|s| s.core.read_settings(|s| s.assistant.enabled))
}

fn require_enabled(app: &AppHandle) -> Result<(), String> {
    enabled(app).then_some(()).ok_or_else(|| "文字助手未启用，请在设置中开启".into())
}

impl Target {
    #[cfg(test)]
    pub(crate) fn preview(text: &str) -> Self {
        Self {
            text: text.into(),
            focus: None,
            edit: None,
            pid: None,
            native: None,
            area: att_selection::gesture::area_at((0.0, 0.0), 1.0),
        }
    }

    fn blank(app: &AppHandle) -> Self {
        let focus = desktop::foreground_target();
        let pid = crate::desktop::foreground_app().map(|a| a.pid);
        let edit = att_selection::edit_target("");
        let area = estimate(app, pointer::position().unwrap_or_default());
        Self { text: String::new(), focus, edit, pid, area, native: None }
    }

    pub(crate) fn focused(&self) -> bool {
        self.focus.is_some() && self.focus == desktop::foreground_target()
    }

    pub(super) fn allows(&self, action: &str) -> bool {
        self.focus.is_some()
            && self.pid.is_some_and(|pid| pid != std::process::id())
            && self.edit.is_some()
            && action_matches(action, &self.text)
    }

    fn current(&self) -> bool {
        self.edit.is_some()
            && desktop::focus_matches(self.focus)
            && self.edit == att_selection::edit_target(&self.text)
            && desktop::focus_matches(self.focus)
    }

    /// 只读应用或无法可靠确认编辑位置时，展示已经生成的结果。不会再次调用模型，
    /// 不会挤掉用户后来打开的面板，切换到其他应用后也不把内容带过去。
    pub(crate) fn preview_result(&self, app: &AppHandle, instruction: &str, result: &str) -> bool {
        if !enabled(app) || panel::is_visible() || self.focus.is_none() || !desktop::focus_matches(self.focus) {
            return false;
        }
        let session = json!({
            "kind":"assistant", "source":"preview", "text":self.text,
            "preview":{"instruction":instruction,"result":result}
        });
        panel::open_assistant(app, session, None, self.area, self.pid).is_ok()
    }

    /// 旧快捷键改写仅在优化完整成功后调用，失败时可在记录中查看结果。
    pub(crate) fn replace(&self, app: &AppHandle, text: &str) -> Result<(), String> {
        let _lock = OUTPUT.try_lock().map_err(|_| "正在输出其他结果，未改动原文")?;
        if !self.allows("replace") {
            return Err("无法确认原选区可编辑，未写入，请在记录集中查看".into());
        }
        desktop::paste_checked(text, clipboard_owner(app), || self.current())
    }
}

fn action_matches(action: &str, original: &str) -> bool {
    match action {
        "replace" => !original.trim().is_empty(),
        "insert" => original.is_empty(),
        _ => false,
    }
}

/// 只在用户主动触发时尝试模拟复制。受保护区域和缺少授权都不能退回复制。
pub(crate) fn capture_rewrite(app: &AppHandle) -> Result<Option<Target>, String> {
    match capture(app, pointer::position()) {
        Ok(target) => Ok(Some(target)),
        Err(Refusal::NothingSelected | Refusal::Unsupported) => Ok(None),
        Err(Refusal::Cancelled) => Err("取词已取消".into()),
        Err(Refusal::Protected) => Err("不读取密码框等敏感区域".into()),
        Err(Refusal::NoPermission) => Err("读取选中文字需要「辅助功能」权限，授权后请重启应用".into()),
        Err(Refusal::Failed(message)) => Err(message),
    }
}

/// 点按优化允许等待用户复制；按住说指令需要立刻开始收音，不能在此等待。
pub(crate) fn capture_optimization(app: &AppHandle) -> Result<Option<Target>, String> {
    let Some(_guard) = super::acquire(app) else { return Ok(None) };
    match super::intake::capture(app, pointer::position(), Some("优化快捷键")) {
        Ok(target) => Ok(Some(target)),
        Err(Refusal::Cancelled) => Ok(None),
        Err(e) => Err(super::intake::message(e)),
    }
}

pub(crate) fn capture_voice(app: &AppHandle) -> Result<Target, String> {
    require_enabled(app)?;
    let focus = desktop::foreground_target();
    let target = capture_rewrite(app)?.unwrap_or_else(|| Target::blank(app));
    if focus != target.focus {
        return Err("读取时目标窗口已切换".into());
    }
    Ok(target)
}

pub(crate) fn open_voice(app: &AppHandle, target: Target, instruction: String) -> Result<(), String> {
    if instruction.trim().is_empty() {
        return Err("没有听清指令".into());
    }
    present(app, json!({"source":"voice", "instruction":instruction}), Some(target))
}

pub(crate) fn open(app: &AppHandle, payload: Value) -> Result<(), String> {
    present(app, payload, None)
}

pub(crate) fn on_hotkey(app: &AppHandle, skill_id: &str) {
    let Some(_guard) = super::acquire(app) else { return };
    if panel::has_focus() && skill_id.is_empty() {
        return panel::close(app, true);
    }
    let result = if skill_id.is_empty() {
        capture_voice(app).and_then(|target| open_skill(app, target, skill_id))
    } else {
        match super::intake::capture(app, pointer::position(), Some("技能快捷键")) {
            Ok(target) => open_skill(app, target, skill_id),
            Err(Refusal::Cancelled) => return,
            Err(Refusal::NothingSelected) => open_skill(app, Target::blank(app), skill_id),
            Err(reason) => Err(super::intake::message(reason)),
        }
    };
    if let Err(message) = result {
        icon::notice(app, &message);
    }
}

pub(super) fn open_skill(app: &AppHandle, target: Target, skill_id: &str) -> Result<(), String> {
    if skill_id == "translate" && !target.text.is_empty() {
        panel::open_text(app, target);
        return Ok(());
    }
    let source = if target.text.is_empty() { "blank" } else { "selection" };
    present(app, json!({"skill_id":skill_id,"source":source}), Some(target))
}

fn present(app: &AppHandle, payload: Value, mut target: Option<Target>) -> Result<(), String> {
    require_enabled(app)?;
    let origin = crate::desktop::foreground_app().map(|a| a.pid);
    if let Some(t) = target.as_mut() {
        if t.pid != origin || !desktop::focus_matches(t.focus) {
            t.edit = None;
        }
    }
    let area =
        target.as_ref().map(|t| t.area).unwrap_or_else(|| estimate(app, pointer::position().unwrap_or_default()));
    let text = target.as_ref().map(|t| t.text.as_str()).or_else(|| payload["text"].as_str()).unwrap_or("");
    let session = json!({
        "kind":"assistant",
        "source":payload["source"].as_str().unwrap_or("blank"),
        "skill_id":payload["skill_id"].as_str().unwrap_or(""),
        "instruction":payload["instruction"].as_str().unwrap_or(""),
        "text":text,
        "materials":payload["materials"].as_array().cloned().unwrap_or_default(),
    });
    icon::hide(app, "助手面板接管");
    panel::open_assistant(app, session, target, area, origin)
}

fn ready(app: &AppHandle, id: u64) -> bool {
    panel::is_current(id)
        && enabled(app)
        && app.try_state::<crate::AppState>().is_some_and(|s| {
            !matches!(
                s.recorder.state()["phase"].as_str(),
                Some("connecting" | "recording" | "finalizing" | "optimizing")
            )
        })
}

pub(crate) fn output(app: &AppHandle, id: u64, action: &str, text: &str) -> Result<(), String> {
    let _lock = OUTPUT.try_lock().map_err(|_| "正在输出其他结果，请稍后再试")?;
    if text.trim().is_empty() || text.contains('\0') {
        return Err("没有可用的完整结果".into());
    }
    if !ready(app, id) {
        return Err("助手会话已失效或录音尚未结束，未输出".into());
    }
    if action == "copy" {
        return desktop::write_clipboard_checked(text, || ready(app, id));
    }
    let target = panel::prepare_output(app, id, action)?;
    desktop::paste_checked(text, clipboard_owner(app), || ready(app, id) && target.current() && panel::is_current(id))?;
    panel::consume_target(id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 没有目标控件只能预览() {
        for text in ["", "  内容\r\n"] {
            let target = Target::preview(text);
            assert_eq!(target.text, text);
            assert!(!target.allows("replace"));
            assert!(!target.allows("insert"));
            assert!(!target.current());
        }
    }

    #[test]
    fn 插入点与选区不能混用() {
        assert!(action_matches("insert", ""));
        assert!(!action_matches("replace", ""));
        assert!(!action_matches("insert", "  "));
        assert!(!action_matches("replace", "  "));
        assert!(action_matches("replace", "  x\r\n"));
        assert!(!action_matches("insert", "  x\r\n"));
        assert!(!action_matches("paste", "x"));
    }
}

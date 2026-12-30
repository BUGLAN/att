use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

/// 旧版只记录“自动显示譯”。读取配置时把这个开关映射到单图标模式。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AssistantSettings {
    pub enabled: bool,
    pub model_id: Option<String>,
    pub allow_records: bool,
    pub allow_clipboard: bool,
    pub max_calls: usize,
    pub selection_mode: String,
    /// 仅智能取词生效，切到标准取词时保留偏好。
    pub detect_auto_copy: bool,
    pub icon_mode: String,
    pub icon_skill: String,
    pub toolbar: Vec<String>,
}

impl Default for AssistantSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            model_id: None,
            allow_records: false,
            allow_clipboard: false,
            max_calls: 8,
            selection_mode: "smart".into(),
            detect_auto_copy: true,
            icon_mode: "off".into(),
            icon_skill: "translate".into(),
            toolbar: vec![
                "translate".into(),
                crate::prompts::preset_id("Agent 提示词"),
                crate::prompts::preset_id("结构化整理"),
            ],
        }
    }
}

impl AssistantSettings {
    pub(crate) fn remove_skill(&mut self, id: &str) {
        self.toolbar.retain(|item| item != id);
        if self.icon_skill == id {
            self.icon_skill = "translate".into();
        }
    }

    pub(crate) fn set_legacy_icon(&mut self, enabled: bool) {
        if !enabled {
            self.icon_mode = "off".into();
        } else if self.icon_mode == "off" {
            self.icon_mode = "single".into();
        }
    }

    pub(crate) fn patched(&self, patch: &Value) -> Result<Self, String> {
        let mut value = serde_json::to_value(self).map_err(|e| e.to_string())?;
        let updates = patch.as_object().ok_or("助手设置必须是对象")?;
        for (key, update) in updates {
            value[key] = update.clone();
        }
        let mut next: Self = serde_json::from_value(value).map_err(|_| "助手设置字段或类型不合法")?;
        if !matches!(next.selection_mode.as_str(), "standard" | "smart") {
            return Err("请选择标准取词或智能取词".into());
        }
        if !matches!(next.icon_mode.as_str(), "off" | "single" | "toolbar") {
            return Err("请选择关闭、单图标或快捷工具栏".into());
        }
        if !(1..=16).contains(&next.max_calls) {
            return Err("助手调用工具次数须为 1 到 16".into());
        }
        if next.icon_skill.trim().is_empty()
            || next.toolbar.len() > 4
            || next.toolbar.iter().any(|id| id.trim().is_empty())
            || next.toolbar.iter().collect::<HashSet<_>>().len() != next.toolbar.len()
        {
            return Err("请选择有效的默认技能，工具栏最多放 4 个不同的技能".into());
        }
        next.model_id = next.model_id.filter(|v| !v.trim().is_empty());
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 旧配置默认智能取词且切换不改划词入口或复制偏好() {
        let old: AssistantSettings =
            serde_json::from_value(json!({"icon_mode":"toolbar","toolbar":["format","translate"]})).unwrap();
        assert_eq!(old.selection_mode, "smart");
        assert!(old.detect_auto_copy);
        let saved = old.patched(&json!({"detect_auto_copy":false})).unwrap();
        let standard = saved.patched(&json!({"selection_mode":"standard"})).unwrap();
        let reloaded: AssistantSettings = serde_json::from_value(json!(standard)).unwrap();
        assert_eq!(reloaded.selection_mode, "standard");
        assert_eq!(reloaded.patched(&json!({"selection_mode":"smart"})).unwrap(), saved);
        assert_eq!(saved, AssistantSettings { detect_auto_copy: false, ..old });
        assert!(saved.patched(&json!({"selection_mode":"other"})).is_err());
        assert!(saved.patched(&json!({"detect_auto_copy":"false"})).is_err());
    }

    #[test]
    fn 旧图标升级与分次保存() {
        let mut old = AssistantSettings::default();
        assert!(!old.allow_records && !old.allow_clipboard);
        old.set_legacy_icon(true);
        assert_eq!(old.icon_mode, "single");
        let saved = old.patched(&json!({"icon_mode":"toolbar","model_id":"local"})).unwrap();
        let saved = saved.patched(&json!({"allow_records":true})).unwrap();
        assert_eq!(saved.icon_mode, "toolbar");
        assert_eq!(saved.model_id.as_deref(), Some("local"));
        assert!(saved.allow_records && !saved.allow_clipboard);
        assert!(saved.patched(&json!({"max_calls":17})).is_err());
        assert!(saved.patched(&json!({"toolbar":["format","format"]})).is_err());
        assert!(saved.patched(&json!({"allow_everything":true})).is_err());
    }
}
